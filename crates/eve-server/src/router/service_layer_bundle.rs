//! Reusable composition-root registration API for Option 2D service-layer crates (`#1682`).
//!
//! [`ServiceLayerBundle`] packages static RPC families, slash commands, startup seeds,
//! teardown hooks, and Quasar gateway registrations into a single zero-`dyn` descriptor unit that
//! can be installed onto [`ServerContext`] without introducing reverse compile-time dependencies
//! between `router/` and extracted service crates (such as `eve-server-social`,
//! `eve-server-economy`, `eve-server-world-sim`, and `eve-server-platform`).

#![forbid(unsafe_code)]

use std::collections::HashSet;
use std::fmt;
use std::sync::Arc;

use eve_db::lock_rank::{RankedRwLock, RANK_LEAF};

use crate::quasar_gateway::{QuasarEventHookRegistration, QuasarServiceRegistration};
use crate::router::context::ServerContext;
use crate::router::rpc_registry::{RpcFamilyDescriptor, RpcRegistry};
use crate::router::slash_registry::{SlashFamilyDescriptor, SlashRegistry};
use crate::router::startup_seeds::{
    GatewayStartupSeedEntry, GatewayStartupSeedRegistry, StartupGlobalSeedEntry,
    StartupGlobalSeedRegistry,
};
use crate::router::teardown_registry::{
    TeardownHookId, TeardownHookRegistration, TeardownHookTable,
};

/// Lifecycle transition event determining when an extensible [`ServiceTeardownHook`] runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ServiceTeardownTrigger {
    /// Runs during explicit character logout teardown (`TransitionKind::Logout`).
    Logout,
    /// Runs during client socket disconnect teardown (`TransitionTrigger::Disconnect`).
    Disconnect,
    /// Runs on both explicit character logout and client socket disconnect teardown.
    LogoutOrDisconnect,
}

impl ServiceTeardownTrigger {
    /// Returns `true` when this registration should execute for `event`.
    #[inline]
    pub const fn matches(self, event: Self) -> bool {
        match (self, event) {
            (Self::LogoutOrDisconnect, _) => true,
            (_, Self::LogoutOrDisconnect) => true,
            (Self::Logout, Self::Logout) => true,
            (Self::Disconnect, Self::Disconnect) => true,
            _ => false,
        }
    }
}

/// Extensible per-character teardown callback contributed by a [`ServiceLayerBundle`].
#[derive(Clone, Copy)]
pub struct ServiceTeardownHook {
    /// Globally unique non-empty identifier across all installed service-layer bundles.
    pub name: &'static str,
    /// Teardown lifecycle trigger firing this callback.
    pub trigger: ServiceTeardownTrigger,
    /// Direct function pointer invoked as `handler(ctx, char_id)` outside registry locks.
    pub handler: fn(&ServerContext, i64),
}

impl fmt::Debug for ServiceTeardownHook {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServiceTeardownHook")
            .field("name", &self.name)
            .field("trigger", &self.trigger)
            .finish_non_exhaustive()
    }
}

/// Static composition-root descriptor bundle exported by a service-layer library crate (`#1682`).
///
/// Carries only `'static` descriptor slices and plain function pointers so hot per-request RPC,
/// slash, and teardown dispatch incurs zero dynamic dispatch (`dyn`) overhead.
#[derive(Clone, Copy)]
pub struct ServiceLayerBundle {
    /// Globally unique non-empty bundle identifier (for example `"social"` or `"economy"`).
    pub name: &'static str,
    /// Compiled MachoNet RPC family descriptors exported by this service layer.
    pub rpc_descriptors: &'static [RpcFamilyDescriptor],
    /// Compiled GM/QA slash-command family descriptors exported by this service layer.
    pub slash_descriptors: &'static [SlashFamilyDescriptor],
    /// One-time global `ServerContext` startup seeds and state migrations.
    pub startup_hooks: &'static [StartupGlobalSeedEntry],
    /// One-time gateway startup seeds executed before Quasar handler registration.
    pub gateway_startup_hooks: &'static [GatewayStartupSeedEntry],
    /// Built-in typed teardown slot registrations (`TeardownHookRegistration`).
    pub teardown_registrations: &'static [TeardownHookRegistration],
    /// Additive logout/disconnect character teardown callbacks.
    pub teardown_hooks: &'static [ServiceTeardownHook],
    /// Quasar domain service handler registrars installed on `PublicGatewayRouter`.
    pub quasar_service_registrars: &'static [QuasarServiceRegistration],
    /// Quasar client-event consumer hooks appended on `PublicGatewayRouter`.
    pub quasar_event_hooks: &'static [QuasarEventHookRegistration],
}

impl ServiceLayerBundle {
    /// Creates an empty [`ServiceLayerBundle`] named `name` suitable for `const` builder chaining.
    pub const fn new(name: &'static str) -> Self {
        Self {
            name,
            rpc_descriptors: &[],
            slash_descriptors: &[],
            startup_hooks: &[],
            gateway_startup_hooks: &[],
            teardown_registrations: &[],
            teardown_hooks: &[],
            quasar_service_registrars: &[],
            quasar_event_hooks: &[],
        }
    }

    /// Attaches compiled RPC family descriptors.
    pub const fn with_rpc_descriptors(
        mut self,
        rpc_descriptors: &'static [RpcFamilyDescriptor],
    ) -> Self {
        self.rpc_descriptors = rpc_descriptors;
        self
    }

    /// Attaches compiled slash-command family descriptors.
    pub const fn with_slash_descriptors(
        mut self,
        slash_descriptors: &'static [SlashFamilyDescriptor],
    ) -> Self {
        self.slash_descriptors = slash_descriptors;
        self
    }

    /// Attaches global `ServerContext` startup seed hooks.
    pub const fn with_startup_hooks(
        mut self,
        startup_hooks: &'static [StartupGlobalSeedEntry],
    ) -> Self {
        self.startup_hooks = startup_hooks;
        self
    }

    /// Attaches gateway startup seed hooks.
    pub const fn with_gateway_startup_hooks(
        mut self,
        gateway_startup_hooks: &'static [GatewayStartupSeedEntry],
    ) -> Self {
        self.gateway_startup_hooks = gateway_startup_hooks;
        self
    }

    /// Attaches built-in teardown slot registrations (`TeardownHookRegistration`).
    pub const fn with_teardown_registrations(
        mut self,
        teardown_registrations: &'static [TeardownHookRegistration],
    ) -> Self {
        self.teardown_registrations = teardown_registrations;
        self
    }

    /// Attaches additive per-character logout/disconnect teardown callbacks.
    pub const fn with_teardown_hooks(
        mut self,
        teardown_hooks: &'static [ServiceTeardownHook],
    ) -> Self {
        self.teardown_hooks = teardown_hooks;
        self
    }

    /// Attaches Quasar domain service registrars.
    pub const fn with_quasar_service_registrars(
        mut self,
        quasar_service_registrars: &'static [QuasarServiceRegistration],
    ) -> Self {
        self.quasar_service_registrars = quasar_service_registrars;
        self
    }

    /// Attaches Quasar client-event consumer hooks.
    pub const fn with_quasar_event_hooks(
        mut self,
        quasar_event_hooks: &'static [QuasarEventHookRegistration],
    ) -> Self {
        self.quasar_event_hooks = quasar_event_hooks;
        self
    }
}

impl fmt::Debug for ServiceLayerBundle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServiceLayerBundle")
            .field("name", &self.name)
            .field("rpc_families", &self.rpc_descriptors.len())
            .field("slash_families", &self.slash_descriptors.len())
            .field("startup_hooks", &self.startup_hooks.len())
            .field("gateway_startup_hooks", &self.gateway_startup_hooks.len())
            .field("teardown_registrations", &self.teardown_registrations.len())
            .field("teardown_hooks", &self.teardown_hooks.len())
            .field(
                "quasar_service_registrars",
                &self.quasar_service_registrars.len(),
            )
            .field("quasar_event_hooks", &self.quasar_event_hooks.len())
            .finish()
    }
}

struct ServiceLayerRegistryState {
    installed_bundles: Vec<&'static str>,
    installed_bundle_names: HashSet<&'static str>,
    rpc_registry: Arc<RpcRegistry>,
    /// Populated lazily on first slash lookup or bundle slash extension so contexts that never
    /// handle slash commands skip building `SlashRegistry::default_compiled()`.
    slash_registry: Option<Arc<SlashRegistry>>,
    teardown_hooks: TeardownHookTable,
    claimed_teardown_slots: HashSet<TeardownHookId>,
    extra_teardown_hooks: Vec<ServiceTeardownHook>,
    extra_teardown_hook_names: HashSet<&'static str>,
    extra_startup_hook_names: HashSet<&'static str>,
    extra_gateway_startup_hook_names: HashSet<&'static str>,
}

pub(crate) struct StagedServiceLayerCommit {
    rpc_registry: Option<Arc<RpcRegistry>>,
    slash_registry: Option<Arc<SlashRegistry>>,
    teardown_hooks: Option<TeardownHookTable>,
}

/// Extensible runtime composition state owned by [`ServerContext`].
///
/// Stored behind a leaf [`RankedRwLock`] inside its own [`Arc`] container so
/// [`ServerContext`] maintains a flat lock-guarded field count while allowing
/// atomic validation and installation of [`ServiceLayerBundle`]s.
pub(crate) struct ServiceLayerRuntimeState {
    state: RankedRwLock<ServiceLayerRegistryState, RANK_LEAF>,
    baseline_rpc_registry: Arc<RpcRegistry>,
    seed_store_catalog: bool,
}

impl ServiceLayerRuntimeState {
    /// Initializes runtime service-layer registries from crate defaults with zero eager slash or
    /// seed-set allocations.
    pub(crate) fn new(rpc_registry: Arc<RpcRegistry>, seed_store_catalog: bool) -> Self {
        Self {
            state: RankedRwLock::new(ServiceLayerRegistryState {
                installed_bundles: Vec::new(),
                installed_bundle_names: HashSet::new(),
                rpc_registry: Arc::clone(&rpc_registry),
                slash_registry: None,
                teardown_hooks: *crate::default_teardown_hooks(),
                claimed_teardown_slots: HashSet::new(),
                extra_teardown_hooks: Vec::new(),
                extra_teardown_hook_names: HashSet::new(),
                extra_startup_hook_names: HashSet::new(),
                extra_gateway_startup_hook_names: HashSet::new(),
            }),
            baseline_rpc_registry: rpc_registry,
            seed_store_catalog,
        }
    }

    #[inline]
    pub(crate) fn seed_store_catalog(&self) -> bool {
        self.seed_store_catalog
    }

    /// Returns `true` only when `candidate` was explicitly replaced on [`ServerContext`] outside
    /// [`ServiceLayerRuntimeState`] (for example test-only `ctx.rpc_registry = Arc::new(...)`).
    pub(crate) fn is_custom_rpc_override(&self, candidate: &Arc<RpcRegistry>) -> bool {
        if Arc::ptr_eq(candidate, &self.baseline_rpc_registry) {
            return false;
        }
        let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
        !Arc::ptr_eq(candidate, &guard.rpc_registry)
    }

    pub(crate) fn rpc_registry(&self) -> Arc<RpcRegistry> {
        let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
        Arc::clone(&guard.rpc_registry)
    }

    pub(crate) fn slash_registry(&self) -> Arc<SlashRegistry> {
        {
            let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
            if let Some(ref reg) = guard.slash_registry {
                return Arc::clone(reg);
            }
        }
        let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
        Arc::clone(
            guard
                .slash_registry
                .get_or_insert_with(|| Arc::new(SlashRegistry::default_compiled())),
        )
    }

    pub(crate) fn teardown_hooks(&self) -> TeardownHookTable {
        let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
        guard.teardown_hooks
    }

    pub(crate) fn installed_bundles(&self) -> Vec<&'static str> {
        let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
        guard.installed_bundles.clone()
    }

    /// Runs additive [`ServiceTeardownHook`] callbacks matching `trigger`, cloning the function
    /// pointers and releasing the state lock before invoking any callback.
    pub(crate) fn invoke_teardown_hooks(
        &self,
        ctx: &ServerContext,
        trigger: ServiceTeardownTrigger,
        char_id: i64,
    ) {
        let handlers: Vec<fn(&ServerContext, i64)> = {
            let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
            guard
                .extra_teardown_hooks
                .iter()
                .filter(|hook| hook.trigger.matches(trigger))
                .map(|hook| hook.handler)
                .collect()
        };
        for handler in handlers {
            handler(ctx, char_id);
        }
    }

    /// Validates every bundle slot and stages extended registries without mutating `self.state`.
    pub(crate) fn try_stage_bundle(
        &self,
        bundle: ServiceLayerBundle,
    ) -> Result<StagedServiceLayerCommit, String> {
        if bundle.name.trim().is_empty() {
            return Err("service layer bundle has empty name".to_string());
        }
        StartupGlobalSeedRegistry::try_from_entries(bundle.startup_hooks)?;
        GatewayStartupSeedRegistry::try_from_entries(bundle.gateway_startup_hooks)?;

        let mut seen_extra_teardown_names = HashSet::with_capacity(bundle.teardown_hooks.len());
        for hook in bundle.teardown_hooks {
            if hook.name.trim().is_empty() {
                return Err(format!(
                    "service teardown hook in bundle '{}' has empty name",
                    bundle.name
                ));
            }
            if !seen_extra_teardown_names.insert(hook.name) {
                return Err(format!(
                    "duplicate service teardown hook registration '{}' within bundle '{}'",
                    hook.name, bundle.name
                ));
            }
        }

        let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
        if guard.installed_bundle_names.contains(bundle.name) {
            return Err(format!(
                "duplicate service layer bundle registration: '{}'",
                bundle.name
            ));
        }

        for entry in bundle.startup_hooks {
            if guard.extra_startup_hook_names.contains(entry.name)
                || crate::default_startup_global_seeds()
                    .iter()
                    .any(|base| base.name == entry.name)
            {
                return Err(format!(
                    "duplicate global seed registration: {}",
                    entry.name
                ));
            }
        }
        for entry in bundle.gateway_startup_hooks {
            if guard.extra_gateway_startup_hook_names.contains(entry.name)
                || crate::default_gateway_startup_seeds()
                    .iter()
                    .any(|base| base.name == entry.name)
            {
                return Err(format!(
                    "duplicate gateway seed registration: {}",
                    entry.name
                ));
            }
        }
        for hook in bundle.teardown_hooks {
            if guard.extra_teardown_hook_names.contains(hook.name) {
                return Err(format!(
                    "duplicate service teardown hook registration: {}",
                    hook.name
                ));
            }
        }
        for entry in bundle.teardown_registrations {
            if guard.claimed_teardown_slots.contains(&entry.id) {
                return Err(format!(
                    "duplicate teardown hook registration: {}",
                    entry.id.label()
                ));
            }
        }

        let staged_rpc = if bundle.rpc_descriptors.is_empty() {
            None
        } else {
            let mut next_rpc = (*guard.rpc_registry).clone();
            next_rpc.try_extend_from_descriptors(bundle.rpc_descriptors)?;
            Some(Arc::new(next_rpc))
        };

        let staged_slash = if bundle.slash_descriptors.is_empty() {
            None
        } else {
            let mut next_slash = match guard.slash_registry {
                Some(ref reg) => (**reg).clone(),
                None => SlashRegistry::default_compiled(),
            };
            next_slash.try_extend_from_descriptors(bundle.slash_descriptors)?;
            Some(Arc::new(next_slash))
        };

        let staged_teardown = if bundle.teardown_registrations.is_empty() {
            None
        } else {
            let mut next_teardown = guard.teardown_hooks;
            next_teardown.try_apply_registrations(bundle.teardown_registrations)?;
            Some(next_teardown)
        };

        Ok(StagedServiceLayerCommit {
            rpc_registry: staged_rpc,
            slash_registry: staged_slash,
            teardown_hooks: staged_teardown,
        })
    }

    /// Commits a previously staged bundle atomically after external gateway reservations succeed.
    pub(crate) fn commit_staged_bundle(
        &self,
        bundle: ServiceLayerBundle,
        staged: StagedServiceLayerCommit,
    ) -> Arc<RpcRegistry> {
        let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
        guard.installed_bundles.push(bundle.name);
        guard.installed_bundle_names.insert(bundle.name);
        if let Some(next_rpc) = staged.rpc_registry {
            guard.rpc_registry = next_rpc;
        }
        if let Some(next_slash) = staged.slash_registry {
            guard.slash_registry = Some(next_slash);
        }
        if let Some(next_teardown) = staged.teardown_hooks {
            guard.teardown_hooks = next_teardown;
            for entry in bundle.teardown_registrations {
                guard.claimed_teardown_slots.insert(entry.id);
            }
        }
        for hook in bundle.teardown_hooks {
            guard.extra_teardown_hook_names.insert(hook.name);
            guard.extra_teardown_hooks.push(*hook);
        }
        for entry in bundle.startup_hooks {
            guard.extra_startup_hook_names.insert(entry.name);
        }
        for entry in bundle.gateway_startup_hooks {
            guard.extra_gateway_startup_hook_names.insert(entry.name);
        }

        Arc::clone(&guard.rpc_registry)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    use eve_db::WorldRepository;
    use eve_machonet::{service_roles, SessionState};
    use eve_proto::quasar::{
        AuthoritativeContext, DynamicQuasarMessage, EvePublicEvent, GoogleAny,
        QuasarDescriptorRegistry,
    };
    use eve_proto::{BridgeRpcError, PyRep};
    use eve_sde::SdeRegistry;

    use crate::quasar_gateway::{PublicGatewayRouter, QuasarHandlerFn};
    use crate::router::rpc_registry::{
        rpc_entry, CompiledRpcModule, RpcDispatchHandler, RpcEntry, RpcFamilyDescriptor,
    };
    use crate::router::session_transition::{SessionTransitionSpec, TransitionKind};
    use crate::router::slash_registry::{
        dispatch_slash_command_async, SlashCommandEntry, SlashFamilyDescriptor, SlashHandler,
        SlashInvocation, ROLE_GM,
    };
    use crate::router::startup_seeds::{GatewayStartupSeedAction, StartupGlobalSeedAction};
    use crate::router::teardown_registry::{
        run_disconnect_teardown_sync, run_post_db_pre_finalize_hooks_sync,
        DepartingSceneSnapshot, TeardownHookHandler,
    };

    fn bundle_test_ctx() -> ServerContext {
        static TEST_SDE: std::sync::OnceLock<Arc<SdeRegistry>> = std::sync::OnceLock::new();
        let sde = Arc::clone(TEST_SDE.get_or_init(|| Arc::new(SdeRegistry::with_canonical_seed())));
        ServerContext::with_sde_repository_and_descriptors(
            sde,
            Arc::new(WorldRepository::new_empty()),
            Arc::new(QuasarDescriptorRegistry::empty_with_builtins()),
        )
    }

    fn record_ctx_marker(ctx: &ServerContext, key: &str, char_id: i64) {
        let mut guard = ctx
            .global_config_values
            .write()
            .unwrap_or_else(|e| e.into_inner());
        let next = match guard.get(key) {
            Some(PyRep::Integer(prev)) => prev + 1,
            _ => char_id,
        };
        guard.insert(key.to_string(), PyRep::Integer(next));
    }

    fn read_ctx_marker(ctx: &ServerContext, key: &str) -> Option<i64> {
        let guard = ctx
            .global_config_values
            .read()
            .unwrap_or_else(|e| e.into_inner());
        match guard.get(key) {
            Some(PyRep::Integer(val)) => Some(*val),
            _ => None,
        }
    }

    fn read_db_marker(db: &WorldRepository, key: &str) -> Option<i64> {
        db.with_snapshot(|snap| match snap.cluster_and_runtime.macho_global_config.get(key) {
            Some(PyRep::Integer(val)) => Some(*val),
            _ => None,
        })
    }

    fn bundle_rpc_echo(
        _ctx: &ServerContext,
        _session: &mut SessionState,
        service: &str,
        method: &str,
        _args: &[PyRep],
        _kwargs: &HashMap<String, PyRep>,
    ) -> Option<Result<PyRep, BridgeRpcError>> {
        Some(Ok(PyRep::String(format!("bundle:{service}.{method}"))))
    }

    fn bundle_slash_echo(
        _ctx: &ServerContext,
        _session: &SessionState,
        inv: &SlashInvocation<'_>,
    ) -> Result<PyRep, BridgeRpcError> {
        Ok(PyRep::String(format!("slash_bundle:{}", inv.rest)))
    }

    fn hook_ctx_seed(ctx: &ServerContext) {
        record_ctx_marker(ctx, "bundle_ctx_seeded", 1);
    }

    fn hook_repo_seed(db: &WorldRepository) {
        db.with_mut_snapshot(|snap| {
            snap.cluster_and_runtime
                .macho_global_config
                .insert("bundle_repo_seeded".to_string(), PyRep::Integer(1));
        });
    }

    fn hook_cond_needs(snap: &eve_db::WorldStateSnapshot) -> bool {
        !snap
            .cluster_and_runtime
            .macho_global_config
            .contains_key("bundle_seeded")
    }

    fn hook_cond_apply(snap: &mut eve_db::WorldStateSnapshot) {
        snap.cluster_and_runtime
            .macho_global_config
            .insert("bundle_seeded".to_string(), PyRep::Integer(42));
    }

    fn hook_gateway_seed(db: &WorldRepository, _sde: &SdeRegistry) {
        db.with_mut_snapshot(|snap| {
            snap.cluster_and_runtime
                .macho_global_config
                .insert("bundle_gateway_seeded".to_string(), PyRep::Integer(1));
        });
    }

    fn hook_logout_only(ctx: &ServerContext, char_id: i64) {
        record_ctx_marker(ctx, "bundle_teardown_logout", char_id);
    }

    fn hook_disconnect_only(ctx: &ServerContext, char_id: i64) {
        record_ctx_marker(ctx, "bundle_teardown_disconnect", char_id);
    }

    fn hook_both(ctx: &ServerContext, _char_id: i64) {
        record_ctx_marker(ctx, "bundle_teardown_both", 1);
    }

    fn hook_slot_watchlist(ctx: &ServerContext, char_id: i64, _online: bool) {
        record_ctx_marker(ctx, "bundle_teardown_slot", char_id);
    }

    fn handle_bundle_quasar_msg(
        _ctx: &AuthoritativeContext,
        _payload: &GoogleAny,
        _msg: &DynamicQuasarMessage,
    ) -> Result<GoogleAny, (u32, String)> {
        Ok(GoogleAny {
            type_url: "type.googleapis.com/google.protobuf.Empty".to_string(),
            value: Vec::new(),
        })
    }

    fn register_bundle_quasar_service(
        router: &PublicGatewayRouter,
        _db: &Arc<WorldRepository>,
        _sde: &Arc<SdeRegistry>,
    ) {
        let handler: QuasarHandlerFn = Arc::new(handle_bundle_quasar_msg);
        router.register_handler("eve_public.bundle.TestEchoRequest", handler);
    }

    fn on_bundle_quasar_event(
        router: &PublicGatewayRouter,
        _session: &SessionState,
        _payload: &GoogleAny,
        _now_unix: u64,
    ) {
        router.db.with_mut_snapshot(|snap| {
            let next = match snap
                .cluster_and_runtime
                .macho_global_config
                .get("bundle_quasar_event")
            {
                Some(PyRep::Integer(prev)) => prev + 1,
                _ => 1,
            };
            snap.cluster_and_runtime
                .macho_global_config
                .insert("bundle_quasar_event".to_string(), PyRep::Integer(next));
        });
    }

    static TEST_BUNDLE_RPCS: &[RpcEntry] = &[rpc_entry(
        // rpc-lint: allow test-only synthetic bundle RPC fixture
        "bundleTestSvc",
        "EchoBundlePing",
        RpcDispatchHandler::Sync(bundle_rpc_echo),
    )];

    static TEST_BUNDLE_MODULES: &[CompiledRpcModule] = &[CompiledRpcModule {
        file: "services/bundle_test_synthetic.rs",
        rpcs: TEST_BUNDLE_RPCS,
    }];

    static TEST_BUNDLE_RPC_DESC: &[RpcFamilyDescriptor] = &[RpcFamilyDescriptor {
        family: "bundle_test_rpc_family",
        modules: TEST_BUNDLE_MODULES,
    }];

    static TEST_BUNDLE_SLASH_CMDS: &[SlashCommandEntry] = &[SlashCommandEntry {
        name: "bundleping",
        aliases: &["bping"],
        min_role: ROLE_GM,
        advertised: true,
        case_insensitive: true,
        usage: "/bundleping [arg]",
        description: "Test bundle slash command",
        detailed_usage: Some("Usage: /bundleping [arg] - bundle test help"),
        handler: SlashHandler::Sync(bundle_slash_echo),
    }];

    static TEST_BUNDLE_SLASH_DESC: &[SlashFamilyDescriptor] = &[SlashFamilyDescriptor {
        family: "bundle_test_slash_family",
        commands: TEST_BUNDLE_SLASH_CMDS,
    }];

    static TEST_BUNDLE_STARTUP: &[StartupGlobalSeedEntry] = &[
        StartupGlobalSeedEntry {
            name: "bundle_test_ctx_seed",
            action: StartupGlobalSeedAction::Context(hook_ctx_seed),
        },
        StartupGlobalSeedEntry {
            name: "bundle_test_repo_seed",
            action: StartupGlobalSeedAction::WorldRepo(hook_repo_seed),
        },
        StartupGlobalSeedEntry {
            name: "bundle_test_conditional_seed",
            action: StartupGlobalSeedAction::ConditionalMutSnapshot {
                needs_write: hook_cond_needs,
                apply: hook_cond_apply,
            },
        },
    ];

    static TEST_BUNDLE_GATEWAY_SEEDS: &[GatewayStartupSeedEntry] = &[GatewayStartupSeedEntry {
        name: "bundle_test_gateway_seed",
        requires_store_seed_flag: true,
        action: GatewayStartupSeedAction::RepoSde(hook_gateway_seed),
    }];

    static TEST_BUNDLE_TEARDOWN_SLOTS: &[TeardownHookRegistration] = &[TeardownHookRegistration {
        id: TeardownHookId::NotifyWatchlistPresence,
        handler: TeardownHookHandler::NotifyWatchlistPresence(hook_slot_watchlist),
    }];

    static TEST_BUNDLE_TEARDOWN_HOOKS: &[ServiceTeardownHook] = &[
        ServiceTeardownHook {
            name: "bundle_test_logout_hook",
            trigger: ServiceTeardownTrigger::Logout,
            handler: hook_logout_only,
        },
        ServiceTeardownHook {
            name: "bundle_test_disconnect_hook",
            trigger: ServiceTeardownTrigger::Disconnect,
            handler: hook_disconnect_only,
        },
        ServiceTeardownHook {
            name: "bundle_test_both_hook",
            trigger: ServiceTeardownTrigger::LogoutOrDisconnect,
            handler: hook_both,
        },
    ];

    static TEST_BUNDLE_QUASAR_REGISTRARS: &[QuasarServiceRegistration] = &[
        QuasarServiceRegistration {
            name: "bundle_test_quasar_registrar",
            register: register_bundle_quasar_service,
        },
    ];

    static TEST_BUNDLE_QUASAR_EVENT_HOOKS: &[QuasarEventHookRegistration] = &[
        QuasarEventHookRegistration {
            name: "bundle_test_quasar_event_hook",
            handler: on_bundle_quasar_event,
        },
    ];

    const TEST_BUNDLE: ServiceLayerBundle = ServiceLayerBundle::new("test_bundle")
        .with_rpc_descriptors(TEST_BUNDLE_RPC_DESC)
        .with_slash_descriptors(TEST_BUNDLE_SLASH_DESC)
        .with_startup_hooks(TEST_BUNDLE_STARTUP)
        .with_gateway_startup_hooks(TEST_BUNDLE_GATEWAY_SEEDS)
        .with_teardown_registrations(TEST_BUNDLE_TEARDOWN_SLOTS)
        .with_teardown_hooks(TEST_BUNDLE_TEARDOWN_HOOKS)
        .with_quasar_service_registrars(TEST_BUNDLE_QUASAR_REGISTRARS)
        .with_quasar_event_hooks(TEST_BUNDLE_QUASAR_EVENT_HOOKS);

    #[tokio::test]
    async fn service_layer_bundle_installs_and_invokes_all_hook_surfaces() {
        let baseline_quasar_registrars = bundle_test_ctx()
            .quasar_gateway
            .registered_service_registrars()
            .to_vec();

        let ctx = bundle_test_ctx().with_layer_bundles([TEST_BUNDLE]);
        assert_eq!(ctx.installed_service_layer_bundles(), vec!["test_bundle"]);

        // Startup hooks executed immediately upon bundle installation against isolated state.
        assert_eq!(read_ctx_marker(&ctx, "bundle_ctx_seeded"), Some(1));
        assert_eq!(read_db_marker(&ctx.db, "bundle_repo_seeded"), Some(1));
        assert_eq!(read_db_marker(&ctx.db, "bundle_seeded"), Some(42));
        assert_eq!(read_db_marker(&ctx.db, "bundle_gateway_seeded"), Some(1));

        // RPC dispatch routes directly through the extended compiled RPC registry.
        let mut session = SessionState::default();
        session.user_id = Some(100);
        session.character_id = Some(90_000_001);
        session.role = service_roles::ROLE_PLAYER | service_roles::ROLE_GM_MASK;
        let rpc_res = ctx
            .dispatch_rpc(
                &mut session,
                // rpc-lint: allow test-only synthetic bundle RPC fixture
                "bundleTestSvc",
                None,
                "EchoBundlePing",
                &[],
                &HashMap::new(),
                None,
            )
            .await
            .expect("bundle RPC response");
        assert_eq!(
            rpc_res,
            PyRep::String("bundle:bundleTestSvc.EchoBundlePing".to_string())
        );

        // Slash dispatch, "/" list query, "/help", and "/help <cmd>" all reflect bundle commands.
        assert!(ctx
            .slash_registry()
            .all_remote_slash_commands()
            .contains(&"bundleping"));
        let slash_res = dispatch_slash_command_async(
            &ctx,
            &mut session,
            "slash",
            &[PyRep::String("/bping hello".to_string())],
        )
        .await
        .expect("bundle slash command");
        assert_eq!(slash_res, PyRep::String("slash_bundle:hello".to_string()));

        let help_all = dispatch_slash_command_async(
            &ctx,
            &mut session,
            "slash",
            &[PyRep::String("/help".to_string())],
        )
        .await
        .expect("/help lists bundle command");
        let PyRep::String(help_all_str) = help_all else {
            panic!("expected string reply from /help, got {help_all:?}");
        };
        assert!(
            help_all_str.contains("/bundleping"),
            "/help output must include bundle-installed command: {help_all_str}"
        );

        let help_topic = dispatch_slash_command_async(
            &ctx,
            &mut session,
            "slash",
            &[PyRep::String("/help bundleping".to_string())],
        )
        .await
        .expect("/help bundleping succeeds");
        assert_eq!(
            help_topic,
            PyRep::String("Usage: /bundleping [arg] - bundle test help".to_string())
        );

        let list_err = dispatch_slash_command_async(
            &ctx,
            &mut session,
            "slash",
            &[PyRep::String("/".to_string())],
        )
        .await
        .expect_err("/ query returns SlashError reason list");
        assert!(
            list_err.message.contains("'bundleping'") || format!("{list_err:?}").contains("bundleping"),
            "list query must include bundleping: {list_err:?}"
        );

        // Teardown logout vs disconnect triggers & typed slot overrides both fire cleanly.
        let logout_spec =
            SessionTransitionSpec::for_kind(90_000_111, TransitionKind::Logout, "logout");
        let empty_departing = DepartingSceneSnapshot {
            sys_id: 0,
            dock_id: None,
            ship_id: 0,
            in_space: false,
        };
        run_post_db_pre_finalize_hooks_sync(&ctx, &logout_spec, &empty_departing, None);
        assert_eq!(
            read_ctx_marker(&ctx, "bundle_teardown_logout"),
            Some(90_000_111)
        );
        assert_eq!(read_ctx_marker(&ctx, "bundle_teardown_disconnect"), None);
        assert_eq!(read_ctx_marker(&ctx, "bundle_teardown_both"), Some(1));

        run_disconnect_teardown_sync(&ctx, 90_000_222, Some(&session));
        assert_eq!(
            read_ctx_marker(&ctx, "bundle_teardown_disconnect"),
            Some(90_000_222)
        );
        assert_eq!(
            read_ctx_marker(&ctx, "bundle_teardown_slot"),
            Some(90_000_222)
        );
        assert_eq!(read_ctx_marker(&ctx, "bundle_teardown_both"), Some(2));

        // Quasar built-in registrar list stays exact while all_registered_service_registrars includes bundles.
        assert_eq!(
            ctx.quasar_gateway.registered_service_registrars(),
            baseline_quasar_registrars.as_slice()
        );
        assert!(ctx
            .quasar_gateway
            .all_registered_service_registrars()
            .contains(&"bundle_test_quasar_registrar"));
        assert!(ctx
            .quasar_gateway
            .registered_event_hooks()
            .contains(&"bundle_test_quasar_event_hook"));
        assert!(ctx
            .quasar_gateway
            .handlers
            .read()
            .unwrap()
            .contains_key("eve_public.bundle.TestEchoRequest"));
        ctx.quasar_gateway.publish_event(
            &session,
            EvePublicEvent {
                occurred: None,
                uuid: Vec::new(),
                payload: Some(GoogleAny {
                    type_url: "type.googleapis.com/eve_public.bundle.TestEvent".to_string(),
                    value: Vec::new(),
                }),
                journey: Vec::new(),
                external_origin: String::new(),
                authoritative_context: None,
                application_instance_uuid: Vec::new(),
                trace_context: None,
            },
            1_000,
        );
        assert_eq!(read_db_marker(&ctx.db, "bundle_quasar_event"), Some(1));
    }

    #[test]
    fn duplicate_and_conflicting_bundles_are_rejected_atomically() {
        let mut ctx = bundle_test_ctx();
        let initial_rpc_count = ctx.rpc_registry.all_entries().len();
        let initial_slash_count = ctx.slash_registry().all_entries().len();

        static DUP_RPC_BUNDLE_ENTRIES: &[RpcEntry] = &[rpc_entry(
            "lookupSvc",
            "LookupCharacters",
            RpcDispatchHandler::Sync(bundle_rpc_echo),
        )];
        static DUP_RPC_MODS: &[CompiledRpcModule] = &[CompiledRpcModule {
            file: "services/dup_bundle_rpc_test.rs",
            rpcs: DUP_RPC_BUNDLE_ENTRIES,
        }];
        static DUP_RPC_DESC: &[RpcFamilyDescriptor] = &[RpcFamilyDescriptor {
            family: "dup_bundle_rpc_family",
            modules: DUP_RPC_MODS,
        }];
        let dup_rpc_bundle = ServiceLayerBundle::new("dup_rpc_bundle")
            .with_rpc_descriptors(DUP_RPC_DESC)
            .with_slash_descriptors(TEST_BUNDLE_SLASH_DESC);
        let err = ctx
            .try_install_service_layer_bundle(dup_rpc_bundle)
            .expect_err("duplicate RPC against defaults must fail");
        assert!(err.contains("duplicate compiled RPC registration: lookupSvc.LookupCharacters"));
        assert!(ctx.installed_service_layer_bundles().is_empty());
        assert_eq!(ctx.rpc_registry.all_entries().len(), initial_rpc_count);
        assert_eq!(ctx.slash_registry().all_entries().len(), initial_slash_count);

        static UNIQUE_RPC: &[RpcEntry] = &[rpc_entry(
            // rpc-lint: allow test-only synthetic bundle RPC fixture
            "bundleConflictSvc",
            "ConflictMethod",
            RpcDispatchHandler::Sync(bundle_rpc_echo),
        )];
        static UNIQUE_MODS: &[CompiledRpcModule] = &[CompiledRpcModule {
            file: "services/conflict_before_fail.rs",
            rpcs: UNIQUE_RPC,
        }];
        static UNIQUE_DESC: &[RpcFamilyDescriptor] = &[RpcFamilyDescriptor {
            family: "unique_before_slash_fail",
            modules: UNIQUE_MODS,
        }];
        static DUP_WHOAMI_SLASH: &[SlashCommandEntry] = &[SlashCommandEntry {
            name: "whoami",
            aliases: &[],
            min_role: ROLE_GM,
            advertised: true,
            case_insensitive: true,
            usage: "/whoami",
            description: "Collides with built-in /whoami",
            detailed_usage: None,
            handler: SlashHandler::Sync(bundle_slash_echo),
        }];
        static DUP_SLASH_DESC: &[SlashFamilyDescriptor] = &[SlashFamilyDescriptor {
            family: "dup_slash_bundle_family",
            commands: DUP_WHOAMI_SLASH,
        }];
        let bad_slash_bundle = ServiceLayerBundle::new("bad_slash_bundle")
            .with_rpc_descriptors(UNIQUE_DESC)
            .with_slash_descriptors(DUP_SLASH_DESC);
        let slash_err = ctx
            .try_install_service_layer_bundle(bad_slash_bundle)
            .expect_err("duplicate slash command must fail atomically");
        assert!(slash_err.contains("duplicate slash command registration: 'whoami'"));
        assert_eq!(ctx.rpc_registry.all_entries().len(), initial_rpc_count);
        assert!(ctx
            .rpc_registry
            // rpc-lint: allow test-only synthetic bundle RPC fixture
            .lookup("bundleConflictSvc", "ConflictMethod")
            .is_none());

        ctx.try_install_service_layer_bundle(TEST_BUNDLE)
            .expect("first bundle install succeeds");

        let dup_name_err = ctx
            .try_install_service_layer_bundle(ServiceLayerBundle::new("test_bundle"))
            .expect_err("duplicate bundle name must fail");
        assert!(dup_name_err.contains("duplicate service layer bundle registration"));

        let dup_slot_bundle = ServiceLayerBundle::new("second_bundle")
            .with_teardown_registrations(TEST_BUNDLE_TEARDOWN_SLOTS);
        let slot_err = ctx
            .try_install_service_layer_bundle(dup_slot_bundle)
            .expect_err("second bundle claiming same teardown slot must fail");
        assert!(slot_err.contains("duplicate teardown hook registration"));

        assert_eq!(ctx.installed_service_layer_bundles(), vec!["test_bundle"]);
    }

    #[test]
    fn weak_server_context_upgrade_sees_bundle_extended_rpc_registry() {
        let mut ctx = bundle_test_ctx();
        // Hold a strong clone of the pre-bundle RpcRegistry AND a weak handle across install to
        // verify ServerContextWeak::upgrade() never returns a stale pre-bundle RpcRegistry.
        let stale_rpc_keepalive = Arc::clone(&ctx.rpc_registry);
        let weak = ctx.downgrade();

        ctx.install_service_layer_bundle(
            ServiceLayerBundle::new("weak_upgrade_bundle")
                .with_rpc_descriptors(TEST_BUNDLE_RPC_DESC),
        );

        let upgraded = weak
            .upgrade()
            .expect("ServerContextWeak must stay valid and reflect updated bundle registries");
        assert!(upgraded
            .rpc_registry
            // rpc-lint: allow test-only synthetic bundle RPC fixture
            .lookup("bundleTestSvc", "EchoBundlePing")
            .is_some());
        assert!(stale_rpc_keepalive
            // rpc-lint: allow test-only synthetic bundle RPC fixture
            .lookup("bundleTestSvc", "EchoBundlePing")
            .is_none());
    }

    #[test]
    fn bundle_install_rejects_shared_context_clones_and_dispatch_scope() {
        let mut ctx = bundle_test_ctx();
        let cloned = ctx.clone();
        let err = ctx
            .try_install_service_layer_bundle(ServiceLayerBundle::new("clone_guard_bundle"))
            .expect_err("bundle install must fail while another ServerContext clone exists");
        assert!(err.contains("share this runtime state"));
        assert!(ctx.installed_service_layer_bundles().is_empty());
        drop(cloned);

        let scope = Arc::new(crate::router::cache_notifications::DispatchScope::new(
            Some(1),
            &*ctx.pending_notifications,
            &ctx.notify_tx,
        ));
        let mut scoped_ctx = ctx.with_dispatch_scope(scope);
        let scoped_err = scoped_ctx
            .try_install_service_layer_bundle(ServiceLayerBundle::new("scoped_guard_bundle"))
            .expect_err("bundle install must reject dispatch-scoped contexts");
        assert!(scoped_err.contains("dispatch-scoped ServerContext"));
    }

    #[test]
    fn quasar_reservation_conflict_leaves_zero_bundle_gateway_or_db_mutations() {
        let mut ctx = bundle_test_ctx();
        let initial_rpc_count = ctx.rpc_registry.all_entries().len();
        let initial_slash_count = ctx.slash_registry().all_entries().len();

        static PRE_EXISTING_EVENTS: &[QuasarEventHookRegistration] = &[
            QuasarEventHookRegistration {
                name: "conflict_quasar_event",
                handler: on_bundle_quasar_event,
            },
        ];
        ctx.quasar_gateway
            .try_install_event_hooks(PRE_EXISTING_EVENTS)
            .expect("pre-install direct Quasar event hook");

        static ROLLBACK_REGISTRARS: &[QuasarServiceRegistration] = &[
            QuasarServiceRegistration {
                name: "rollback_fresh_registrar",
                register: register_bundle_quasar_service,
            },
        ];
        static ROLLBACK_EVENTS: &[QuasarEventHookRegistration] = &[
            QuasarEventHookRegistration {
                name: "conflict_quasar_event",
                handler: on_bundle_quasar_event,
            },
        ];
        static ROLLBACK_GW_SEEDS: &[GatewayStartupSeedEntry] = &[GatewayStartupSeedEntry {
            name: "rollback_gateway_seed",
            requires_store_seed_flag: true,
            action: GatewayStartupSeedAction::RepoSde(hook_gateway_seed),
        }];
        static ROLLBACK_RPCS: &[RpcEntry] = &[rpc_entry(
            // rpc-lint: allow test-only synthetic bundle RPC fixture
            "bundleConflictSvc",
            "RollbackProbe",
            RpcDispatchHandler::Sync(bundle_rpc_echo),
        )];
        static ROLLBACK_MODS: &[CompiledRpcModule] = &[CompiledRpcModule {
            file: "services/rollback_probe_test.rs",
            rpcs: ROLLBACK_RPCS,
        }];
        static ROLLBACK_RPC_DESC: &[RpcFamilyDescriptor] = &[RpcFamilyDescriptor {
            family: "rollback_rpc_family",
            modules: ROLLBACK_MODS,
        }];

        let rollback_bundle = ServiceLayerBundle::new("rollback_bundle")
            .with_rpc_descriptors(ROLLBACK_RPC_DESC)
            .with_slash_descriptors(TEST_BUNDLE_SLASH_DESC)
            .with_gateway_startup_hooks(ROLLBACK_GW_SEEDS)
            .with_quasar_service_registrars(ROLLBACK_REGISTRARS)
            .with_quasar_event_hooks(ROLLBACK_EVENTS);

        let err = ctx
            .try_install_service_layer_bundle(rollback_bundle)
            .expect_err("conflicting Quasar event hook must fail atomically before commits or DB seeds");
        assert!(err.contains("duplicate Quasar event hook: conflict_quasar_event"));
        assert!(ctx.installed_service_layer_bundles().is_empty());
        assert_eq!(ctx.rpc_registry.all_entries().len(), initial_rpc_count);
        assert_eq!(ctx.slash_registry().all_entries().len(), initial_slash_count);
        assert!(read_db_marker(&ctx.db, "bundle_gateway_seeded").is_none());
        assert!(!ctx
            .quasar_gateway
            .all_registered_service_registrars()
            .contains(&"rollback_fresh_registrar"));
        assert!(!ctx
            .quasar_gateway
            .handlers
            .read()
            .unwrap()
            .contains_key("eve_public.bundle.TestEchoRequest"));
        assert_eq!(
            ctx.quasar_gateway
                .registered_event_hooks()
                .into_iter()
                .filter(|&n| n == "conflict_quasar_event")
                .count(),
            1
        );
    }
}
