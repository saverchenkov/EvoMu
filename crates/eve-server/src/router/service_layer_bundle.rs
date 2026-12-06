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
use eve_machonet::SessionState;

use crate::quasar_gateway::{QuasarEventHookRegistration, QuasarServiceRegistration};
use crate::router::context::ServerContext;
use crate::router::rpc_fault_policy::{
    apply_fault_policy_with_rules, apply_rpc_fault_policy as apply_core_rpc_fault_policy,
    RpcFaultPolicyRule,
};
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

/// Lifecycle callback contributed by a [`ServiceLayerBundle`] (context startup or downtime).
#[derive(Clone, Copy)]
pub struct ContextLifecycleHook {
    /// Globally unique non-empty identifier across all installed service-layer bundles.
    pub name: &'static str,
    /// Direct function pointer invoked as `handler(ctx)` outside registry locks.
    pub handler: fn(&ServerContext),
}

impl fmt::Debug for ContextLifecycleHook {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ContextLifecycleHook")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// Periodic clock-tick callback contributed by a [`ServiceLayerBundle`].
#[derive(Clone, Copy)]
pub struct ContextTickHook {
    /// Globally unique non-empty identifier across all installed service-layer bundles.
    pub name: &'static str,
    /// Direct function pointer invoked as `handler(ctx, now_unix)` outside registry locks.
    pub handler: fn(&ServerContext, i64),
}

impl fmt::Debug for ContextTickHook {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ContextTickHook")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// Runtime gameplay event emitted by `router/` for consumption by installed [`ServiceLayerBundle`]s (`#1682`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceGameplayEvent<'a> {
    /// Character scanned a cosmic signature in `solar_system_id` for the first time.
    SignatureScanned { char_id: i64, solar_system_id: u32 },
    /// Character cleared a PvE combat site of `site_category` in `solar_system_id`.
    CombatSiteCompleted {
        char_id: i64,
        solar_system_id: u32,
        site_category: &'a str,
    },
}

/// Gameplay-event callback contributed by a [`ServiceLayerBundle`].
#[derive(Clone, Copy)]
pub struct ContextGameplayEventHook {
    /// Globally unique non-empty identifier across all installed service-layer bundles.
    pub name: &'static str,
    /// Direct function pointer invoked as `handler(ctx, event)` outside registry locks.
    pub handler: fn(&ServerContext, ServiceGameplayEvent<'_>),
}

impl fmt::Debug for ContextGameplayEventHook {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ContextGameplayEventHook")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// Timing context passed to pre-skill clock-advancement callbacks (`#1682`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClockAdvanceContext {
    /// Server Unix timestamp prior to this clock-advancement step.
    pub prev_unix: u64,
    /// Server Unix timestamp after this clock-advancement step.
    pub now_unix: u64,
    /// Elapsed virtual seconds in this step.
    pub elapsed_secs: u64,
    /// `true` for synthetic jumps (`advance_secs`, `step_clock_tick`, `tick_wall_second`),
    /// `false` for continuous background cluster ticks (`tick_background_cluster`).
    pub is_synthetic_jump: bool,
}

/// Pre-skill clock-advancement callback contributed by a [`ServiceLayerBundle`].
#[derive(Clone, Copy)]
pub struct ContextClockAdvanceHook {
    /// Globally unique non-empty identifier across all installed service-layer bundles.
    pub name: &'static str,
    /// Direct function pointer invoked as `handler(ctx, clock)` outside registry locks.
    pub handler: fn(&ServerContext, ClockAdvanceContext),
}

impl fmt::Debug for ContextClockAdvanceHook {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ContextClockAdvanceHook")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// Per-session synchronization callback contributed by a [`ServiceLayerBundle`].
#[derive(Clone, Copy)]
pub struct ContextSessionSyncHook {
    /// Globally unique non-empty identifier across all installed service-layer bundles.
    pub name: &'static str,
    /// Direct function pointer invoked as `handler(ctx, session)` outside registry locks.
    pub handler: fn(&ServerContext, &mut SessionState),
}

impl fmt::Debug for ContextSessionSyncHook {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ContextSessionSyncHook")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// External ship gang-burst / pocket-dbuff callback contributed by a [`ServiceLayerBundle`].
#[derive(Clone, Copy)]
pub struct ContextShipGangBurstHook {
    /// Globally unique non-empty identifier across all installed service-layer bundles.
    pub name: &'static str,
    /// Direct function pointer invoked as `handler(ctx, char_id, ship_id, ship_type_id)` outside registry locks.
    pub handler: fn(&ServerContext, i64, i64, u32) -> Vec<eve_dogma::GangBurstEffect>,
}

impl fmt::Debug for ContextShipGangBurstHook {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ContextShipGangBurstHook")
            .field("name", &self.name)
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
    /// Read-only `(service, method)` RPC query pairs owned by this service layer.
    pub read_only_rpcs: &'static [(&'static str, &'static str)],
    /// Declarative soft-empty / log-suppression rules owned by this service layer.
    pub fault_policy_rules: &'static [RpcFaultPolicyRule],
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
    /// Ordered callbacks invoked once when this bundle is installed onto a [`ServerContext`].
    pub context_startup_hooks: &'static [ContextLifecycleHook],
    /// Ordered callbacks invoked during scheduled/synthetic daily downtime ticks.
    pub downtime_hooks: &'static [ContextLifecycleHook],
    /// Ordered callbacks invoked during periodic server clock-advancement ticks.
    pub periodic_tick_hooks: &'static [ContextTickHook],
    /// Ordered callbacks invoked when `router/` emits a [`ServiceGameplayEvent`].
    pub gameplay_event_hooks: &'static [ContextGameplayEventHook],
    /// Ordered pre-skill callbacks invoked during clock advancement with elapsed/jump context.
    pub clock_advance_hooks: &'static [ContextClockAdvanceHook],
    /// Ordered callbacks invoked from [`ServerContext::sync_session`].
    pub session_sync_hooks: &'static [ContextSessionSyncHook],
    /// Ordered callbacks contributing extra ship gang bursts / pocket dbuffs during fit builds.
    pub ship_gang_burst_hooks: &'static [ContextShipGangBurstHook],
}

impl ServiceLayerBundle {
    /// Creates an empty [`ServiceLayerBundle`] named `name` suitable for `const` builder chaining.
    pub const fn new(name: &'static str) -> Self {
        Self {
            name,
            rpc_descriptors: &[],
            read_only_rpcs: &[],
            fault_policy_rules: &[],
            slash_descriptors: &[],
            startup_hooks: &[],
            gateway_startup_hooks: &[],
            teardown_registrations: &[],
            teardown_hooks: &[],
            quasar_service_registrars: &[],
            quasar_event_hooks: &[],
            context_startup_hooks: &[],
            downtime_hooks: &[],
            periodic_tick_hooks: &[],
            gameplay_event_hooks: &[],
            clock_advance_hooks: &[],
            session_sync_hooks: &[],
            ship_gang_burst_hooks: &[],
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

    /// Attaches handler-audited read-only `(service, method)` RPC pairs for this layer.
    pub const fn with_read_only_rpcs(
        mut self,
        read_only_rpcs: &'static [(&'static str, &'static str)],
    ) -> Self {
        self.read_only_rpcs = read_only_rpcs;
        self
    }

    /// Attaches declarative RPC fault-policy rules for this layer.
    pub const fn with_fault_policy_rules(
        mut self,
        fault_policy_rules: &'static [RpcFaultPolicyRule],
    ) -> Self {
        self.fault_policy_rules = fault_policy_rules;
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

    /// Attaches ordered `ServerContext` lifecycle startup callbacks.
    pub const fn with_context_startup_hooks(
        mut self,
        context_startup_hooks: &'static [ContextLifecycleHook],
    ) -> Self {
        self.context_startup_hooks = context_startup_hooks;
        self
    }

    /// Attaches ordered scheduled/synthetic daily downtime callbacks.
    pub const fn with_downtime_hooks(
        mut self,
        downtime_hooks: &'static [ContextLifecycleHook],
    ) -> Self {
        self.downtime_hooks = downtime_hooks;
        self
    }

    /// Attaches ordered periodic server clock-advancement callbacks.
    pub const fn with_periodic_tick_hooks(
        mut self,
        periodic_tick_hooks: &'static [ContextTickHook],
    ) -> Self {
        self.periodic_tick_hooks = periodic_tick_hooks;
        self
    }

    /// Attaches ordered runtime gameplay-event callbacks.
    pub const fn with_gameplay_event_hooks(
        mut self,
        gameplay_event_hooks: &'static [ContextGameplayEventHook],
    ) -> Self {
        self.gameplay_event_hooks = gameplay_event_hooks;
        self
    }

    /// Attaches ordered pre-skill clock-advancement callbacks.
    pub const fn with_clock_advance_hooks(
        mut self,
        clock_advance_hooks: &'static [ContextClockAdvanceHook],
    ) -> Self {
        self.clock_advance_hooks = clock_advance_hooks;
        self
    }

    /// Attaches ordered per-session synchronization callbacks.
    pub const fn with_session_sync_hooks(
        mut self,
        session_sync_hooks: &'static [ContextSessionSyncHook],
    ) -> Self {
        self.session_sync_hooks = session_sync_hooks;
        self
    }

    /// Attaches ordered external ship gang-burst / pocket-dbuff callbacks.
    pub const fn with_ship_gang_burst_hooks(
        mut self,
        ship_gang_burst_hooks: &'static [ContextShipGangBurstHook],
    ) -> Self {
        self.ship_gang_burst_hooks = ship_gang_burst_hooks;
        self
    }
}

impl fmt::Debug for ServiceLayerBundle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServiceLayerBundle")
            .field("name", &self.name)
            .field("rpc_families", &self.rpc_descriptors.len())
            .field("read_only_rpcs", &self.read_only_rpcs.len())
            .field("fault_policy_rules", &self.fault_policy_rules.len())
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
            .field("context_startup_hooks", &self.context_startup_hooks.len())
            .field("downtime_hooks", &self.downtime_hooks.len())
            .field("periodic_tick_hooks", &self.periodic_tick_hooks.len())
            .field("gameplay_event_hooks", &self.gameplay_event_hooks.len())
            .field("clock_advance_hooks", &self.clock_advance_hooks.len())
            .field("session_sync_hooks", &self.session_sync_hooks.len())
            .field("ship_gang_burst_hooks", &self.ship_gang_burst_hooks.len())
            .finish()
    }
}

struct ServiceLayerRegistryState {
    installed_bundles: Vec<&'static str>,
    installed_bundle_names: HashSet<&'static str>,
    rpc_registry: Arc<RpcRegistry>,
    fault_policy_rules: Vec<RpcFaultPolicyRule>,
    /// Populated lazily on first slash lookup or bundle slash extension so contexts that never
    /// handle slash commands skip building `SlashRegistry::default_compiled()`.
    slash_registry: Option<Arc<SlashRegistry>>,
    teardown_hooks: TeardownHookTable,
    claimed_teardown_slots: HashSet<TeardownHookId>,
    extra_teardown_hooks: Vec<ServiceTeardownHook>,
    extra_teardown_hook_names: HashSet<&'static str>,
    extra_startup_hook_names: HashSet<&'static str>,
    extra_gateway_startup_hook_names: HashSet<&'static str>,
    context_startup_hook_names: HashSet<&'static str>,
    downtime_hooks: Vec<ContextLifecycleHook>,
    downtime_hook_names: HashSet<&'static str>,
    periodic_tick_hooks: Vec<ContextTickHook>,
    periodic_tick_hook_names: HashSet<&'static str>,
    gameplay_event_hooks: Vec<ContextGameplayEventHook>,
    gameplay_event_hook_names: HashSet<&'static str>,
    clock_advance_hooks: Vec<ContextClockAdvanceHook>,
    clock_advance_hook_names: HashSet<&'static str>,
    session_sync_hooks: Vec<ContextSessionSyncHook>,
    session_sync_hook_names: HashSet<&'static str>,
    ship_gang_burst_hooks: Vec<ContextShipGangBurstHook>,
    ship_gang_burst_hook_names: HashSet<&'static str>,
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
                rpc_registry,
                fault_policy_rules: Vec::new(),
                slash_registry: None,
                teardown_hooks: *crate::default_teardown_hooks(),
                claimed_teardown_slots: HashSet::new(),
                extra_teardown_hooks: Vec::new(),
                extra_teardown_hook_names: HashSet::new(),
                extra_startup_hook_names: HashSet::new(),
                extra_gateway_startup_hook_names: HashSet::new(),
                context_startup_hook_names: HashSet::new(),
                downtime_hooks: Vec::new(),
                downtime_hook_names: HashSet::new(),
                periodic_tick_hooks: Vec::new(),
                periodic_tick_hook_names: HashSet::new(),
                gameplay_event_hooks: Vec::new(),
                gameplay_event_hook_names: HashSet::new(),
                clock_advance_hooks: Vec::new(),
                clock_advance_hook_names: HashSet::new(),
                session_sync_hooks: Vec::new(),
                session_sync_hook_names: HashSet::new(),
                ship_gang_burst_hooks: Vec::new(),
                ship_gang_burst_hook_names: HashSet::new(),
            }),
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

    /// Applies core RPC fault policy rules followed by any installed bundle fault-policy rules.
    pub(crate) fn apply_rpc_fault_policy(
        &self,
        service: &str,
        method: &str,
        result: Result<eve_proto::PyRep, eve_proto::BridgeRpcError>,
    ) -> Result<eve_proto::PyRep, eve_proto::BridgeRpcError> {
        let res = apply_core_rpc_fault_policy(service, method, result);
        if res.is_ok() {
            return res;
        }
        let rules: Vec<RpcFaultPolicyRule> = {
            let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
            if guard.fault_policy_rules.is_empty() {
                return res;
            }
            guard.fault_policy_rules.clone()
        };
        apply_fault_policy_with_rules(&rules, service, method, res)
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

    /// Runs registered downtime callbacks in bundle installation order outside registry locks.
    pub(crate) fn invoke_downtime_hooks(&self, ctx: &ServerContext) {
        let handlers: Vec<fn(&ServerContext)> = {
            let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
            guard.downtime_hooks.iter().map(|hook| hook.handler).collect()
        };
        for handler in handlers {
            handler(ctx);
        }
    }

    /// Runs registered periodic tick callbacks in bundle installation order outside registry locks.
    pub(crate) fn invoke_periodic_tick_hooks(&self, ctx: &ServerContext, now_unix: i64) {
        let handlers: Vec<fn(&ServerContext, i64)> = {
            let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
            guard
                .periodic_tick_hooks
                .iter()
                .map(|hook| hook.handler)
                .collect()
        };
        for handler in handlers {
            handler(ctx, now_unix);
        }
    }

    /// Runs registered gameplay-event callbacks in bundle installation order outside registry locks.
    pub(crate) fn invoke_gameplay_event_hooks(
        &self,
        ctx: &ServerContext,
        event: ServiceGameplayEvent<'_>,
    ) {
        let handlers: Vec<fn(&ServerContext, ServiceGameplayEvent<'_>)> = {
            let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
            guard
                .gameplay_event_hooks
                .iter()
                .map(|hook| hook.handler)
                .collect()
        };
        for handler in handlers {
            handler(ctx, event);
        }
    }

    /// Runs registered clock-advance callbacks in bundle installation order outside registry locks.
    pub(crate) fn invoke_clock_advance_hooks(
        &self,
        ctx: &ServerContext,
        clock: ClockAdvanceContext,
    ) {
        let handlers: Vec<fn(&ServerContext, ClockAdvanceContext)> = {
            let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
            guard
                .clock_advance_hooks
                .iter()
                .map(|hook| hook.handler)
                .collect()
        };
        for handler in handlers {
            handler(ctx, clock);
        }
    }

    /// Runs registered per-session synchronization callbacks in bundle installation order outside registry locks.
    pub(crate) fn invoke_session_sync_hooks(
        &self,
        ctx: &ServerContext,
        session: &mut SessionState,
    ) {
        let handlers: Vec<fn(&ServerContext, &mut SessionState)> = {
            let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
            guard
                .session_sync_hooks
                .iter()
                .map(|hook| hook.handler)
                .collect()
        };
        for handler in handlers {
            handler(ctx, session);
        }
    }

    /// Collects external ship gang-burst contributions in bundle installation order outside registry locks.
    pub(crate) fn invoke_ship_gang_burst_hooks(
        &self,
        ctx: &ServerContext,
        char_id: i64,
        ship_id: i64,
        ship_type_id: u32,
    ) -> Vec<eve_dogma::GangBurstEffect> {
        let handlers: Vec<fn(&ServerContext, i64, i64, u32) -> Vec<eve_dogma::GangBurstEffect>> = {
            let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
            guard
                .ship_gang_burst_hooks
                .iter()
                .map(|hook| hook.handler)
                .collect()
        };
        let mut out = Vec::new();
        for handler in handlers {
            out.extend(handler(ctx, char_id, ship_id, ship_type_id));
        }
        out
    }

    fn validate_named_hook_slice<'a, I>(
        kind: &str,
        bundle_name: &str,
        names: I,
    ) -> Result<Vec<&'static str>, String>
    where
        I: IntoIterator<Item = &'static str>,
    {
        let mut seen = HashSet::new();
        let mut collected = Vec::new();
        for name in names {
            if name.trim().is_empty() {
                return Err(format!(
                    "{kind} in bundle '{bundle_name}' has empty name"
                ));
            }
            if !seen.insert(name) {
                return Err(format!(
                    "duplicate {kind} registration '{name}' within bundle '{bundle_name}'"
                ));
            }
            collected.push(name);
        }
        Ok(collected)
    }

    fn check_hook_names_unique(
        kind: &str,
        existing: &HashSet<&'static str>,
        candidate_names: &[&'static str],
    ) -> Result<(), String> {
        for &name in candidate_names {
            if existing.contains(name) {
                return Err(format!("duplicate {kind} registration: {name}"));
            }
        }
        Ok(())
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

        let teardown_names = Self::validate_named_hook_slice(
            "service teardown hook",
            bundle.name,
            bundle.teardown_hooks.iter().map(|h| h.name),
        )?;
        let context_startup_names = Self::validate_named_hook_slice(
            "context startup hook",
            bundle.name,
            bundle.context_startup_hooks.iter().map(|h| h.name),
        )?;
        let downtime_names = Self::validate_named_hook_slice(
            "downtime hook",
            bundle.name,
            bundle.downtime_hooks.iter().map(|h| h.name),
        )?;
        let periodic_tick_names = Self::validate_named_hook_slice(
            "periodic tick hook",
            bundle.name,
            bundle.periodic_tick_hooks.iter().map(|h| h.name),
        )?;
        let gameplay_event_names = Self::validate_named_hook_slice(
            "gameplay event hook",
            bundle.name,
            bundle.gameplay_event_hooks.iter().map(|h| h.name),
        )?;
        let clock_advance_names = Self::validate_named_hook_slice(
            "clock advance hook",
            bundle.name,
            bundle.clock_advance_hooks.iter().map(|h| h.name),
        )?;
        let session_sync_names = Self::validate_named_hook_slice(
            "session sync hook",
            bundle.name,
            bundle.session_sync_hooks.iter().map(|h| h.name),
        )?;
        let ship_gang_burst_names = Self::validate_named_hook_slice(
            "ship gang burst hook",
            bundle.name,
            bundle.ship_gang_burst_hooks.iter().map(|h| h.name),
        )?;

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
        Self::check_hook_names_unique(
            "service teardown hook",
            &guard.extra_teardown_hook_names,
            &teardown_names,
        )?;
        Self::check_hook_names_unique(
            "context startup hook",
            &guard.context_startup_hook_names,
            &context_startup_names,
        )?;
        Self::check_hook_names_unique(
            "downtime hook",
            &guard.downtime_hook_names,
            &downtime_names,
        )?;
        Self::check_hook_names_unique(
            "periodic tick hook",
            &guard.periodic_tick_hook_names,
            &periodic_tick_names,
        )?;
        Self::check_hook_names_unique(
            "gameplay event hook",
            &guard.gameplay_event_hook_names,
            &gameplay_event_names,
        )?;
        Self::check_hook_names_unique(
            "clock advance hook",
            &guard.clock_advance_hook_names,
            &clock_advance_names,
        )?;
        Self::check_hook_names_unique(
            "session sync hook",
            &guard.session_sync_hook_names,
            &session_sync_names,
        )?;
        Self::check_hook_names_unique(
            "ship gang burst hook",
            &guard.ship_gang_burst_hook_names,
            &ship_gang_burst_names,
        )?;
        for entry in bundle.teardown_registrations {
            if guard.claimed_teardown_slots.contains(&entry.id) {
                return Err(format!(
                    "duplicate teardown hook registration: {}",
                    entry.id.label()
                ));
            }
        }

        let staged_rpc = if bundle.rpc_descriptors.is_empty() && bundle.read_only_rpcs.is_empty() {
            if !bundle.fault_policy_rules.is_empty() {
                guard
                    .rpc_registry
                    .validate_fault_policy_table(bundle.fault_policy_rules)?;
            }
            None
        } else {
            let mut next_rpc = (*guard.rpc_registry).clone();
            if !bundle.rpc_descriptors.is_empty() {
                next_rpc.try_extend_from_descriptors(bundle.rpc_descriptors)?;
            }
            if !bundle.read_only_rpcs.is_empty() {
                next_rpc.try_apply_read_only_set(bundle.read_only_rpcs)?;
            }
            if !bundle.fault_policy_rules.is_empty() {
                next_rpc.validate_fault_policy_table(bundle.fault_policy_rules)?;
            }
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
        for hook in bundle.context_startup_hooks {
            guard.context_startup_hook_names.insert(hook.name);
        }
        for hook in bundle.downtime_hooks {
            guard.downtime_hook_names.insert(hook.name);
            guard.downtime_hooks.push(*hook);
        }
        for hook in bundle.periodic_tick_hooks {
            guard.periodic_tick_hook_names.insert(hook.name);
            guard.periodic_tick_hooks.push(*hook);
        }
        for hook in bundle.gameplay_event_hooks {
            guard.gameplay_event_hook_names.insert(hook.name);
            guard.gameplay_event_hooks.push(*hook);
        }
        guard
            .fault_policy_rules
            .extend_from_slice(bundle.fault_policy_rules);
        for hook in bundle.clock_advance_hooks {
            guard.clock_advance_hook_names.insert(hook.name);
            guard.clock_advance_hooks.push(*hook);
        }
        for hook in bundle.session_sync_hooks {
            guard.session_sync_hook_names.insert(hook.name);
            guard.session_sync_hooks.push(*hook);
        }
        for hook in bundle.ship_gang_burst_hooks {
            guard.ship_gang_burst_hook_names.insert(hook.name);
            guard.ship_gang_burst_hooks.push(*hook);
        }

        Arc::clone(&guard.rpc_registry)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    use eve_db::WorldRepository;
    use eve_machonet::service_roles;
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

    fn append_ctx_log(ctx: &ServerContext, key: &str, entry: &str) {
        let mut guard = ctx
            .global_config_values
            .write()
            .unwrap_or_else(|e| e.into_inner());
        let next = match guard.get(key) {
            Some(PyRep::String(prev)) if !prev.is_empty() => format!("{prev};{entry}"),
            _ => entry.to_string(),
        };
        guard.insert(key.to_string(), PyRep::String(next));
    }

    fn read_ctx_log(ctx: &ServerContext, key: &str) -> Vec<String> {
        let guard = ctx
            .global_config_values
            .read()
            .unwrap_or_else(|e| e.into_inner());
        match guard.get(key) {
            Some(PyRep::String(val)) if !val.is_empty() => {
                val.split(';').map(str::to_string).collect()
            }
            _ => Vec::new(),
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

    fn hook_ctx_startup_first(ctx: &ServerContext) {
        append_ctx_log(ctx, "bundle_context_startup_log", "startup_first");
    }

    fn hook_ctx_startup_second(ctx: &ServerContext) {
        append_ctx_log(ctx, "bundle_context_startup_log", "startup_second");
    }

    fn hook_ctx_startup_third(ctx: &ServerContext) {
        append_ctx_log(ctx, "bundle_context_startup_log", "startup_third");
    }

    fn hook_downtime_first(ctx: &ServerContext) {
        append_ctx_log(ctx, "bundle_downtime_log", "downtime_first");
    }

    fn hook_downtime_second(ctx: &ServerContext) {
        append_ctx_log(ctx, "bundle_downtime_log", "downtime_second");
    }

    fn hook_downtime_third(ctx: &ServerContext) {
        append_ctx_log(ctx, "bundle_downtime_log", "downtime_third");
    }

    fn hook_tick_first(ctx: &ServerContext, now_unix: i64) {
        append_ctx_log(ctx, "bundle_tick_log", &format!("tick_first@{now_unix}"));
    }

    fn hook_tick_second(ctx: &ServerContext, now_unix: i64) {
        append_ctx_log(ctx, "bundle_tick_log", &format!("tick_second@{now_unix}"));
    }

    fn hook_tick_third(ctx: &ServerContext, now_unix: i64) {
        append_ctx_log(ctx, "bundle_tick_log", &format!("tick_third@{now_unix}"));
    }

    fn hook_gameplay_first(ctx: &ServerContext, event: ServiceGameplayEvent<'_>) {
        let label = match event {
            ServiceGameplayEvent::SignatureScanned {
                char_id,
                solar_system_id,
            } => format!("gp_first:scan:{char_id}:{solar_system_id}"),
            ServiceGameplayEvent::CombatSiteCompleted {
                char_id,
                solar_system_id,
                site_category,
            } => format!("gp_first:site:{char_id}:{solar_system_id}:{site_category}"),
        };
        append_ctx_log(ctx, "bundle_gameplay_log", &label);
    }

    fn hook_gameplay_second(ctx: &ServerContext, event: ServiceGameplayEvent<'_>) {
        let label = match event {
            ServiceGameplayEvent::SignatureScanned {
                char_id,
                solar_system_id,
            } => format!("gp_second:scan:{char_id}:{solar_system_id}"),
            ServiceGameplayEvent::CombatSiteCompleted {
                char_id,
                solar_system_id,
                site_category,
            } => format!("gp_second:site:{char_id}:{solar_system_id}:{site_category}"),
        };
        append_ctx_log(ctx, "bundle_gameplay_log", &label);
    }

    fn hook_gameplay_third(ctx: &ServerContext, event: ServiceGameplayEvent<'_>) {
        let label = match event {
            ServiceGameplayEvent::SignatureScanned {
                char_id,
                solar_system_id,
            } => format!("gp_third:scan:{char_id}:{solar_system_id}"),
            ServiceGameplayEvent::CombatSiteCompleted {
                char_id,
                solar_system_id,
                site_category,
            } => format!("gp_third:site:{char_id}:{solar_system_id}:{site_category}"),
        };
        append_ctx_log(ctx, "bundle_gameplay_log", &label);
    }

    fn hook_clock_advance_first(ctx: &ServerContext, clock: ClockAdvanceContext) {
        append_ctx_log(
            ctx,
            "bundle_clock_advance_log",
            &format!(
                "ca_first:{}:{}:{}:{}",
                clock.prev_unix, clock.now_unix, clock.elapsed_secs, clock.is_synthetic_jump
            ),
        );
    }

    fn hook_clock_advance_second(ctx: &ServerContext, clock: ClockAdvanceContext) {
        append_ctx_log(
            ctx,
            "bundle_clock_advance_log",
            &format!(
                "ca_second:{}:{}:{}:{}",
                clock.prev_unix, clock.now_unix, clock.elapsed_secs, clock.is_synthetic_jump
            ),
        );
    }

    fn hook_clock_advance_third(ctx: &ServerContext, clock: ClockAdvanceContext) {
        append_ctx_log(
            ctx,
            "bundle_clock_advance_log",
            &format!(
                "ca_third:{}:{}:{}:{}",
                clock.prev_unix, clock.now_unix, clock.elapsed_secs, clock.is_synthetic_jump
            ),
        );
    }

    fn hook_session_sync_first(ctx: &ServerContext, session: &mut SessionState) {
        append_ctx_log(ctx, "bundle_session_sync_log", "ss_first");
        session.solar_system_id = Some(30_000_142);
    }

    fn hook_session_sync_second(ctx: &ServerContext, session: &mut SessionState) {
        append_ctx_log(ctx, "bundle_session_sync_log", "ss_second");
        session.ship_id = Some(100_000_999);
    }

    fn hook_session_sync_third(ctx: &ServerContext, session: &mut SessionState) {
        append_ctx_log(ctx, "bundle_session_sync_log", "ss_third");
        session.station_id = Some(60_003_760);
    }

    fn hook_gang_burst_first(
        _ctx: &ServerContext,
        char_id: i64,
        ship_id: i64,
        ship_type_id: u32,
    ) -> Vec<eve_dogma::GangBurstEffect> {
        vec![eve_dogma::GangBurstEffect {
            source_item_id: char_id + ship_id,
            source_type_id: Some(ship_type_id),
            dbuff_id: Some(901),
            value: 10.0,
            modifiers: Vec::new(),
        }]
    }

    fn hook_gang_burst_second(
        _ctx: &ServerContext,
        _char_id: i64,
        _ship_id: i64,
        _ship_type_id: u32,
    ) -> Vec<eve_dogma::GangBurstEffect> {
        vec![eve_dogma::GangBurstEffect {
            source_item_id: 902,
            source_type_id: None,
            dbuff_id: Some(902),
            value: 20.0,
            modifiers: Vec::new(),
        }]
    }

    fn hook_gang_burst_third(
        _ctx: &ServerContext,
        _char_id: i64,
        _ship_id: i64,
        _ship_type_id: u32,
    ) -> Vec<eve_dogma::GangBurstEffect> {
        vec![eve_dogma::GangBurstEffect {
            source_item_id: 903,
            source_type_id: None,
            dbuff_id: Some(903),
            value: 30.0,
            modifiers: Vec::new(),
        }]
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

    static TEST_BUNDLE_CONTEXT_STARTUP_HOOKS: &[ContextLifecycleHook] = &[
        ContextLifecycleHook {
            name: "bundle_test_context_startup_first",
            handler: hook_ctx_startup_first,
        },
        ContextLifecycleHook {
            name: "bundle_test_context_startup_second",
            handler: hook_ctx_startup_second,
        },
    ];

    static TEST_BUNDLE_DOWNTIME_HOOKS: &[ContextLifecycleHook] = &[
        ContextLifecycleHook {
            name: "bundle_test_downtime_first",
            handler: hook_downtime_first,
        },
        ContextLifecycleHook {
            name: "bundle_test_downtime_second",
            handler: hook_downtime_second,
        },
    ];

    static TEST_BUNDLE_PERIODIC_TICK_HOOKS: &[ContextTickHook] = &[
        ContextTickHook {
            name: "bundle_test_tick_first",
            handler: hook_tick_first,
        },
        ContextTickHook {
            name: "bundle_test_tick_second",
            handler: hook_tick_second,
        },
    ];

    static TEST_BUNDLE_GAMEPLAY_EVENT_HOOKS: &[ContextGameplayEventHook] = &[
        ContextGameplayEventHook {
            name: "bundle_test_gameplay_first",
            handler: hook_gameplay_first,
        },
        ContextGameplayEventHook {
            name: "bundle_test_gameplay_second",
            handler: hook_gameplay_second,
        },
    ];

    static TEST_BUNDLE_CLOCK_ADVANCE_HOOKS: &[ContextClockAdvanceHook] = &[
        ContextClockAdvanceHook {
            name: "bundle_test_clock_advance_first",
            handler: hook_clock_advance_first,
        },
        ContextClockAdvanceHook {
            name: "bundle_test_clock_advance_second",
            handler: hook_clock_advance_second,
        },
    ];

    static TEST_BUNDLE_SESSION_SYNC_HOOKS: &[ContextSessionSyncHook] = &[
        ContextSessionSyncHook {
            name: "bundle_test_session_sync_first",
            handler: hook_session_sync_first,
        },
        ContextSessionSyncHook {
            name: "bundle_test_session_sync_second",
            handler: hook_session_sync_second,
        },
    ];

    static TEST_BUNDLE_SHIP_GANG_BURST_HOOKS: &[ContextShipGangBurstHook] = &[
        ContextShipGangBurstHook {
            name: "bundle_test_gang_burst_first",
            handler: hook_gang_burst_first,
        },
        ContextShipGangBurstHook {
            name: "bundle_test_gang_burst_second",
            handler: hook_gang_burst_second,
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
        .with_quasar_event_hooks(TEST_BUNDLE_QUASAR_EVENT_HOOKS)
        .with_context_startup_hooks(TEST_BUNDLE_CONTEXT_STARTUP_HOOKS)
        .with_downtime_hooks(TEST_BUNDLE_DOWNTIME_HOOKS)
        .with_periodic_tick_hooks(TEST_BUNDLE_PERIODIC_TICK_HOOKS)
        .with_gameplay_event_hooks(TEST_BUNDLE_GAMEPLAY_EVENT_HOOKS)
        .with_clock_advance_hooks(TEST_BUNDLE_CLOCK_ADVANCE_HOOKS)
        .with_session_sync_hooks(TEST_BUNDLE_SESSION_SYNC_HOOKS)
        .with_ship_gang_burst_hooks(TEST_BUNDLE_SHIP_GANG_BURST_HOOKS);

    #[tokio::test]
    async fn service_layer_bundle_installs_and_invokes_all_hook_surfaces() {
        let base_ctx = bundle_test_ctx();
        let baseline_bundles = base_ctx.installed_service_layer_bundles();
        let baseline_quasar_registrars = base_ctx
            .quasar_gateway
            .registered_service_registrars()
            .to_vec();

        let ctx = base_ctx.with_layer_bundles([TEST_BUNDLE]);
        let mut expected_bundles = baseline_bundles.clone();
        expected_bundles.push("test_bundle");
        assert_eq!(ctx.installed_service_layer_bundles(), expected_bundles);

        // Startup hooks + context startup hooks executed immediately in exact slice order.
        assert_eq!(read_ctx_marker(&ctx, "bundle_ctx_seeded"), Some(1));
        assert_eq!(read_db_marker(&ctx.db, "bundle_repo_seeded"), Some(1));
        assert_eq!(read_db_marker(&ctx.db, "bundle_seeded"), Some(42));
        assert_eq!(read_db_marker(&ctx.db, "bundle_gateway_seeded"), Some(1));
        assert_eq!(
            read_ctx_log(&ctx, "bundle_context_startup_log"),
            vec!["startup_first", "startup_second"]
        );

        ctx.run_service_layer_downtime_hooks();
        assert_eq!(
            read_ctx_log(&ctx, "bundle_downtime_log"),
            vec!["downtime_first", "downtime_second"]
        );
        ctx.run_service_layer_periodic_tick_hooks(1_700_000_123);
        assert_eq!(
            read_ctx_log(&ctx, "bundle_tick_log"),
            vec!["tick_first@1700000123", "tick_second@1700000123"]
        );

        ctx.emit_service_layer_gameplay_event(ServiceGameplayEvent::SignatureScanned {
            char_id: 90_000_001,
            solar_system_id: 30_000_142,
        });
        ctx.emit_service_layer_gameplay_event(ServiceGameplayEvent::CombatSiteCompleted {
            char_id: 90_000_001,
            solar_system_id: 30_000_142,
            site_category: "CombatAnomaly",
        });
        assert_eq!(
            read_ctx_log(&ctx, "bundle_gameplay_log"),
            vec![
                "gp_first:scan:90000001:30000142",
                "gp_second:scan:90000001:30000142",
                "gp_first:site:90000001:30000142:CombatAnomaly",
                "gp_second:site:90000001:30000142:CombatAnomaly",
            ]
        );

        ctx.run_service_layer_clock_advance_hooks(ClockAdvanceContext {
            prev_unix: 100,
            now_unix: 160,
            elapsed_secs: 60,
            is_synthetic_jump: true,
        });
        assert_eq!(
            read_ctx_log(&ctx, "bundle_clock_advance_log"),
            vec!["ca_first:100:160:60:true", "ca_second:100:160:60:true"]
        );

        let mut test_sess = SessionState::default();
        ctx.service_layers
            .invoke_session_sync_hooks(&ctx, &mut test_sess);
        assert_eq!(test_sess.solar_system_id, Some(30_000_142));
        assert_eq!(test_sess.ship_id, Some(100_000_999));
        assert_eq!(
            read_ctx_log(&ctx, "bundle_session_sync_log"),
            vec!["ss_first", "ss_second"]
        );

        let extra_bursts = ctx
            .service_layers
            .invoke_ship_gang_burst_hooks(&ctx, 10, 20, 587);
        assert_eq!(
            extra_bursts
                .iter()
                .map(|b| (b.source_item_id, b.dbuff_id))
                .collect::<Vec<_>>(),
            vec![(30, Some(901)), (902, Some(902))]
        );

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
        let baseline_bundles = ctx.installed_service_layer_bundles();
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
        assert_eq!(ctx.installed_service_layer_bundles(), baseline_bundles);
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
        static DUP_ACHIEVEMENTS_SLASH: &[SlashCommandEntry] = &[SlashCommandEntry {
            name: "achievements",
            aliases: &[],
            min_role: ROLE_GM,
            advertised: true,
            case_insensitive: true,
            usage: "/achievements",
            description: "Collides with built-in /achievements",
            detailed_usage: None,
            handler: SlashHandler::Sync(bundle_slash_echo),
        }];
        static DUP_SLASH_DESC: &[SlashFamilyDescriptor] = &[SlashFamilyDescriptor {
            family: "dup_slash_bundle_family",
            commands: DUP_ACHIEVEMENTS_SLASH,
        }];
        let bad_slash_bundle = ServiceLayerBundle::new("bad_slash_bundle")
            .with_rpc_descriptors(UNIQUE_DESC)
            .with_slash_descriptors(DUP_SLASH_DESC);
        let slash_err = ctx
            .try_install_service_layer_bundle(bad_slash_bundle)
            .expect_err("duplicate slash command must fail atomically");
        assert!(slash_err.contains("duplicate slash command registration: 'achievements'"));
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

        let mut expected_bundles = baseline_bundles;
        expected_bundles.push("test_bundle");
        assert_eq!(ctx.installed_service_layer_bundles(), expected_bundles);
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
        let baseline_bundles = ctx.installed_service_layer_bundles();
        let cloned = ctx.clone();
        let err = ctx
            .try_install_service_layer_bundle(ServiceLayerBundle::new("clone_guard_bundle"))
            .expect_err("bundle install must fail while another ServerContext clone exists");
        assert!(err.contains("share this runtime state"));
        assert_eq!(ctx.installed_service_layer_bundles(), baseline_bundles);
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
        let baseline_bundles = ctx.installed_service_layer_bundles();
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
        assert_eq!(ctx.installed_service_layer_bundles(), baseline_bundles);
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

    #[test]
    fn lifecycle_and_tick_hooks_preserve_order_and_reject_duplicates_atomically() {
        static SECOND_STARTUP: &[ContextLifecycleHook] = &[ContextLifecycleHook {
            name: "bundle_test_context_startup_third",
            handler: hook_ctx_startup_third,
        }];
        static SECOND_DOWNTIME: &[ContextLifecycleHook] = &[ContextLifecycleHook {
            name: "bundle_test_downtime_third",
            handler: hook_downtime_third,
        }];
        static SECOND_TICK: &[ContextTickHook] = &[ContextTickHook {
            name: "bundle_test_tick_third",
            handler: hook_tick_third,
        }];
        static SECOND_GAMEPLAY: &[ContextGameplayEventHook] = &[ContextGameplayEventHook {
            name: "bundle_test_gameplay_third",
            handler: hook_gameplay_third,
        }];
        static SECOND_CLOCK_ADVANCE: &[ContextClockAdvanceHook] = &[ContextClockAdvanceHook {
            name: "bundle_test_clock_advance_third",
            handler: hook_clock_advance_third,
        }];
        static SECOND_SESSION_SYNC: &[ContextSessionSyncHook] = &[ContextSessionSyncHook {
            name: "bundle_test_session_sync_third",
            handler: hook_session_sync_third,
        }];
        static SECOND_GANG_BURST: &[ContextShipGangBurstHook] = &[ContextShipGangBurstHook {
            name: "bundle_test_gang_burst_third",
            handler: hook_gang_burst_third,
        }];

        let mut ctx = bundle_test_ctx();
        let baseline_bundles = ctx.installed_service_layer_bundles();
        let initial_rpc_count = ctx.rpc_registry.all_entries().len();
        let initial_slash_count = ctx.slash_registry().all_entries().len();

        // Install first bundle carrying all lifecycle/tick/sync/burst surfaces.
        ctx.try_install_service_layer_bundle(
            ServiceLayerBundle::new("lifecycle_primary")
                .with_context_startup_hooks(TEST_BUNDLE_CONTEXT_STARTUP_HOOKS)
                .with_downtime_hooks(TEST_BUNDLE_DOWNTIME_HOOKS)
                .with_periodic_tick_hooks(TEST_BUNDLE_PERIODIC_TICK_HOOKS)
                .with_gameplay_event_hooks(TEST_BUNDLE_GAMEPLAY_EVENT_HOOKS)
                .with_clock_advance_hooks(TEST_BUNDLE_CLOCK_ADVANCE_HOOKS)
                .with_session_sync_hooks(TEST_BUNDLE_SESSION_SYNC_HOOKS)
                .with_ship_gang_burst_hooks(TEST_BUNDLE_SHIP_GANG_BURST_HOOKS),
        )
        .expect("primary lifecycle bundle installs");
        assert_eq!(
            read_ctx_log(&ctx, "bundle_context_startup_log"),
            vec!["startup_first", "startup_second"]
        );

        // Install second bundle: prior context_startup_hooks must NOT re-fire, while downtime and
        // periodic tick hooks append in deterministic cross-bundle installation order.
        ctx.try_install_service_layer_bundle(
            ServiceLayerBundle::new("lifecycle_secondary")
                .with_context_startup_hooks(SECOND_STARTUP)
                .with_downtime_hooks(SECOND_DOWNTIME)
                .with_periodic_tick_hooks(SECOND_TICK)
                .with_gameplay_event_hooks(SECOND_GAMEPLAY)
                .with_clock_advance_hooks(SECOND_CLOCK_ADVANCE)
                .with_session_sync_hooks(SECOND_SESSION_SYNC)
                .with_ship_gang_burst_hooks(SECOND_GANG_BURST),
        )
        .expect("secondary lifecycle bundle installs");
        assert_eq!(
            read_ctx_log(&ctx, "bundle_context_startup_log"),
            vec!["startup_first", "startup_second", "startup_third"]
        );

        ctx.run_service_layer_downtime_hooks();
        assert_eq!(
            read_ctx_log(&ctx, "bundle_downtime_log"),
            vec!["downtime_first", "downtime_second", "downtime_third"]
        );
        ctx.run_service_layer_periodic_tick_hooks(42_424);
        assert_eq!(
            read_ctx_log(&ctx, "bundle_tick_log"),
            vec![
                "tick_first@42424",
                "tick_second@42424",
                "tick_third@42424",
            ]
        );

        // Empty-name & intra-bundle duplicates are rejected before any mutation across all 3 surfaces.
        static EMPTY_LIFECYCLE: &[ContextLifecycleHook] = &[ContextLifecycleHook {
            name: "  ",
            handler: hook_ctx_startup_first,
        }];
        static EMPTY_TICK: &[ContextTickHook] = &[ContextTickHook {
            name: "",
            handler: hook_tick_first,
        }];
        static EMPTY_GAMEPLAY: &[ContextGameplayEventHook] = &[ContextGameplayEventHook {
            name: " ",
            handler: hook_gameplay_first,
        }];
        static EMPTY_CLOCK_ADVANCE: &[ContextClockAdvanceHook] = &[ContextClockAdvanceHook {
            name: "",
            handler: hook_clock_advance_first,
        }];
        static EMPTY_SESSION_SYNC: &[ContextSessionSyncHook] = &[ContextSessionSyncHook {
            name: "  ",
            handler: hook_session_sync_first,
        }];
        static EMPTY_GANG_BURST: &[ContextShipGangBurstHook] = &[ContextShipGangBurstHook {
            name: "",
            handler: hook_gang_burst_first,
        }];
        static INTRA_DUP_LIFECYCLE: &[ContextLifecycleHook] = &[
            ContextLifecycleHook {
                name: "intra_dup_hook",
                handler: hook_downtime_first,
            },
            ContextLifecycleHook {
                name: "intra_dup_hook",
                handler: hook_downtime_second,
            },
        ];
        static INTRA_DUP_TICK: &[ContextTickHook] = &[
            ContextTickHook {
                name: "intra_dup_tick",
                handler: hook_tick_first,
            },
            ContextTickHook {
                name: "intra_dup_tick",
                handler: hook_tick_second,
            },
        ];
        static INTRA_DUP_GAMEPLAY: &[ContextGameplayEventHook] = &[
            ContextGameplayEventHook {
                name: "intra_dup_gameplay",
                handler: hook_gameplay_first,
            },
            ContextGameplayEventHook {
                name: "intra_dup_gameplay",
                handler: hook_gameplay_second,
            },
        ];
        static INTRA_DUP_CLOCK_ADVANCE: &[ContextClockAdvanceHook] = &[
            ContextClockAdvanceHook {
                name: "intra_dup_ca",
                handler: hook_clock_advance_first,
            },
            ContextClockAdvanceHook {
                name: "intra_dup_ca",
                handler: hook_clock_advance_second,
            },
        ];
        static INTRA_DUP_SESSION_SYNC: &[ContextSessionSyncHook] = &[
            ContextSessionSyncHook {
                name: "intra_dup_ss",
                handler: hook_session_sync_first,
            },
            ContextSessionSyncHook {
                name: "intra_dup_ss",
                handler: hook_session_sync_second,
            },
        ];
        static INTRA_DUP_GANG_BURST: &[ContextShipGangBurstHook] = &[
            ContextShipGangBurstHook {
                name: "intra_dup_gb",
                handler: hook_gang_burst_first,
            },
            ContextShipGangBurstHook {
                name: "intra_dup_gb",
                handler: hook_gang_burst_second,
            },
        ];

        for (label, bad_bundle, expected_substr) in [
            (
                "empty context startup name",
                ServiceLayerBundle::new("bad_empty_startup").with_context_startup_hooks(EMPTY_LIFECYCLE),
                "context startup hook in bundle 'bad_empty_startup' has empty name",
            ),
            (
                "empty downtime name",
                ServiceLayerBundle::new("bad_empty_dt").with_downtime_hooks(EMPTY_LIFECYCLE),
                "downtime hook in bundle 'bad_empty_dt' has empty name",
            ),
            (
                "empty periodic tick name",
                ServiceLayerBundle::new("bad_empty_tick").with_periodic_tick_hooks(EMPTY_TICK),
                "periodic tick hook in bundle 'bad_empty_tick' has empty name",
            ),
            (
                "empty gameplay event name",
                ServiceLayerBundle::new("bad_empty_gameplay").with_gameplay_event_hooks(EMPTY_GAMEPLAY),
                "gameplay event hook in bundle 'bad_empty_gameplay' has empty name",
            ),
            (
                "intra-bundle context startup dup",
                ServiceLayerBundle::new("bad_intra_startup").with_context_startup_hooks(INTRA_DUP_LIFECYCLE),
                "duplicate context startup hook registration 'intra_dup_hook'",
            ),
            (
                "intra-bundle downtime dup",
                ServiceLayerBundle::new("bad_intra_dt").with_downtime_hooks(INTRA_DUP_LIFECYCLE),
                "duplicate downtime hook registration 'intra_dup_hook'",
            ),
            (
                "intra-bundle periodic tick dup",
                ServiceLayerBundle::new("bad_intra_tick").with_periodic_tick_hooks(INTRA_DUP_TICK),
                "duplicate periodic tick hook registration 'intra_dup_tick'",
            ),
            (
                "intra-bundle gameplay event dup",
                ServiceLayerBundle::new("bad_intra_gameplay").with_gameplay_event_hooks(INTRA_DUP_GAMEPLAY),
                "duplicate gameplay event hook registration 'intra_dup_gameplay'",
            ),
            (
                "empty clock advance name",
                ServiceLayerBundle::new("bad_empty_ca").with_clock_advance_hooks(EMPTY_CLOCK_ADVANCE),
                "clock advance hook in bundle 'bad_empty_ca' has empty name",
            ),
            (
                "empty session sync name",
                ServiceLayerBundle::new("bad_empty_ss").with_session_sync_hooks(EMPTY_SESSION_SYNC),
                "session sync hook in bundle 'bad_empty_ss' has empty name",
            ),
            (
                "empty ship gang burst name",
                ServiceLayerBundle::new("bad_empty_gb").with_ship_gang_burst_hooks(EMPTY_GANG_BURST),
                "ship gang burst hook in bundle 'bad_empty_gb' has empty name",
            ),
            (
                "intra-bundle clock advance dup",
                ServiceLayerBundle::new("bad_intra_ca").with_clock_advance_hooks(INTRA_DUP_CLOCK_ADVANCE),
                "duplicate clock advance hook registration 'intra_dup_ca'",
            ),
            (
                "intra-bundle session sync dup",
                ServiceLayerBundle::new("bad_intra_ss").with_session_sync_hooks(INTRA_DUP_SESSION_SYNC),
                "duplicate session sync hook registration 'intra_dup_ss'",
            ),
            (
                "intra-bundle ship gang burst dup",
                ServiceLayerBundle::new("bad_intra_gb").with_ship_gang_burst_hooks(INTRA_DUP_GANG_BURST),
                "duplicate ship gang burst hook registration 'intra_dup_gb'",
            ),
        ] {
            let err = ctx
                .try_install_service_layer_bundle(bad_bundle)
                .expect_err(&format!("{label}: expected Err"));
            assert!(err.contains(expected_substr), "{label}: got '{err}'");
        }

        // Cross-bundle duplicates on each surface reject atomically with zero partial registration
        // and zero side effects on RPC, slash, Quasar, or DB startup state.
        static DUP_STARTUP: &[ContextLifecycleHook] = &[ContextLifecycleHook {
            name: "bundle_test_context_startup_first",
            handler: hook_ctx_startup_third,
        }];
        static DUP_DOWNTIME: &[ContextLifecycleHook] = &[ContextLifecycleHook {
            name: "bundle_test_downtime_second",
            handler: hook_downtime_third,
        }];
        static DUP_TICK: &[ContextTickHook] = &[ContextTickHook {
            name: "bundle_test_tick_first",
            handler: hook_tick_third,
        }];
        static DUP_GAMEPLAY: &[ContextGameplayEventHook] = &[ContextGameplayEventHook {
            name: "bundle_test_gameplay_first",
            handler: hook_gameplay_third,
        }];
        static DUP_CLOCK_ADVANCE: &[ContextClockAdvanceHook] = &[ContextClockAdvanceHook {
            name: "bundle_test_clock_advance_first",
            handler: hook_clock_advance_third,
        }];
        static DUP_SESSION_SYNC: &[ContextSessionSyncHook] = &[ContextSessionSyncHook {
            name: "bundle_test_session_sync_first",
            handler: hook_session_sync_third,
        }];
        static DUP_GANG_BURST: &[ContextShipGangBurstHook] = &[ContextShipGangBurstHook {
            name: "bundle_test_gang_burst_first",
            handler: hook_gang_burst_third,
        }];
        static FRESH_STARTUP: &[ContextLifecycleHook] = &[ContextLifecycleHook {
            name: "rollback_fresh_startup",
            handler: hook_ctx_startup_third,
        }];
        static FRESH_DOWNTIME: &[ContextLifecycleHook] = &[ContextLifecycleHook {
            name: "rollback_fresh_downtime",
            handler: hook_downtime_third,
        }];
        static FRESH_TICK: &[ContextTickHook] = &[ContextTickHook {
            name: "rollback_fresh_tick",
            handler: hook_tick_third,
        }];
        static FRESH_GAMEPLAY: &[ContextGameplayEventHook] = &[ContextGameplayEventHook {
            name: "rollback_fresh_gameplay",
            handler: hook_gameplay_third,
        }];
        static FRESH_CLOCK_ADVANCE: &[ContextClockAdvanceHook] = &[ContextClockAdvanceHook {
            name: "rollback_fresh_clock_advance",
            handler: hook_clock_advance_third,
        }];
        static FRESH_SESSION_SYNC: &[ContextSessionSyncHook] = &[ContextSessionSyncHook {
            name: "rollback_fresh_session_sync",
            handler: hook_session_sync_third,
        }];
        static FRESH_GANG_BURST: &[ContextShipGangBurstHook] = &[ContextShipGangBurstHook {
            name: "rollback_fresh_gang_burst",
            handler: hook_gang_burst_third,
        }];
        static FRESH_RPC_ENTRIES: &[RpcEntry] = &[rpc_entry(
            // rpc-lint: allow test-only synthetic bundle RPC fixture
            "bundleConflictSvc",
            "LifecycleRollbackProbe",
            RpcDispatchHandler::Sync(bundle_rpc_echo),
        )];
        static FRESH_MODS: &[CompiledRpcModule] = &[CompiledRpcModule {
            file: "services/lifecycle_rollback_test.rs",
            rpcs: FRESH_RPC_ENTRIES,
        }];
        static FRESH_RPC_DESC: &[RpcFamilyDescriptor] = &[RpcFamilyDescriptor {
            family: "lifecycle_rollback_rpc_family",
            modules: FRESH_MODS,
        }];
        static FRESH_GW_SEEDS: &[GatewayStartupSeedEntry] = &[GatewayStartupSeedEntry {
            name: "lifecycle_rollback_gateway_seed",
            requires_store_seed_flag: true,
            action: GatewayStartupSeedAction::RepoSde(hook_gateway_seed),
        }];

        for (label, bad_bundle, expected_substr) in [
            (
                "cross-bundle context startup dup",
                ServiceLayerBundle::new("dup_cross_startup")
                    .with_rpc_descriptors(FRESH_RPC_DESC)
                    .with_gateway_startup_hooks(FRESH_GW_SEEDS)
                    .with_context_startup_hooks(DUP_STARTUP)
                    .with_downtime_hooks(FRESH_DOWNTIME)
                    .with_periodic_tick_hooks(FRESH_TICK),
                "duplicate context startup hook registration: bundle_test_context_startup_first",
            ),
            (
                "cross-bundle downtime dup",
                ServiceLayerBundle::new("dup_cross_dt")
                    .with_rpc_descriptors(FRESH_RPC_DESC)
                    .with_gateway_startup_hooks(FRESH_GW_SEEDS)
                    .with_context_startup_hooks(FRESH_STARTUP)
                    .with_downtime_hooks(DUP_DOWNTIME)
                    .with_periodic_tick_hooks(FRESH_TICK),
                "duplicate downtime hook registration: bundle_test_downtime_second",
            ),
            (
                "cross-bundle periodic tick dup",
                ServiceLayerBundle::new("dup_cross_tick")
                    .with_rpc_descriptors(FRESH_RPC_DESC)
                    .with_gateway_startup_hooks(FRESH_GW_SEEDS)
                    .with_context_startup_hooks(FRESH_STARTUP)
                    .with_downtime_hooks(FRESH_DOWNTIME)
                    .with_periodic_tick_hooks(DUP_TICK),
                "duplicate periodic tick hook registration: bundle_test_tick_first",
            ),
            (
                "cross-bundle gameplay event dup",
                ServiceLayerBundle::new("dup_cross_gameplay")
                    .with_rpc_descriptors(FRESH_RPC_DESC)
                    .with_gateway_startup_hooks(FRESH_GW_SEEDS)
                    .with_context_startup_hooks(FRESH_STARTUP)
                    .with_downtime_hooks(FRESH_DOWNTIME)
                    .with_periodic_tick_hooks(FRESH_TICK)
                    .with_gameplay_event_hooks(DUP_GAMEPLAY),
                "duplicate gameplay event hook registration: bundle_test_gameplay_first",
            ),
            (
                "cross-bundle clock advance dup",
                ServiceLayerBundle::new("dup_cross_ca")
                    .with_rpc_descriptors(FRESH_RPC_DESC)
                    .with_gateway_startup_hooks(FRESH_GW_SEEDS)
                    .with_context_startup_hooks(FRESH_STARTUP)
                    .with_downtime_hooks(FRESH_DOWNTIME)
                    .with_periodic_tick_hooks(FRESH_TICK)
                    .with_gameplay_event_hooks(FRESH_GAMEPLAY)
                    .with_clock_advance_hooks(DUP_CLOCK_ADVANCE),
                "duplicate clock advance hook registration: bundle_test_clock_advance_first",
            ),
            (
                "cross-bundle session sync dup",
                ServiceLayerBundle::new("dup_cross_ss")
                    .with_rpc_descriptors(FRESH_RPC_DESC)
                    .with_gateway_startup_hooks(FRESH_GW_SEEDS)
                    .with_context_startup_hooks(FRESH_STARTUP)
                    .with_downtime_hooks(FRESH_DOWNTIME)
                    .with_periodic_tick_hooks(FRESH_TICK)
                    .with_gameplay_event_hooks(FRESH_GAMEPLAY)
                    .with_clock_advance_hooks(FRESH_CLOCK_ADVANCE)
                    .with_session_sync_hooks(DUP_SESSION_SYNC),
                "duplicate session sync hook registration: bundle_test_session_sync_first",
            ),
            (
                "cross-bundle ship gang burst dup",
                ServiceLayerBundle::new("dup_cross_gb")
                    .with_rpc_descriptors(FRESH_RPC_DESC)
                    .with_gateway_startup_hooks(FRESH_GW_SEEDS)
                    .with_context_startup_hooks(FRESH_STARTUP)
                    .with_downtime_hooks(FRESH_DOWNTIME)
                    .with_periodic_tick_hooks(FRESH_TICK)
                    .with_gameplay_event_hooks(FRESH_GAMEPLAY)
                    .with_clock_advance_hooks(FRESH_CLOCK_ADVANCE)
                    .with_session_sync_hooks(FRESH_SESSION_SYNC)
                    .with_ship_gang_burst_hooks(DUP_GANG_BURST),
                "duplicate ship gang burst hook registration: bundle_test_gang_burst_first",
            ),
        ] {
            let err = ctx
                .try_install_service_layer_bundle(bad_bundle)
                .expect_err(&format!("{label}: expected Err"));
            assert!(err.contains(expected_substr), "{label}: got '{err}'");
        }

        // Also test rollback when lifecycle hooks are valid, but Quasar reservation conflicts.
        static QUASAR_CONFLICT_EVENTS: &[QuasarEventHookRegistration] = &[
            QuasarEventHookRegistration {
                name: "conflict_lifecycle_quasar_event",
                handler: on_bundle_quasar_event,
            },
        ];
        ctx.quasar_gateway
            .try_install_event_hooks(QUASAR_CONFLICT_EVENTS)
            .expect("pre-install conflicting Quasar event hook");
        let quasar_conflict_bundle = ServiceLayerBundle::new("lifecycle_quasar_rollback")
            .with_rpc_descriptors(FRESH_RPC_DESC)
            .with_gateway_startup_hooks(FRESH_GW_SEEDS)
            .with_context_startup_hooks(FRESH_STARTUP)
            .with_downtime_hooks(FRESH_DOWNTIME)
            .with_periodic_tick_hooks(FRESH_TICK)
            .with_gameplay_event_hooks(FRESH_GAMEPLAY)
            .with_clock_advance_hooks(FRESH_CLOCK_ADVANCE)
            .with_session_sync_hooks(FRESH_SESSION_SYNC)
            .with_ship_gang_burst_hooks(FRESH_GANG_BURST)
            .with_quasar_event_hooks(QUASAR_CONFLICT_EVENTS);
        let q_err = ctx
            .try_install_service_layer_bundle(quasar_conflict_bundle)
            .expect_err("Quasar event conflict must roll back all lifecycle/tick slices");
        assert!(q_err.contains("duplicate Quasar event hook: conflict_lifecycle_quasar_event"));

        let mut expected = baseline_bundles;
        expected.extend(["lifecycle_primary", "lifecycle_secondary"]);
        assert_eq!(ctx.installed_service_layer_bundles(), expected);
        assert_eq!(ctx.rpc_registry.all_entries().len(), initial_rpc_count);
        assert_eq!(ctx.slash_registry().all_entries().len(), initial_slash_count);
        assert!(read_db_marker(&ctx.db, "bundle_gateway_seeded").is_none());
        // Fresh hooks from rolled-back bundles did NOT execute and can still be installed later.
        assert_eq!(
            read_ctx_log(&ctx, "bundle_context_startup_log"),
            vec!["startup_first", "startup_second", "startup_third"]
        );
        ctx.run_service_layer_downtime_hooks();
        assert_eq!(
            read_ctx_log(&ctx, "bundle_downtime_log"),
            vec![
                "downtime_first",
                "downtime_second",
                "downtime_third",
                "downtime_first",
                "downtime_second",
                "downtime_third",
            ]
        );
        ctx.run_service_layer_periodic_tick_hooks(99);
        assert_eq!(
            read_ctx_log(&ctx, "bundle_tick_log"),
            vec![
                "tick_first@42424",
                "tick_second@42424",
                "tick_third@42424",
                "tick_first@99",
                "tick_second@99",
                "tick_third@99",
            ]
        );

        ctx.emit_service_layer_gameplay_event(ServiceGameplayEvent::SignatureScanned {
            char_id: 7,
            solar_system_id: 30_000_142,
        });
        assert_eq!(
            read_ctx_log(&ctx, "bundle_gameplay_log"),
            vec![
                "gp_first:scan:7:30000142",
                "gp_second:scan:7:30000142",
                "gp_third:scan:7:30000142",
            ]
        );

        ctx.run_service_layer_clock_advance_hooks(ClockAdvanceContext {
            prev_unix: 10,
            now_unix: 20,
            elapsed_secs: 10,
            is_synthetic_jump: false,
        });
        assert_eq!(
            read_ctx_log(&ctx, "bundle_clock_advance_log"),
            vec![
                "ca_first:10:20:10:false",
                "ca_second:10:20:10:false",
                "ca_third:10:20:10:false",
            ]
        );

        let mut sess = SessionState::default();
        ctx.service_layers.invoke_session_sync_hooks(&ctx, &mut sess);
        assert_eq!(sess.station_id, Some(60_003_760));
        assert_eq!(
            read_ctx_log(&ctx, "bundle_session_sync_log"),
            vec!["ss_first", "ss_second", "ss_third"]
        );

        let all_bursts = ctx.service_layers.invoke_ship_gang_burst_hooks(&ctx, 1, 2, 587);
        assert_eq!(
            all_bursts.iter().map(|b| b.dbuff_id).collect::<Vec<_>>(),
            vec![Some(901), Some(902), Some(903)]
        );

        // Rolled-back fresh names were never leaked into the installed name sets.
        ctx.try_install_service_layer_bundle(
            ServiceLayerBundle::new("fresh_after_rollback")
                .with_context_startup_hooks(FRESH_STARTUP)
                .with_downtime_hooks(FRESH_DOWNTIME)
                .with_periodic_tick_hooks(FRESH_TICK)
                .with_gameplay_event_hooks(FRESH_GAMEPLAY)
                .with_clock_advance_hooks(FRESH_CLOCK_ADVANCE)
                .with_session_sync_hooks(FRESH_SESSION_SYNC)
                .with_ship_gang_burst_hooks(FRESH_GANG_BURST),
        )
        .expect("rolled-back hook names must remain available for clean installation");
    }
}
