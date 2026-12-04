//! Centralized global one-time startup seed orchestration (`#1542`, `#1681`).
//!
//! Defines pure runtime seed registration types and executes injected domain seed
//! tables once at gateway / `ServerContext` startup rather than lazily inside RPC
//! handlers or state getters, keeping `router/` decoupled from domain service modules.
#![forbid(unsafe_code)]

use crate::router::ServerContext;
use eve_db::{WorldRepository, WorldStateSnapshot};
use eve_sde::SdeRegistry;
use std::collections::HashSet;

#[cfg(any(test, feature = "testkit"))]
use eve_db::service_domains::PveSpecialSitesState;

/// Action executed for a gateway-startup seed entry before core Quasar handlers register.
#[derive(Clone, Copy)]
pub enum GatewayStartupSeedAction {
    /// Mutates a world snapshot with SDE access inside `WorldRepository::with_mut_snapshot`.
    MutSnapshotSde(fn(&mut WorldStateSnapshot, &SdeRegistry)),
    /// Operates directly against the `WorldRepository` and `SdeRegistry`.
    RepoSde(fn(&WorldRepository, &SdeRegistry)),
}

/// Declarative gateway startup seed step.
#[derive(Clone, Copy)]
pub struct GatewayStartupSeedEntry {
    pub name: &'static str,
    pub requires_store_seed_flag: bool,
    pub action: GatewayStartupSeedAction,
}

/// Action executed for a global `ServerContext` startup seed step.
#[derive(Clone, Copy)]
pub enum StartupGlobalSeedAction {
    /// Operates on `&ServerContext`.
    Context(fn(&ServerContext)),
    /// Operates on `&WorldRepository`.
    WorldRepo(fn(&WorldRepository)),
    /// Checks `needs_write` inside a read snapshot and executes `apply` inside a write
    /// transaction only when migration/seeding is required (0 DB writes on restart).
    ConditionalMutSnapshot {
        needs_write: fn(&WorldStateSnapshot) -> bool,
        apply: fn(&mut WorldStateSnapshot),
    },
}

/// Declarative `ServerContext` global startup seed step.
#[derive(Clone, Copy)]
pub struct StartupGlobalSeedEntry {
    pub name: &'static str,
    pub action: StartupGlobalSeedAction,
}

/// Declarative special-site global startup seed step.
#[derive(Clone, Copy)]
pub struct SpecialSiteGlobalSeedEntry {
    pub name: &'static str,
    pub run: fn(&ServerContext),
}

/// Test/fixture hooks replacing legacy `services/` lazy special-site seeding (`#1542`).
#[cfg(any(test, feature = "testkit"))]
#[derive(Clone, Copy)]
pub struct SpecialSitesFixtureHooks {
    pub ensure_initialized: fn(&ServerContext),
    pub with_special_reg_for_system: fn(
        &ServerContext,
        eve_sde::SolarSystemId,
        fn(&ServerContext, &mut PveSpecialSitesState, eve_sde::SolarSystemId),
        fn(&SdeRegistry, &mut PveSpecialSitesState, eve_sde::SolarSystemId),
    ),
    pub ensure_homefront_for_system:
        fn(&ServerContext, &mut PveSpecialSitesState, eve_sde::SolarSystemId),
    pub persist_triglavian_for_system:
        fn(&SdeRegistry, &mut PveSpecialSitesState, eve_sde::SolarSystemId),
}

fn validate_unique_non_empty_names<'a, I>(kind: &str, names: I) -> Result<(), String>
where
    I: IntoIterator<Item = &'a &'static str>,
{
    let mut seen = HashSet::new();
    for &name in names {
        if name.trim().is_empty() {
            return Err(format!("{kind} seed registration has empty name"));
        }
        if !seen.insert(name) {
            return Err(format!("duplicate {kind} seed registration: {name}"));
        }
    }
    Ok(())
}

/// Validated ordered table of gateway startup seed entries.
#[derive(Clone)]
pub struct GatewayStartupSeedRegistry {
    entries: Vec<GatewayStartupSeedEntry>,
}

impl GatewayStartupSeedRegistry {
    /// Builds a validated registry, rejecting empty or duplicate seed names.
    pub fn try_from_entries(entries: &[GatewayStartupSeedEntry]) -> Result<Self, String> {
        validate_unique_non_empty_names("gateway", entries.iter().map(|e| &e.name))?;
        Ok(Self {
            entries: entries.to_vec(),
        })
    }

    /// Panicking wrapper around [`Self::try_from_entries`].
    pub fn from_entries(entries: &[GatewayStartupSeedEntry]) -> Self {
        Self::try_from_entries(entries)
            .unwrap_or_else(|err| panic!("gateway startup seed registry validation failed: {err}"))
    }

    /// Ordered gateway startup seed entries.
    pub fn entries(&self) -> &[GatewayStartupSeedEntry] {
        &self.entries
    }
}

/// Validated ordered table of global `ServerContext` startup seed entries.
#[derive(Clone)]
pub struct StartupGlobalSeedRegistry {
    entries: Vec<StartupGlobalSeedEntry>,
}

impl StartupGlobalSeedRegistry {
    /// Builds a validated registry, rejecting empty or duplicate seed names.
    pub fn try_from_entries(entries: &[StartupGlobalSeedEntry]) -> Result<Self, String> {
        validate_unique_non_empty_names("global", entries.iter().map(|e| &e.name))?;
        Ok(Self {
            entries: entries.to_vec(),
        })
    }

    /// Panicking wrapper around [`Self::try_from_entries`].
    pub fn from_entries(entries: &[StartupGlobalSeedEntry]) -> Self {
        Self::try_from_entries(entries)
            .unwrap_or_else(|err| panic!("global startup seed registry validation failed: {err}"))
    }

    /// Ordered global startup seed entries.
    pub fn entries(&self) -> &[StartupGlobalSeedEntry] {
        &self.entries
    }
}

/// Validated ordered table of special-site global startup seed entries.
#[derive(Clone)]
pub struct SpecialSiteGlobalSeedRegistry {
    entries: Vec<SpecialSiteGlobalSeedEntry>,
}

impl SpecialSiteGlobalSeedRegistry {
    /// Builds a validated registry, rejecting empty or duplicate seed names.
    pub fn try_from_entries(entries: &[SpecialSiteGlobalSeedEntry]) -> Result<Self, String> {
        validate_unique_non_empty_names("special-site", entries.iter().map(|e| &e.name))?;
        Ok(Self {
            entries: entries.to_vec(),
        })
    }

    /// Panicking wrapper around [`Self::try_from_entries`].
    pub fn from_entries(entries: &[SpecialSiteGlobalSeedEntry]) -> Self {
        Self::try_from_entries(entries).unwrap_or_else(|err| {
            panic!("special-site global seed registry validation failed: {err}")
        })
    }

    /// Ordered special-site global startup seed entries.
    pub fn entries(&self) -> &[SpecialSiteGlobalSeedEntry] {
        &self.entries
    }
}

/// Initializes SDE-derived shipcaster launchers inside `ServerContext::cluster_misc_state`
/// once at startup.
pub fn seed_shipcaster_launchers_if_needed(ctx: &ServerContext) {
    let mut guard = ctx
        .cluster_misc_state
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    guard.ensure_sde_initialized(&ctx.sde);
}

/// Returns `true` when legacy corporation recruitment ads must be migrated into
/// `fleet_and_social_ops.corp_recruitment_ads`.
pub fn needs_legacy_rec_ad_migration(snap: &WorldStateSnapshot) -> bool {
    snap.fleet_and_social_ops.corp_recruitment_ads.is_empty()
        && snap
            .corp_governance
            .values()
            .any(|state| !state.recruitment_ads.is_empty())
}

/// Returns `true` when any persisted special-site global collection is uninitialized or empty.
pub fn needs_special_site_globals(snap: &WorldStateSnapshot) -> bool {
    let reg = &snap.pve_special_sites;
    !reg.initialized
        || reg.edencom_fortress_systems.is_empty()
        || reg.edencom_minor_victory_systems.is_empty()
        || reg.triglavian_minor_victory_systems.is_empty()
        || reg.incursions.is_empty()
        || reg.roaming_storms.is_empty()
        || reg.homefront_sites.is_empty()
}

/// Executes gateway-owned global seeds in `entries` order after validating for duplicates.
///
/// Controlled explicitly by `seed_store_catalog` (passed from `ServerContext` config
/// `feature_flags.seed_demo` or default `true` in unit router constructors).
pub fn seed_gateway_startup_globals_with(
    entries: &[GatewayStartupSeedEntry],
    db: &WorldRepository,
    sde: &SdeRegistry,
    seed_store_catalog: bool,
) {
    let registry = GatewayStartupSeedRegistry::from_entries(entries);
    for entry in registry.entries() {
        if entry.requires_store_seed_flag && !seed_store_catalog {
            continue;
        }
        match entry.action {
            GatewayStartupSeedAction::MutSnapshotSde(seed_fn) => {
                db.with_mut_snapshot(|snap| seed_fn(snap, sde));
            }
            GatewayStartupSeedAction::RepoSde(seed_fn) => {
                seed_fn(db, sde);
            }
        }
    }
}

/// Seeds gateway-owned global catalogs once before core Quasar handlers register.
///
/// Controlled explicitly by `seed_store_catalog` (passed from `ServerContext` config
/// `feature_flags.seed_demo` or default `true` in unit router constructors). Never overwrites
/// existing store catalogs or non-empty persisted component listings.
pub(crate) fn seed_gateway_startup_globals(
    db: &WorldRepository,
    sde: &SdeRegistry,
    seed_store_catalog: bool,
) {
    seed_gateway_startup_globals_with(
        crate::default_gateway_startup_seeds(),
        db,
        sde,
        seed_store_catalog,
    );
}

/// Executes global one-time seeds and startup migrations in `entries` order after validating
/// for duplicates (`#1542`).
pub fn run_startup_global_seeds_with(entries: &[StartupGlobalSeedEntry], ctx: &ServerContext) {
    let registry = StartupGlobalSeedRegistry::from_entries(entries);
    for entry in registry.entries() {
        match entry.action {
            StartupGlobalSeedAction::Context(seed_fn) => seed_fn(ctx),
            StartupGlobalSeedAction::WorldRepo(seed_fn) => seed_fn(&ctx.db),
            StartupGlobalSeedAction::ConditionalMutSnapshot { needs_write, apply } => {
                if ctx.db.with_snapshot(needs_write) {
                    ctx.db.with_mut_snapshot(apply);
                }
            }
        }
    }
}

/// Runs global one-time seeds and startup migrations once during `ServerContext` init.
///
/// Ordered deterministically after `hydrate_social_state_from_db` and
/// `hydrate_server_runtime_from_db` and skips DB write transactions when persisted
/// state is already populated (`#1542`).
pub(crate) fn run_startup_global_seeds(ctx: &ServerContext) {
    run_startup_global_seeds_with(crate::default_startup_global_seeds(), ctx);
}

/// Executes special-site global startup hooks in `entries` order when [`needs_special_site_globals`]
/// indicates persisted special-site state is incomplete. Repeat calls when already initialized
/// perform zero DB writes.
pub fn seed_special_site_globals_if_needed_with(
    entries: &[SpecialSiteGlobalSeedEntry],
    ctx: &ServerContext,
) {
    let registry = SpecialSiteGlobalSeedRegistry::from_entries(entries);
    if !ctx.db.with_snapshot(needs_special_site_globals) {
        return;
    }
    for entry in registry.entries() {
        (entry.run)(ctx);
    }
}

/// Seeds global special-site state once at server boot (`ServerContext::from_config_with_static_data`)
/// when persisted special-site globals are empty (`#1542` `BF-04`):
/// static system classification lists (`edencom_*`, `triglavian_*`), up to 3 eligible Sansha Incursions,
/// 8 Metaliminal Roaming Storms, and Homefront operational records.
pub(crate) fn seed_special_site_globals_if_needed(ctx: &ServerContext) {
    seed_special_site_globals_if_needed_with(crate::default_special_site_global_seeds(), ctx);
}

/// Test/fixture initialization seam executing the injected [`SpecialSitesFixtureHooks`].
#[cfg(any(test, feature = "testkit"))]
pub fn initialize_special_sites_fixture_with(
    hooks: &SpecialSitesFixtureHooks,
    ctx: &ServerContext,
    filter_sys: Option<eve_sde::SolarSystemId>,
) {
    (hooks.ensure_initialized)(ctx);
    if let Some(sys_id) = filter_sys {
        (hooks.with_special_reg_for_system)(
            ctx,
            sys_id,
            hooks.ensure_homefront_for_system,
            hooks.persist_triglavian_for_system,
        );
    }
}

/// Test/fixture initialization seam replacing legacy `services/` lazy seeding (`#1542`).
#[cfg(any(test, feature = "testkit"))]
pub(crate) fn initialize_special_sites_fixture(
    ctx: &ServerContext,
    filter_sys: Option<eve_sde::SolarSystemId>,
) {
    initialize_special_sites_fixture_with(
        crate::default_special_sites_fixture_hooks(),
        ctx,
        filter_sys,
    );
}

#[cfg(test)]
#[path = "startup_seeds_tests.rs"]
mod tests;
