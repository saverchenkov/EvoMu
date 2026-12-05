//! Service-layer runtime hook assembly (`#1681`).
//!
//! Collects domain service registrations for [`crate::quasar_gateway::PublicGatewayRouter`],
//! [`crate::router::startup_seeds`], and [`crate::router::teardown_registry`] in one
//! service-owned wiring module so those central runtime tables hold zero `crate::services::*`
//! references.

#![forbid(unsafe_code)]

use crate::quasar_gateway::{
    PublicGatewayRouter, QuasarEventHookRegistration, QuasarGatewayHooks, QuasarServiceRegistration,
};
use crate::router::startup_seeds::{
    needs_legacy_rec_ad_migration, seed_shipcaster_launchers_if_needed, GatewayStartupSeedAction,
    GatewayStartupSeedEntry, SpecialSiteGlobalSeedEntry, StartupGlobalSeedAction,
    StartupGlobalSeedEntry,
};
use crate::router::teardown_registry::{
    TeardownHookHandler, TeardownHookId, TeardownHookRegistration, TeardownHookTable,
};
use crate::router::ServerContext;
use eve_db::WorldRepository;
use eve_machonet::SessionState;
use eve_proto::quasar::GoogleAny;
use eve_sde::SdeRegistry;
use std::sync::Arc;

#[cfg(any(test, feature = "testkit"))]
use crate::router::startup_seeds::SpecialSitesFixtureHooks;

/// Gateway-attached progression manager bundle re-exported for [`crate`] composition.
pub(crate) type GatewayProgressionManagers = crate::services::quasar_progression::ProgressionManagers;

/// Gateway-attached chat moderation state re-exported for [`crate`] composition.
pub(crate) type GatewayChatModerationState = crate::services::quasar_social_chat::ChatModerationState;

fn progression_with_db(
    progression: &GatewayProgressionManagers,
    db: &Arc<WorldRepository>,
) -> GatewayProgressionManagers {
    progression.with_db(Arc::clone(db))
}

fn sync_attached_gateway_state(
    progression: &GatewayProgressionManagers,
    chat_moderation: &GatewayChatModerationState,
    db: &WorldRepository,
) {
    chat_moderation.sync_to_db(db);
    progression.sync_to_db();
}

fn rehydrate_attached_gateway_state(
    progression: &GatewayProgressionManagers,
    chat_moderation: &GatewayChatModerationState,
    db: &WorldRepository,
) {
    chat_moderation.rehydrate_from_db(db);
    progression.rehydrate_from_db();
}

fn handle_opportunity_event_hook(
    router: &PublicGatewayRouter,
    session: &SessionState,
    payload: &GoogleAny,
    now_unix: u64,
) {
    crate::services::quasar_progression_extra::handle_opportunity_event(
        &router.progression,
        &router.descriptors,
        session,
        payload,
        now_unix,
    );
}

fn handle_app_domain_event_hook(
    router: &PublicGatewayRouter,
    session: &SessionState,
    payload: &GoogleAny,
    now_unix: u64,
) {
    crate::services::quasar_cosmetics_services::handle_app_domain_event(
        &router.db,
        &router.descriptors,
        session,
        payload,
        now_unix,
    );
}

fn reg_space(router: &PublicGatewayRouter, db: &Arc<WorldRepository>, sde: &Arc<SdeRegistry>) {
    crate::services::quasar_space_services::register_handlers(
        router,
        Arc::clone(db),
        Arc::clone(sde),
    );
}

fn reg_sov(router: &PublicGatewayRouter, db: &Arc<WorldRepository>, sde: &Arc<SdeRegistry>) {
    crate::services::quasar_sov_services::register_handlers(
        router,
        Arc::clone(db),
        Arc::clone(sde),
    );
}

fn reg_cosmetics(router: &PublicGatewayRouter, db: &Arc<WorldRepository>, sde: &Arc<SdeRegistry>) {
    crate::services::quasar_cosmetics_services::register_handlers(
        router,
        Arc::clone(db),
        Arc::clone(sde),
    );
}

fn reg_auth_user(router: &PublicGatewayRouter, db: &Arc<WorldRepository>, _sde: &Arc<SdeRegistry>) {
    crate::services::quasar_auth_user::register_handlers(router, Arc::clone(db));
}

fn reg_entitlement_membership(
    router: &PublicGatewayRouter,
    db: &Arc<WorldRepository>,
    _sde: &Arc<SdeRegistry>,
) {
    crate::services::quasar_entitlement_membership::register_handlers(router, Arc::clone(db));
}

fn reg_payment_store(
    router: &PublicGatewayRouter,
    db: &Arc<WorldRepository>,
    _sde: &Arc<SdeRegistry>,
) {
    crate::services::quasar_payment_store::register_handlers(router, Arc::clone(db));
}

fn reg_progression(
    router: &PublicGatewayRouter,
    db: &Arc<WorldRepository>,
    _sde: &Arc<SdeRegistry>,
) {
    crate::services::quasar_progression::register_all_progression_handlers(
        router,
        Arc::clone(db),
        Arc::clone(&router.progression),
    );
}

fn reg_char_skill(
    router: &PublicGatewayRouter,
    db: &Arc<WorldRepository>,
    sde: &Arc<SdeRegistry>,
) {
    crate::services::quasar_char_skill_services::register_handlers(
        router,
        Arc::clone(db),
        Arc::clone(sde),
    );
}

fn reg_corp_structure(
    router: &PublicGatewayRouter,
    db: &Arc<WorldRepository>,
    sde: &Arc<SdeRegistry>,
) {
    crate::services::quasar_corp_structure_services::register_handlers(
        router,
        Arc::clone(db),
        Arc::clone(sde),
    );
}

fn reg_market_contract(
    router: &PublicGatewayRouter,
    db: &Arc<WorldRepository>,
    sde: &Arc<SdeRegistry>,
) {
    crate::services::quasar_market_contract_services::register_handlers(
        router,
        Arc::clone(db),
        Arc::clone(sde),
    );
}

fn reg_vendors_and_war(
    router: &PublicGatewayRouter,
    db: &Arc<WorldRepository>,
    sde: &Arc<SdeRegistry>,
) {
    crate::services::quasar_vendors_and_war_services::register_handlers(
        router,
        Arc::clone(db),
        Arc::clone(sde),
    );
}

fn reg_debug_race_ship(
    router: &PublicGatewayRouter,
    db: &Arc<WorldRepository>,
    sde: &Arc<SdeRegistry>,
) {
    crate::services::quasar_debug_race_ship_services::register_handlers(
        router,
        Arc::clone(db),
        Arc::clone(sde),
    );
}

fn reg_social(router: &PublicGatewayRouter, db: &Arc<WorldRepository>, _sde: &Arc<SdeRegistry>) {
    crate::services::quasar_social::register_social_services(router, Arc::clone(db));
}

fn reg_market(router: &PublicGatewayRouter, db: &Arc<WorldRepository>, sde: &Arc<SdeRegistry>) {
    crate::services::quasar_market::register_market_handlers(
        router,
        Arc::clone(db),
        Arc::clone(sde),
        Arc::clone(&router.descriptors),
    );
}

fn reg_inventory_asset(
    router: &PublicGatewayRouter,
    db: &Arc<WorldRepository>,
    sde: &Arc<SdeRegistry>,
) {
    crate::services::quasar_inventory_asset::register_inventory_asset_handlers(
        router,
        Arc::clone(db),
        Arc::clone(sde),
        Arc::clone(&router.descriptors),
    );
}

fn reg_assetholding(
    router: &PublicGatewayRouter,
    db: &Arc<WorldRepository>,
    sde: &Arc<SdeRegistry>,
) {
    crate::services::quasar_assetholding_entitlements::register_assetholding_handlers(
        router,
        Arc::clone(db),
        Arc::clone(sde),
        Arc::clone(&router.descriptors),
    );
}

fn reg_economy_pi(
    router: &PublicGatewayRouter,
    db: &Arc<WorldRepository>,
    sde: &Arc<SdeRegistry>,
) {
    crate::services::quasar_economy_planetary_industry::register_economy_planetary_industry_handlers(
        router,
        Arc::clone(db),
        Arc::clone(sde),
        Arc::clone(&router.descriptors),
    );
}

fn reg_fleet_navigation(
    router: &PublicGatewayRouter,
    db: &Arc<WorldRepository>,
    sde: &Arc<SdeRegistry>,
) {
    crate::services::quasar_fleet_navigation_services::register_handlers(
        router,
        Arc::clone(db),
        Arc::clone(sde),
        Arc::clone(&router.progression.daily_goals),
    );
}

/// Ordered list of Quasar gateway domain service registrars preserving exact handler precedence.
pub(crate) const QUASAR_SERVICE_REGISTRARS: &[QuasarServiceRegistration] = &[
    QuasarServiceRegistration {
        name: "quasar_space_services",
        register: reg_space,
    },
    QuasarServiceRegistration {
        name: "quasar_sov_services",
        register: reg_sov,
    },
    QuasarServiceRegistration {
        name: "quasar_cosmetics_services",
        register: reg_cosmetics,
    },
    QuasarServiceRegistration {
        name: "quasar_auth_user",
        register: reg_auth_user,
    },
    QuasarServiceRegistration {
        name: "quasar_entitlement_membership",
        register: reg_entitlement_membership,
    },
    QuasarServiceRegistration {
        name: "quasar_payment_store",
        register: reg_payment_store,
    },
    QuasarServiceRegistration {
        name: "quasar_progression",
        register: reg_progression,
    },
    QuasarServiceRegistration {
        name: "quasar_char_skill_services",
        register: reg_char_skill,
    },
    QuasarServiceRegistration {
        name: "quasar_corp_structure_services",
        register: reg_corp_structure,
    },
    QuasarServiceRegistration {
        name: "quasar_market_contract_services",
        register: reg_market_contract,
    },
    QuasarServiceRegistration {
        name: "quasar_vendors_and_war_services",
        register: reg_vendors_and_war,
    },
    QuasarServiceRegistration {
        name: "quasar_debug_race_ship_services",
        register: reg_debug_race_ship,
    },
    QuasarServiceRegistration {
        name: "quasar_social",
        register: reg_social,
    },
    QuasarServiceRegistration {
        name: "quasar_market",
        register: reg_market,
    },
    QuasarServiceRegistration {
        name: "quasar_inventory_asset",
        register: reg_inventory_asset,
    },
    QuasarServiceRegistration {
        name: "quasar_assetholding_entitlements",
        register: reg_assetholding,
    },
    QuasarServiceRegistration {
        name: "quasar_economy_planetary_industry",
        register: reg_economy_pi,
    },
    QuasarServiceRegistration {
        name: "quasar_fleet_navigation_services",
        register: reg_fleet_navigation,
    },
];

/// Ordered list of Quasar `publish_event` consumer hooks.
pub(crate) const QUASAR_EVENT_HOOKS: &[QuasarEventHookRegistration] = &[
    QuasarEventHookRegistration {
        name: "quasar_gateway.handle_opportunity_event",
        handler: handle_opportunity_event_hook,
    },
    QuasarEventHookRegistration {
        name: "quasar_gateway.handle_app_domain_event",
        handler: handle_app_domain_event_hook,
    },
];

/// Builds default attached managers and service hooks for [`PublicGatewayRouter`].
pub(crate) fn default_quasar_gateway_wiring(
    db: &Arc<WorldRepository>,
    sde: &Arc<SdeRegistry>,
) -> (
    Arc<GatewayProgressionManagers>,
    Arc<GatewayChatModerationState>,
    QuasarGatewayHooks,
) {
    let progression = crate::services::quasar_progression::new_progression_managers(
        Arc::clone(db),
        Arc::clone(sde),
    );
    let chat_moderation = Arc::new(GatewayChatModerationState::new(db));
    let hooks = QuasarGatewayHooks {
        gateway_startup_seed: Some(crate::router::startup_seeds::seed_gateway_startup_globals),
        progression_with_db,
        sync_attached_state: sync_attached_gateway_state,
        rehydrate_attached_state: rehydrate_attached_gateway_state,
        wire_fallback_decoder: Some(
            crate::services::quasar_char_skill_services::decode_wire_dynamic,
        ),
        event_hooks: QUASAR_EVENT_HOOKS.to_vec(),
        service_registrars: QUASAR_SERVICE_REGISTRARS.to_vec(),
    };
    (progression, chat_moderation, hooks)
}

fn seed_cosmetics_market_blob_with(
    db: &WorldRepository,
    sde: &SdeRegistry,
    blob_key: &str,
    seeder: fn(&mut crate::services::quasar_cosmetics_market_types::CosmeticsMarketData, &SdeRegistry) -> bool,
) {
    let mut data: crate::services::quasar_cosmetics_market_types::CosmeticsMarketData =
        db.with_snapshot(|snap| {
            snap.quasar_state_blobs
                .get(blob_key)
                .and_then(|json| serde_json::from_str(json).ok())
                .unwrap_or_default()
        });
    if seeder(&mut data, sde) {
        if let Ok(json) = serde_json::to_string(&data) {
            db.with_mut_snapshot(|snap| {
                snap.quasar_state_blobs.insert(blob_key.into(), json);
            });
        }
    }
}

fn seed_cosmetics_component_listings_hook(db: &WorldRepository, sde: &SdeRegistry) {
    seed_cosmetics_market_blob_with(
        db,
        sde,
        crate::services::quasar_cosmetics_market::BLOB_KEY,
        crate::services::quasar_cosmetics_market::seed_component_listings_if_empty,
    );
}

/// Ordered gateway-startup seed entries executed before core Quasar handlers register.
pub(crate) const DEFAULT_GATEWAY_STARTUP_SEEDS: &[GatewayStartupSeedEntry] = &[
    GatewayStartupSeedEntry {
        name: "quasar_payment_store_catalog",
        requires_store_seed_flag: true,
        action: GatewayStartupSeedAction::MutSnapshotSde(
            crate::services::quasar_payment_store_types::ensure_store_catalog_seeded,
        ),
    },
    GatewayStartupSeedEntry {
        name: "quasar_cosmetics_market_component_listings",
        requires_store_seed_flag: false,
        action: GatewayStartupSeedAction::RepoSde(seed_cosmetics_component_listings_hook),
    },
];

/// Ordered global `ServerContext` startup seed entries executed once at server initialization.
pub(crate) const DEFAULT_STARTUP_GLOBAL_SEEDS: &[StartupGlobalSeedEntry] = &[
    StartupGlobalSeedEntry {
        name: "shipcaster_sde_launchers",
        action: StartupGlobalSeedAction::Context(seed_shipcaster_launchers_if_needed),
    },
    StartupGlobalSeedEntry {
        name: "legacy_corp_recruitment_ads",
        action: StartupGlobalSeedAction::ConditionalMutSnapshot {
            needs_write: needs_legacy_rec_ad_migration,
            apply: crate::services::fleet_social::fleet_social_corp_gov::ensure_corp_rec_ads_populated_in_snap,
        },
    },
    StartupGlobalSeedEntry {
        name: "legacy_omega_subscriptions",
        action: StartupGlobalSeedAction::WorldRepo(
            crate::services::account_services::migrate_legacy_omega_subscriptions_if_needed,
        ),
    },
    StartupGlobalSeedEntry {
        name: "social_extras_mailing_lists",
        action: StartupGlobalSeedAction::Context(
            crate::services::fleet_social::fleet_social_persistence::ensure_social_extras_mailing_lists_seeded,
        ),
    },
    StartupGlobalSeedEntry {
        name: "rookie_overview",
        action: StartupGlobalSeedAction::Context(
            crate::services::cosmetics_ui_ops::ensure_rookie_overview_seeded,
        ),
    },
];

fn seed_special_site_globals_hook(ctx: &ServerContext) {
    let started_tales: Vec<(i64, eve_sde::SolarSystemId)> =
        crate::services::pve_special_sites::with_pve_special_reg(ctx, |reg| {
            let mut newly_seeded_tales = Vec::new();
            reg.initialized = true;
            crate::services::pve_special_sites::populate_special_sites_static_system_lists(reg);
            if reg.incursions.is_empty() {
                let eligible =
                    crate::services::pve_incursion_lifecycle::eligible_incursion_constellations(
                        ctx,
                    );
                for &(cid, _) in eligible.iter().take(3) {
                    crate::services::pve_incursion_sites::seed_incursion_for_constellation(
                        ctx, reg, cid,
                    );
                }
                newly_seeded_tales = reg
                    .incursions
                    .values()
                    .filter(|inc| inc.state != "Ended")
                    .map(|inc| (inc.tale_id, inc.staging_solar_system_id))
                    .collect();
            }
            if reg.roaming_storms.is_empty() {
                crate::services::pve_special_sites_ops::ensure_full_roaming_storm_set(ctx, reg);
            }
            if reg.homefront_sites.is_empty() {
                crate::services::pve_homefront_sites::init_homefront_sites(ctx, reg);
            }
            newly_seeded_tales
        });
    for (tale_id, staging) in started_tales {
        crate::services::pve_incursion_sites::publish_incursion_tale_notice(
            ctx.quasar_gateway.as_ref(),
            true,
            tale_id,
            staging,
            ctx.now_unix(),
        );
    }
    crate::services::pve_incursion_lifecycle::sync_incursion_system_effect_beacons(ctx);
    crate::services::pve_metaliminal_storms::sync_metaliminal_storm_effects_and_sites(ctx);
}

/// Ordered special-site global startup seed hooks.
pub(crate) const DEFAULT_SPECIAL_SITE_GLOBAL_SEEDS: &[SpecialSiteGlobalSeedEntry] = &[
    SpecialSiteGlobalSeedEntry {
        name: "pve_special_site_globals",
        run: seed_special_site_globals_hook,
    },
];

#[cfg(any(test, feature = "testkit"))]
fn apply_special_sites_system_fixture_with(
    ctx: &ServerContext,
    sys_id: eve_sde::SolarSystemId,
    homefront_fn: fn(&ServerContext, &mut eve_db::service_domains::PveSpecialSitesState, eve_sde::SolarSystemId),
    triglavian_fn: fn(&SdeRegistry, &mut eve_db::service_domains::PveSpecialSitesState, eve_sde::SolarSystemId),
) {
    crate::services::pve_special_sites::with_pve_special_reg(ctx, |reg| {
        homefront_fn(ctx, reg, sys_id);
        triglavian_fn(&ctx.sde, reg, sys_id);
    });
}

#[cfg(any(test, feature = "testkit"))]
fn persist_triglavian_sites_for_system_hook(
    sde: &SdeRegistry,
    reg: &mut eve_db::service_domains::PveSpecialSitesState,
    sys_id: eve_sde::SolarSystemId,
) {
    let _ = crate::services::pve_special_sites::persist_triglavian_sites_for_system_sde(
        sde, reg, sys_id,
    );
}

#[cfg(any(test, feature = "testkit"))]
pub(crate) const DEFAULT_SPECIAL_SITES_FIXTURE_HOOKS: SpecialSitesFixtureHooks = SpecialSitesFixtureHooks {
    ensure_initialized: crate::services::pve_special_sites::ensure_special_sites_initialized,
    with_special_reg_for_system: apply_special_sites_system_fixture_with,
    ensure_homefront_for_system:
        crate::services::pve_homefront_sites::ensure_homefront_sites_for_system_locked,
    persist_triglavian_for_system: persist_triglavian_sites_for_system_hook,
};

/// Declarative registration entries for every service-layer teardown hook.
pub(crate) const TEARDOWN_HOOK_REGISTRATIONS: &[TeardownHookRegistration] = &[
    TeardownHookRegistration {
        id: TeardownHookId::DeactivateShipModulesOnLeaveSpace,
        handler: TeardownHookHandler::DeactivateShipModules(
            crate::services::space_navigation_advanced::deactivate_ship_modules_on_leave_space,
        ),
    },
    TeardownHookRegistration {
        id: TeardownHookId::CancelOpenTradesForCharacter,
        handler: TeardownHookHandler::CancelOpenTrades(
            crate::services::wallet_services_ext::cancel_open_trades_for_character,
        ),
    },
    TeardownHookRegistration {
        id: TeardownHookId::CollectActiveSystemWideEffectsInSystem,
        handler: TeardownHookHandler::CollectActiveSystemWideEffects(
            crate::services::notify_emitters_tournaments_anomalies::collect_active_system_wide_effects_in_system,
        ),
    },
    TeardownHookRegistration {
        id: TeardownHookId::EmitSystemWideEffectStopForCharacter,
        handler: TeardownHookHandler::EmitSystemWideEffectStop(
            crate::services::notify_emitters_tournaments_anomalies::emit_system_wide_effect_stop_for_character,
        ),
    },
    TeardownHookRegistration {
        id: TeardownHookId::ClearShipCloakActivated,
        handler: TeardownHookHandler::ClearShipCloakActivated(
            crate::services::mobile_deployables_ext::clear_ship_cloak_activated,
        ),
    },
    TeardownHookRegistration {
        id: TeardownHookId::ScheduleHighsecCriminalConcordIfNeeded,
        handler: TeardownHookHandler::ScheduleHighsecCriminalConcord(
            crate::services::combat_crimewatch::schedule_highsec_criminal_concord_if_needed,
        ),
    },
    TeardownHookRegistration {
        id: TeardownHookId::EmitUpdateSystemWideEffectsInfo,
        handler: TeardownHookHandler::EmitUpdateSystemWideEffectsInfo(
            crate::services::notify_emitters_tournaments_anomalies::emit_update_system_wide_effects_info,
        ),
    },
    TeardownHookRegistration {
        id: TeardownHookId::NotifyWatchlistPresence,
        handler: TeardownHookHandler::NotifyWatchlistPresence(
            crate::services::character_skills::notify_watchlist_presence,
        ),
    },
    TeardownHookRegistration {
        id: TeardownHookId::FleetSocialOnCharacterLogout,
        handler: TeardownHookHandler::FleetSocialOnCharacterLogout(
            crate::services::fleet_social::fleet_social_notify::on_character_logout,
        ),
    },
    TeardownHookRegistration {
        id: TeardownHookId::FleetSocialHandleCharacterDisconnect,
        handler: TeardownHookHandler::FleetSocialHandleCharacterDisconnect(
            crate::services::fleet_social::fleet_social_notify::handle_character_disconnect,
        ),
    },
    TeardownHookRegistration {
        id: TeardownHookId::RevokeXmppAuthToken,
        handler: TeardownHookHandler::RevokeXmppAuthToken(
            crate::services::fleet_social::revoke_xmpp_auth_token,
        ),
    },
];

/// Compile-time validated [`TeardownHookTable`] assembled from [`TEARDOWN_HOOK_REGISTRATIONS`].
pub(crate) const DEFAULT_TEARDOWN_HOOKS: TeardownHookTable =
    match TeardownHookTable::try_from_registrations_const(TEARDOWN_HOOK_REGISTRATIONS) {
        Ok(table) => table,
        Err(err) => panic!("{}", err.as_static_str()),
    };

/// Installs default [`ServiceLayerBundle`]s onto `ctx` during `ServerContext` initialization
/// (`#1682` Track 5a-2a, Track 5c), keeping `router/context.rs` decoupled from `social`, `economy`,
/// and `platform` lifecycle/startup/tick/gameplay-event handlers.
pub(crate) fn install_default_service_layer_bundles(ctx: &mut ServerContext) {
    ctx.install_service_layer_bundle(
        crate::services::descriptors::social::social_lifecycle_bundle(),
    );
    ctx.install_service_layer_bundle(
        crate::services::descriptors::economy::economy_lifecycle_bundle(),
    );
    ctx.install_service_layer_bundle(
        crate::services::descriptors::foundation::foundation_lifecycle_bundle(),
    );
    ctx.install_service_layer_bundle(
        crate::services::descriptors::quasar::quasar_lifecycle_bundle(),
    );
    ctx.install_service_layer_bundle(
        crate::services::descriptors::space::world_sim_lifecycle_bundle(),
    );
}
