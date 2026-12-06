//! Compiled RPC registry replacing legacy file-scan dispatch discovery incrementally.
//!
//! Each migrated service module exposes `pub const RPCS: &[RpcEntry]` alongside its
//! handlers. Each service family exports a [`RpcFamilyDescriptor`] listing its migrated
//! [`CompiledRpcModule`] slices (`#1681`), and [`RpcRegistry`] merges those descriptors
//! into an O(1) lookup table owned by [`ServerContext`], panicking loudly at startup if
//! two entries claim the same `(service, method)` pair.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::future::Future;
use std::pin::Pin;

use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};

use crate::router::context::{BoundObjectEntry, ServerContext};

/// Heap-allocated future returned by async RPC dispatch entries.
pub type RpcBoxFuture<'a> =
    Pin<Box<dyn Future<Output = Option<Result<PyRep, BridgeRpcError>>> + Send + 'a>>;

/// Function signature variants supported by compiled RPC handlers.
#[derive(Clone, Copy)]
pub enum RpcDispatchHandler {
    /// Synchronous handler taking `(ctx, session, service, method, args, kwargs)`.
    Sync(
        fn(
            &ServerContext,
            &mut SessionState,
            &str,
            &str,
            &[PyRep],
            &HashMap<String, PyRep>,
        ) -> Option<Result<PyRep, BridgeRpcError>>,
    ),
    /// Synchronous handler taking an immutable session borrow.
    SyncReadOnlySession(
        fn(
            &ServerContext,
            &SessionState,
            &str,
            &str,
            &[PyRep],
            &HashMap<String, PyRep>,
        ) -> Option<Result<PyRep, BridgeRpcError>>,
    ),
    /// Synchronous handler that does not accept keyword arguments.
    SyncNoKwargs(
        fn(
            &ServerContext,
            &mut SessionState,
            &str,
            &str,
            &[PyRep],
        ) -> Option<Result<PyRep, BridgeRpcError>>,
    ),
    /// Synchronous handler scoped to a single service name (`service` parameter omitted).
    SyncNoService(
        fn(
            &ServerContext,
            &SessionState,
            &str,
            &[PyRep],
            &HashMap<String, PyRep>,
        ) -> Option<Result<PyRep, BridgeRpcError>>,
    ),
    /// Synchronous handler receiving `caller_trace` metadata.
    SyncCallerTrace(
        fn(
            &ServerContext,
            &mut SessionState,
            &str,
            &str,
            &[PyRep],
            &HashMap<String, PyRep>,
            Option<&str>,
        ) -> Option<Result<PyRep, BridgeRpcError>>,
    ),
    /// Asynchronous handler returning a boxed future.
    Async(
        for<'a> fn(
            &'a ServerContext,
            &'a mut SessionState,
            &'a str,
            &'a str,
            &'a [PyRep],
            &'a HashMap<String, PyRep>,
        ) -> RpcBoxFuture<'a>,
    ),
    /// Asynchronous bound-object handler receiving `Option<&BoundObjectEntry>`.
    BoundAsync(
        for<'a> fn(
            &'a ServerContext,
            &'a mut SessionState,
            Option<&'a BoundObjectEntry>,
            &'a str,
            &'a str,
            &'a [PyRep],
            &'a HashMap<String, PyRep>,
        ) -> RpcBoxFuture<'a>,
    ),
    /// Synchronous bound-object handler reading `SessionState`.
    BoundSync(
        fn(
            &ServerContext,
            &SessionState,
            Option<&BoundObjectEntry>,
            &str,
            &str,
            &[PyRep],
        ) -> Option<Result<PyRep, BridgeRpcError>>,
    ),
}

impl fmt::Debug for RpcDispatchHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let label = match self {
            Self::Sync(_) => "Sync",
            Self::SyncReadOnlySession(_) => "SyncReadOnlySession",
            Self::SyncNoKwargs(_) => "SyncNoKwargs",
            Self::SyncNoService(_) => "SyncNoService",
            Self::SyncCallerTrace(_) => "SyncCallerTrace",
            Self::Async(_) => "Async",
            Self::BoundAsync(_) => "BoundAsync",
            Self::BoundSync(_) => "BoundSync",
        };
        f.write_str(label)
    }
}

/// Caller authorization and session-state tier required to invoke an RPC (`#1194`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RpcCallerClass {
    /// Callable before login (`session.user_id.is_none()`).
    PreAuth,
    /// Callable once logged in (`session.user_id.is_some()`), before character selection.
    Account,
    /// Callable by an authenticated player with a selected character (Step 1 default).
    Character,
    /// Callable by QA or GM/Admin roles (`has_gm_role() || (role & ROLE_QA) != 0`).
    Qa,
    /// Callable by GM/Admin roles (`has_gm_role()`, plus slash subrole / `slash.SlashCmd("/")` exceptions).
    Gm,
    /// Callable only by Senior GM / Admin (`ROLE_GMH | ROLE_GML | ROLE_GMS | ROLE_ADMIN`).
    SeniorGm,
}

/// Scene placement ("Where" column) required to invoke an RPC (`#1194`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RpcSceneClass {
    /// Callable regardless of whether the pilot is docked or in space.
    Any,
    /// Callable only while docked in a station or Upwell structure.
    Docked,
    /// Callable only while undocked in space.
    InSpace,
}

/// Database mutation mode declared for an RPC entry (`#1194`).
///
/// A [`RpcAccess::Read`] entry promises that a successful call commits nothing to the world
/// database; [`RpcAccess::Write`] is the default for both [`rpc_entry`] and
/// [`rpc_entry_with_caller`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RpcAccess {
    /// Successful calls must commit nothing to the world database.
    Read,
    /// Successful calls may commit state to the world database (default).
    Write,
}

/// Static declaration of a single compiled RPC endpoint.
#[derive(Debug, Clone, Copy)]
pub struct RpcEntry {
    pub service: &'static str,
    pub method: &'static str,
    pub caller: RpcCallerClass,
    pub scene: RpcSceneClass,
    pub access: RpcAccess,
    pub handler: RpcDispatchHandler,
}

impl RpcEntry {
    /// Overrides the default [`RpcSceneClass::Any`] placement gate on a const `RPCS` entry.
    pub const fn with_scene(mut self, scene: RpcSceneClass) -> Self {
        self.scene = scene;
        self
    }

    /// Overrides the default [`RpcAccess::Write`] mode on a const `RPCS` entry to [`RpcAccess::Read`].
    pub const fn read_only(mut self) -> Self {
        self.access = RpcAccess::Read;
        self
    }
}

/// Const constructor for concise service-module `RPCS` tables (defaults to [`RpcCallerClass::Character`], [`RpcSceneClass::Any`], and [`RpcAccess::Write`]).
pub const fn rpc_entry(
    service: &'static str,
    method: &'static str,
    handler: RpcDispatchHandler,
) -> RpcEntry {
    RpcEntry {
        service,
        method,
        caller: RpcCallerClass::Character,
        scene: RpcSceneClass::Any,
        access: RpcAccess::Write,
        handler,
    }
}

/// Const constructor for service-module `RPCS` entries with an explicit [`RpcCallerClass`] (defaults to [`RpcSceneClass::Any`] and [`RpcAccess::Write`]).
pub const fn rpc_entry_with_caller(
    service: &'static str,
    method: &'static str,
    caller: RpcCallerClass,
    handler: RpcDispatchHandler,
) -> RpcEntry {
    RpcEntry {
        service,
        method,
        caller,
        scene: RpcSceneClass::Any,
        access: RpcAccess::Write,
        handler,
    }
}

/// Pairing between a migrated service `.rs` file path (relative to `crates/eve-server/src/`)
/// and its compiled `RPCS` slice.
#[derive(Debug, Clone, Copy)]
pub struct CompiledRpcModule {
    pub file: &'static str,
    pub rpcs: &'static [RpcEntry],
}

/// Per-service-family descriptor exporting all compiled RPC modules owned by that family (`#1681`).
#[derive(Debug, Clone, Copy)]
pub struct RpcFamilyDescriptor {
    /// Canonical service-family name aligned with `#1679` layer / crate boundaries.
    pub family: &'static str,
    /// Compiled RPC module slices exported by this service family.
    pub modules: &'static [CompiledRpcModule],
}

impl RpcFamilyDescriptor {
    /// Returns the number of compiled RPC modules exported by this family.
    #[inline]
    pub const fn module_count(&self) -> usize {
        self.modules.len()
    }

    /// Returns the total number of [`RpcEntry`] rows exported by this family.
    pub const fn rpc_count(&self) -> usize {
        let mut i = 0;
        let mut total = 0;
        while i < self.modules.len() {
            total += self.modules[i].rpcs.len();
            i += 1;
        }
        total
    }
}

/// Flat slice of all compiled RPC modules concatenated from per-family descriptors (`#1194`, `#1681`).
///
/// Sourced from the crate composition root (`crate::DEFAULT_COMPILED_RPC_MODULES`) so
/// `router/rpc_registry.rs` names zero service modules directly.
pub const COMPILED_RPC_MODULES: &[CompiledRpcModule] = crate::DEFAULT_COMPILED_RPC_MODULES;

/// Returns the `.rs` paths (relative to `crates/eve-server/src/`) already migrated to `RPCS`.
pub fn compiled_rpc_module_files() -> Vec<&'static str> {
    crate::default_rpc_family_descriptors()
        .iter()
        .flat_map(|desc| desc.modules.iter().map(|m| m.file))
        .collect()
}

/// Returns all `(service, method)` pairs registered in the compiled RPC registry.
///
/// Validates uniqueness via [`RpcRegistry::default_compiled`].
pub fn compiled_rpc_pairs() -> Vec<(&'static str, &'static str)> {
    RpcRegistry::default_compiled()
        .all_entries()
        .iter()
        .map(|entry| (entry.service, entry.method))
        .collect()
}

/// Compiled O(1) lookup table of migrated RPC entries owned by [`ServerContext`].
#[derive(Debug, Clone)]
pub struct RpcRegistry {
    entries: Vec<RpcEntry>,
    by_service_method: HashMap<&'static str, HashMap<&'static str, usize>>,
    registered_module_files: HashSet<&'static str>,
}

impl Default for RpcRegistry {
    fn default() -> Self {
        Self::default_compiled()
    }
}

impl RpcRegistry {
    /// Builds the default production registry from per-family [`RpcFamilyDescriptor`]s, enforcing all
    /// uniqueness and naming invariants at startup.
    pub fn build() -> Self {
        Self::default_compiled()
    }

    /// Builds the default production registry from `crate::default_rpc_family_descriptors()` and
    /// marks every `(service, method)` pair in [`crate::router::rpc_read_set::READ_ONLY_RPCS`] as
    /// [`RpcAccess::Read`].
    pub fn default_compiled() -> Self {
        Self::from_descriptors_with_reads_and_fault_policy(
            crate::default_rpc_family_descriptors(),
            crate::router::rpc_read_set::READ_ONLY_RPCS,
            crate::router::rpc_fault_policy::RPC_FAULT_POLICY_TABLE,
        )
    }

    /// Builds a registry by concatenating per-family [`RpcFamilyDescriptor`]s, panicking loudly
    /// on duplicate `(service, method)` entries, duplicate module paths, empty family/file names,
    /// or caller/scene invariant violations (`#1681`).
    pub fn from_descriptors(descriptors: &[RpcFamilyDescriptor]) -> Self {
        Self::try_from_descriptors(descriptors)
            .unwrap_or_else(|err| panic!("compiled RPC registry validation failed: {err}"))
    }

    /// Builds a production registry from per-family [`RpcFamilyDescriptor`]s, applies `read_only`,
    /// validates `fault_rules`, and shrinks internal storage, panicking on any invariant violation.
    pub fn from_descriptors_with_reads_and_fault_policy(
        descriptors: &[RpcFamilyDescriptor],
        read_only: &[(&'static str, &'static str)],
        fault_rules: &[crate::router::rpc_fault_policy::RpcFaultPolicyRule],
    ) -> Self {
        let mut reg = Self::try_from_descriptors_with_reads(descriptors, read_only)
            .unwrap_or_else(|err| panic!("compiled RPC registry validation failed: {err}"));
        reg.validate_fault_policy_table(fault_rules)
            .unwrap_or_else(|err| panic!("compiled RPC fault policy validation failed: {err}"));
        reg.entries.shrink_to_fit();
        reg
    }

    /// Returns an empty [`RpcRegistry`] suitable for programmatic composition via
    /// [`Self::try_extend_from_descriptors`] or [`Self::with_extra_descriptors`].
    pub fn empty() -> Self {
        Self {
            entries: Vec::new(),
            by_service_method: HashMap::new(),
            registered_module_files: HashSet::new(),
        }
    }

    /// Returns the set of compiled module file paths registered via descriptor APIs.
    #[inline]
    pub fn registered_module_files(&self) -> &HashSet<&'static str> {
        &self.registered_module_files
    }

    /// Extends this registry atomically with additional per-family [`RpcFamilyDescriptor`]s,
    /// returning `Err` without mutating `self` on duplicate `(service, method)` entries,
    /// duplicate module paths, empty family/file names, or caller/scene invariant violations.
    pub fn try_extend_from_descriptors(
        &mut self,
        descriptors: &[RpcFamilyDescriptor],
    ) -> Result<(), String> {
        let mut slices = Vec::new();
        for descriptor in descriptors {
            if descriptor.family.trim().is_empty() {
                return Err("RPC family descriptor has empty family name".to_string());
            }
            for module in descriptor.modules {
                if module.file.trim().is_empty() {
                    return Err(format!(
                        "RPC module in family '{}' has empty file path",
                        descriptor.family
                    ));
                }
                slices.push(module.rpcs);
            }
        }
        let (new_entries, staged) =
            Self::stage_slices_against(&self.by_service_method, self.entries.len(), &slices)?;
        let mut seen_new_files = HashSet::with_capacity(slices.len());
        for descriptor in descriptors {
            for module in descriptor.modules {
                if self.registered_module_files.contains(module.file)
                    || !seen_new_files.insert(module.file)
                {
                    return Err(format!(
                        "duplicate compiled RPC module path across descriptors: {}",
                        module.file
                    ));
                }
            }
        }
        self.commit_staged(new_entries, staged);
        self.registered_module_files.extend(seen_new_files);
        Ok(())
    }

    /// Extends this registry with additional per-family [`RpcFamilyDescriptor`]s, panicking loudly
    /// on duplicate `(service, method)` entries, duplicate module paths, empty family/file names,
    /// or caller/scene invariant violations.
    pub fn extend_from_descriptors(&mut self, descriptors: &[RpcFamilyDescriptor]) {
        self.try_extend_from_descriptors(descriptors)
            .unwrap_or_else(|err| panic!("compiled RPC registry validation failed: {err}"));
    }

    /// Consumes `self` and returns a registry extended with additional [`RpcFamilyDescriptor`]s.
    pub fn try_with_extra_descriptors(
        mut self,
        descriptors: &[RpcFamilyDescriptor],
    ) -> Result<Self, String> {
        self.try_extend_from_descriptors(descriptors)?;
        Ok(self)
    }

    /// Consumes `self` and returns a registry extended with additional [`RpcFamilyDescriptor`]s,
    /// panicking loudly on any invariant violation.
    pub fn with_extra_descriptors(mut self, descriptors: &[RpcFamilyDescriptor]) -> Self {
        self.extend_from_descriptors(descriptors);
        self
    }

    /// Builds a registry by concatenating per-family [`RpcFamilyDescriptor`]s, returning `Err` on
    /// duplicate `(service, method)` entries (within a single family or across families), empty
    /// family/module paths, duplicate module paths, or caller/scene invariant violations (`#1681`).
    pub fn try_from_descriptors(descriptors: &[RpcFamilyDescriptor]) -> Result<Self, String> {
        let mut reg = Self::empty();
        reg.try_extend_from_descriptors(descriptors)?;
        Ok(reg)
    }

    /// Builds a registry from per-family [`RpcFamilyDescriptor`]s and marks every `(service, method)`
    /// pair in `read_only` as [`RpcAccess::Read`], rejecting duplicates, missing entries, and
    /// doubly-declared read-only entries (`#1681`).
    pub fn try_from_descriptors_with_reads(
        descriptors: &[RpcFamilyDescriptor],
        read_only: &[(&'static str, &'static str)],
    ) -> Result<Self, String> {
        let mut reg = Self::try_from_descriptors(descriptors)?;
        Self::apply_read_only_set(&mut reg, read_only)?;
        Ok(reg)
    }

    /// Builds a registry from arbitrary `&'static [RpcEntry]` slices, panicking on duplicates
    /// or naming-invariant violations.
    pub fn from_slices(slices: &[&'static [RpcEntry]]) -> Self {
        Self::try_from_slices(slices)
            .unwrap_or_else(|err| panic!("compiled RPC registry validation failed: {err}"))
    }

    /// Builds a registry from [`CompiledRpcModule`] descriptors, rejecting duplicate `(service, method)`
    /// or caller naming-invariant violations.
    pub fn try_from_modules(modules: &[CompiledRpcModule]) -> Result<Self, String> {
        let slices: Vec<&'static [RpcEntry]> = modules.iter().map(|m| m.rpcs).collect();
        Self::try_from_slices(&slices)
    }

    /// Builds a registry from [`CompiledRpcModule`] descriptors and applies `read_only` pairs as
    /// [`RpcAccess::Read`], rejecting duplicate, missing, or doubly-declared read-only entries.
    pub fn try_from_modules_with_reads(
        modules: &[CompiledRpcModule],
        read_only: &[(&'static str, &'static str)],
    ) -> Result<Self, String> {
        let slices: Vec<&'static [RpcEntry]> = modules.iter().map(|m| m.rpcs).collect();
        Self::try_from_slices_with_reads(&slices, read_only)
    }

    fn validate_entry_caller(entry: &RpcEntry) -> Result<(), String> {
        if entry.service.is_empty() || entry.method.is_empty() {
            return Err(format!(
                "RPC entry has empty service/method: ({:?}, {:?})",
                entry.service, entry.method
            ));
        }
        if entry.method.starts_with("GM_")
            && !matches!(entry.caller, RpcCallerClass::Gm | RpcCallerClass::SeniorGm)
        {
            return Err(format!(
                "RPC {}.{} starts with GM_ so caller must be Gm or SeniorGm (got {:?})",
                entry.service, entry.method, entry.caller
            ));
        }
        let is_qa_named = entry.method.starts_with("QA_")
            || entry.method.starts_with("qa_")
            || entry.method.ends_with("QA")
            || (entry.service == "publicQaToolsServer"
                && entry.method != "CanGiveItemForMultifit");
        if is_qa_named
            && !matches!(
                entry.caller,
                RpcCallerClass::Qa | RpcCallerClass::Gm | RpcCallerClass::SeniorGm
            )
        {
            return Err(format!(
                "RPC {}.{} is QA-named so caller must be Qa, Gm, or SeniorGm (got {:?})",
                entry.service, entry.method, entry.caller
            ));
        }
        if matches!(
            entry.service,
            // rpc-lint: allow startup naming invariant checks legacy GM service names
            "slash" | "devToolsProvider" | "sessionMgr"
        ) && !matches!(entry.caller, RpcCallerClass::Gm | RpcCallerClass::SeniorGm)
        {
            return Err(format!(
                "RPC {}.{} is on GM-only service {} so caller must be Gm or SeniorGm (got {:?})",
                entry.service, entry.method, entry.service, entry.caller
            ));
        }
        if entry.scene != RpcSceneClass::Any
            && matches!(entry.caller, RpcCallerClass::PreAuth | RpcCallerClass::Account)
        {
            return Err(format!(
                "RPC {}.{} has {:?} scene so caller cannot be {:?} (requires selected character)",
                entry.service, entry.method, entry.scene, entry.caller
            ));
        }
        Ok(())
    }

    #[allow(clippy::type_complexity)]
    fn stage_slices_against(
        existing: &HashMap<&'static str, HashMap<&'static str, usize>>,
        base_idx: usize,
        slices: &[&'static [RpcEntry]],
    ) -> Result<(Vec<RpcEntry>, HashMap<&'static str, HashMap<&'static str, usize>>), String> {
        let total_len: usize = slices.iter().map(|s| s.len()).sum();
        let mut new_entries = Vec::with_capacity(total_len);
        let mut staged_by_service_method: HashMap<&'static str, HashMap<&'static str, usize>> =
            HashMap::new();

        for slice in slices {
            for &entry in *slice {
                Self::validate_entry_caller(&entry)?;
                let already_registered = existing
                    .get(entry.service)
                    .is_some_and(|methods| methods.contains_key(entry.method));
                let staged_methods = staged_by_service_method.entry(entry.service).or_default();
                if already_registered || staged_methods.contains_key(entry.method) {
                    return Err(format!(
                        "duplicate compiled RPC registration: {}.{}",
                        entry.service, entry.method
                    ));
                }
                let idx = base_idx + new_entries.len();
                new_entries.push(entry);
                staged_methods.insert(entry.method, idx);
            }
        }

        Ok((new_entries, staged_by_service_method))
    }

    fn commit_staged(
        &mut self,
        new_entries: Vec<RpcEntry>,
        staged_by_service_method: HashMap<&'static str, HashMap<&'static str, usize>>,
    ) {
        self.entries.extend(new_entries);
        for (service, methods) in staged_by_service_method {
            self.by_service_method
                .entry(service)
                .or_default()
                .extend(methods);
        }
    }

    /// Builds a registry from `&'static [RpcEntry]` slices, returning `Err` on duplicate `(service, method)`
    /// or caller naming-invariant violations.
    pub fn try_from_slices(slices: &[&'static [RpcEntry]]) -> Result<Self, String> {
        let mut reg = Self::empty();
        let (new_entries, staged) = Self::stage_slices_against(&reg.by_service_method, 0, slices)?;
        reg.commit_staged(new_entries, staged);
        Ok(reg)
    }

    /// Builds a registry from `&'static [RpcEntry]` slices and marks every `(service, method)` pair
    /// in `read_only` as [`RpcAccess::Read`].
    ///
    /// Rejects duplicate entries inside `read_only`, pairs without a compiled table entry, and
    /// entries declared both via [`RpcEntry::read_only`] in place and in `read_only`.
    pub fn try_from_slices_with_reads(
        slices: &[&'static [RpcEntry]],
        read_only: &[(&'static str, &'static str)],
    ) -> Result<Self, String> {
        let mut reg = Self::try_from_slices(slices)?;
        Self::apply_read_only_set(&mut reg, read_only)?;
        Ok(reg)
    }

    /// Marks every `(service, method)` pair in `read_only` as [`RpcAccess::Read`], rejecting
    /// missing entries, duplicates, and pairs already declared `.read_only()` in place.
    pub fn try_apply_read_only_set(
        &mut self,
        read_only: &[(&'static str, &'static str)],
    ) -> Result<(), String> {
        Self::apply_read_only_set(self, read_only)
    }

    fn apply_read_only_set(
        reg: &mut Self,
        read_only: &[(&'static str, &'static str)],
    ) -> Result<(), String> {
        let mut seen_reads = std::collections::HashSet::with_capacity(read_only.len());
        for &(service, method) in read_only {
            if !seen_reads.insert((service, method)) {
                return Err(format!(
                    "duplicate read-only RPC registration: {service}.{method}"
                ));
            }
            let Some(idx) = reg
                .by_service_method
                .get(service)
                .and_then(|methods| methods.get(method))
                .copied()
            else {
                return Err(format!(
                    "read-only RPC registration has no compiled table entry: {service}.{method}"
                ));
            };
            if reg.entries[idx].access == RpcAccess::Read {
                return Err(format!(
                    "read-only RPC declared both in place (.read_only()) and in read set: {service}.{method}"
                ));
            }
            reg.entries[idx].access = RpcAccess::Read;
        }
        Ok(())
    }

    /// Validates declarative [`crate::router::rpc_fault_policy::RPC_FAULT_POLICY_TABLE`] entries
    /// against this compiled registry (`#1195`).
    pub fn validate_fault_policy_table(
        &self,
        rules: &[crate::router::rpc_fault_policy::RpcFaultPolicyRule],
    ) -> Result<(), String> {
        let mut seen = std::collections::HashSet::new();
        for rule in rules {
            if rule.service.is_empty() || rule.method.is_empty() {
                return Err(format!(
                    "fault policy rule has empty service/method: ({:?}, {:?})",
                    rule.service, rule.method
                ));
            }
            let Some(entry) = self.lookup(rule.service, rule.method) else {
                return Err(format!(
                    "fault policy rule references unregistered RPC: {}.{}",
                    rule.service, rule.method
                ));
            };
            if matches!(
                rule.action,
                crate::router::rpc_fault_policy::RpcFaultAction::SoftEmpty(_)
            ) && entry.access == RpcAccess::Write
            {
                return Err(format!(
                    "fault policy rule cannot apply SoftEmpty to Write RPC: {}.{}",
                    rule.service, rule.method
                ));
            }
            if rule.error_codes.is_empty() {
                return Err(format!(
                    "fault policy rule for {}.{} must declare at least one error code",
                    rule.service, rule.method
                ));
            }
            for &code in rule.error_codes {
                if code.is_empty() {
                    return Err(format!(
                        "fault policy rule for {}.{} contains an empty error code",
                        rule.service, rule.method
                    ));
                }
                if !seen.insert((rule.service, rule.method, code)) {
                    return Err(format!(
                        "duplicate fault policy rule for {}.{}:{code}",
                        rule.service, rule.method
                    ));
                }
            }
        }
        Ok(())
    }

    /// Performs an O(1) lookup for `(service, method)`.
    #[inline]
    pub fn lookup(&self, service: &str, method: &str) -> Option<&RpcEntry> {
        let idx = self.by_service_method.get(service)?.get(method)?;
        self.entries.get(*idx)
    }

    /// Returns all registered entries in deterministic registration order.
    #[inline]
    pub fn all_entries(&self) -> &[RpcEntry] {
        &self.entries
    }
}

#[cfg(test)]
#[path = "rpc_registry_tests.rs"]
mod rpc_registry_tests;

#[cfg(test)]
#[path = "rpc_registry_track2e_tests.rs"]
mod rpc_registry_track2e_tests;

#[cfg(test)]
#[path = "rpc_registry_track2f_tests.rs"]
mod rpc_registry_track2f_tests;

#[cfg(test)]
#[path = "rpc_registry_track2g_tests.rs"]
mod rpc_registry_track2g_tests;

#[cfg(test)]
mod extra_extension_tests {
    use super::*;

    fn test_sync_handler(
        _ctx: &ServerContext,
        _session: &mut SessionState,
        _service: &str,
        _method: &str,
        _args: &[PyRep],
        _kwargs: &HashMap<String, PyRep>,
    ) -> Option<Result<PyRep, BridgeRpcError>> {
        Some(Ok(PyRep::None))
    }

    static BASE_RPCS: &[RpcEntry] = &[rpc_entry(
        "lookupSvc",
        "LookupCharacters",
        RpcDispatchHandler::Sync(test_sync_handler),
    )];

    static EXTRA_RPCS: &[RpcEntry] = &[rpc_entry(
        "beyonce",
        "CmdStop",
        RpcDispatchHandler::Sync(test_sync_handler),
    )
    .read_only()];

    static EXTRA_QA_RPCS: &[RpcEntry] = &[rpc_entry_with_caller(
        "publicQaToolsServer",
        "CanGiveItemForMultifit",
        RpcCallerClass::Character,
        RpcDispatchHandler::Sync(test_sync_handler),
    )];

    static BAD_GM_RPCS: &[RpcEntry] = &[rpc_entry_with_caller(
        // rpc-lint: allow test-only naming invariant violation fixture verifying GM_ prefix rejection
        "beyonce",
        "GM_CmdStop",
        RpcCallerClass::Character,
        RpcDispatchHandler::Sync(test_sync_handler),
    )];

    static BASE_MODULES: &[CompiledRpcModule] = &[CompiledRpcModule {
        file: "services/base_ext_test.rs",
        rpcs: BASE_RPCS,
    }];

    static EXTRA_MODULES: &[CompiledRpcModule] = &[
        CompiledRpcModule {
            file: "services/extra_ext_test.rs",
            rpcs: EXTRA_RPCS,
        },
        CompiledRpcModule {
            file: "services/extra_qa_ext_test.rs",
            rpcs: EXTRA_QA_RPCS,
        },
    ];

    static BASE_DESCRIPTORS: &[RpcFamilyDescriptor] = &[RpcFamilyDescriptor {
        family: "base_family",
        modules: BASE_MODULES,
    }];

    static EXTRA_DESCRIPTORS: &[RpcFamilyDescriptor] = &[RpcFamilyDescriptor {
        family: "extra_family",
        modules: EXTRA_MODULES,
    }];

    #[test]
    fn extend_and_with_extra_descriptors_preserve_order_and_lookup() {
        let mut reg = RpcRegistry::from_descriptors(BASE_DESCRIPTORS);
        assert_eq!(reg.all_entries().len(), 1);
        assert!(reg.lookup("lookupSvc", "LookupCharacters").is_some());
        assert!(reg.lookup("beyonce", "CmdStop").is_none());

        reg.extend_from_descriptors(EXTRA_DESCRIPTORS);
        assert_eq!(reg.all_entries().len(), 3);
        assert_eq!(reg.all_entries()[0].service, "lookupSvc");
        assert_eq!(reg.all_entries()[1].service, "beyonce");
        assert_eq!(reg.all_entries()[1].access, RpcAccess::Read);
        assert_eq!(reg.all_entries()[2].service, "publicQaToolsServer");
        assert!(reg.lookup("lookupSvc", "LookupCharacters").is_some());
        assert!(reg.lookup("beyonce", "CmdStop").is_some());
        assert!(reg.lookup("publicQaToolsServer", "CanGiveItemForMultifit").is_some());
        assert!(reg.registered_module_files().contains("services/base_ext_test.rs"));
        assert!(reg.registered_module_files().contains("services/extra_ext_test.rs"));

        let chained = RpcRegistry::from_descriptors(BASE_DESCRIPTORS)
            .with_extra_descriptors(EXTRA_DESCRIPTORS);
        assert_eq!(chained.all_entries().len(), reg.all_entries().len());
        assert_eq!(chained.all_entries()[1].method, "CmdStop");
    }

    #[test]
    fn try_extend_from_descriptors_is_atomic_on_error() {
        let mut reg = RpcRegistry::from_descriptors(BASE_DESCRIPTORS);

        static DUP_AGAINST_BASE_MODULES: &[CompiledRpcModule] = &[
            CompiledRpcModule {
                file: "services/new_before_dup.rs",
                rpcs: EXTRA_RPCS,
            },
            CompiledRpcModule {
                file: "services/dup_rpc_against_base.rs",
                rpcs: BASE_RPCS,
            },
        ];
        static DUP_RPC_DESC: &[RpcFamilyDescriptor] = &[RpcFamilyDescriptor {
            family: "dup_family",
            modules: DUP_AGAINST_BASE_MODULES,
        }];
        let err = reg
            .try_extend_from_descriptors(DUP_RPC_DESC)
            .expect_err("duplicate (service, method) must fail");
        assert!(err.contains("duplicate compiled RPC registration: lookupSvc.LookupCharacters"));
        assert_eq!(reg.all_entries().len(), 1);
        assert!(reg.lookup("beyonce", "CmdStop").is_none());
        assert!(!reg.registered_module_files().contains("services/new_before_dup.rs"));

        static DUP_FILE_MODULES: &[CompiledRpcModule] = &[CompiledRpcModule {
            file: "services/base_ext_test.rs",
            rpcs: EXTRA_RPCS,
        }];
        static DUP_FILE_DESC: &[RpcFamilyDescriptor] = &[RpcFamilyDescriptor {
            family: "dup_file_family",
            modules: DUP_FILE_MODULES,
        }];
        let file_err = reg
            .try_extend_from_descriptors(DUP_FILE_DESC)
            .expect_err("duplicate module file path must fail");
        assert!(file_err.contains("duplicate compiled RPC module path across descriptors"));
        assert_eq!(reg.all_entries().len(), 1);
        assert!(reg.lookup("beyonce", "CmdStop").is_none());

        static BAD_CALLER_MODULES: &[CompiledRpcModule] = &[CompiledRpcModule {
            file: "services/bad_caller_ext.rs",
            rpcs: BAD_GM_RPCS,
        }];
        static BAD_CALLER_DESC: &[RpcFamilyDescriptor] = &[RpcFamilyDescriptor {
            family: "bad_caller_family",
            modules: BAD_CALLER_MODULES,
        }];
        let caller_err = reg
            .try_extend_from_descriptors(BAD_CALLER_DESC)
            .expect_err("GM_ prefix without GM caller must fail");
        assert!(caller_err.contains("must be Gm or SeniorGm"));
        assert_eq!(reg.all_entries().len(), 1);

        static EMPTY_FAMILY_DESC: &[RpcFamilyDescriptor] = &[RpcFamilyDescriptor {
            family: "   ",
            modules: EXTRA_MODULES,
        }];
        assert!(reg.try_extend_from_descriptors(EMPTY_FAMILY_DESC).is_err());
        assert_eq!(reg.all_entries().len(), 1);
    }

    #[test]
    #[should_panic(expected = "duplicate compiled RPC registration: lookupSvc.LookupCharacters")]
    fn extend_from_descriptors_panics_on_duplicate_rpc() {
        let mut reg = RpcRegistry::from_descriptors(BASE_DESCRIPTORS);
        static DUP_MODS: &[CompiledRpcModule] = &[CompiledRpcModule {
            file: "services/another_file_same_rpc.rs",
            rpcs: BASE_RPCS,
        }];
        static DUP_DESC: &[RpcFamilyDescriptor] = &[RpcFamilyDescriptor {
            family: "dup_panic_family",
            modules: DUP_MODS,
        }];
        reg.extend_from_descriptors(DUP_DESC);
    }
}
