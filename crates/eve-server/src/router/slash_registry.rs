//! Declarative GM / QA slash-command registry, role policy, single-pass
//! parser, and central command dispatcher (`#1193`, `#1681`).
//!
//! Each service family exports a [`SlashFamilyDescriptor`] listing its slash
//! commands (`services/descriptors/`). `SlashRegistry` merges descriptors at
//! startup (rejecting duplicate command names or aliases), while
//! `all_remote_slash_commands()`, `remote_slash_commands_for_role()`,
//! `required_slash_role()`, `slash_command_usage()`,
//! `format_remote_command_list_reason()`, and `format_slash_help()` stay
//! 1-to-1 in lockstep with [`SLASH_COMMAND_REGISTRY`].
//!
//! Track 1 cutover is complete: every row in [`SLASH_COMMAND_REGISTRY`] binds a
//! mandatory [`SlashHandler`] (`PENDING_SLASH_HANDLER_COUNT == 0`), and all
//! `slash.SlashCmd` / `publicQaToolsServer.SlashCmd` calls route centrally
//! through [`dispatch_slash_command_async`] without legacy fallback chains.

#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::fmt;

use eve_machonet::service_roles;
use eve_proto::{BridgeRpcError, ClientError, PyRep, UserErrorArg, UserErrorKey};

pub const ROLE_QA_GM: u64 = service_roles::ROLE_QA | service_roles::ROLE_GM_MASK;
pub const ROLE_SPAWN_GM: u64 = service_roles::ROLE_SPAWN | service_roles::ROLE_GM_MASK;
pub const ROLE_HIGH_GM: u64 = service_roles::ROLE_GMH
    | service_roles::ROLE_GMS
    | service_roles::ROLE_ADMIN
    | service_roles::ROLE_ROLEADMIN;
pub const ROLE_STRUCTURE_GM: u64 =
    service_roles::ROLE_ADMIN | service_roles::ROLE_GMH | service_roles::ROLE_GML;
pub const ROLE_ANY_REMOTE: u64 = service_roles::ROLE_QA
    | service_roles::ROLE_SPAWN
    | service_roles::ROLE_ROLEADMIN
    | service_roles::ROLE_GM_MASK;
pub const ROLE_GM: u64 = service_roles::ROLE_GM_MASK;

/// Shrink-only count of [`SLASH_COMMAND_REGISTRY`] entries still pending migration (`0` after Track 1 Batch 4).
pub const PENDING_SLASH_HANDLER_COUNT: usize = 0;

/// Heap-allocated `Send` future returned by async slash-command handlers (`#1193`).
pub type SlashBoxFuture<'a> =
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<PyRep, BridgeRpcError>> + Send + 'a>>;

/// Synchronous slash-command handler function signature (`#1193`).
pub type SyncSlashHandler = fn(
    &crate::router::ServerContext,
    &eve_machonet::SessionState,
    &SlashInvocation<'_>,
) -> Result<PyRep, BridgeRpcError>;

/// Synchronous slash-command handler signature requiring mutable session state (`#1193`).
pub type SyncMutSlashHandler = fn(
    &crate::router::ServerContext,
    &mut eve_machonet::SessionState,
    &SlashInvocation<'_>,
) -> Result<PyRep, BridgeRpcError>;

/// Asynchronous slash-command handler function signature (`#1193`).
pub type AsyncSlashHandler = for<'a> fn(
    &'a crate::router::ServerContext,
    &'a mut eve_machonet::SessionState,
    &'a SlashInvocation<'a>,
) -> SlashBoxFuture<'a>;

/// Bound slash-command handler dispatch target (`#1193`).
#[derive(Clone, Copy)]
pub enum SlashHandler {
    /// Synchronous handler borrowing `&SessionState`.
    Sync(SyncSlashHandler),
    /// Synchronous handler mutably borrowing `&mut SessionState`.
    SyncMut(SyncMutSlashHandler),
    /// Asynchronous handler returning a `Send` boxed future.
    Async(AsyncSlashHandler),
}

impl fmt::Debug for SlashHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let label = match self {
            Self::Sync(_) => "Sync",
            Self::SyncMut(_) => "SyncMut",
            Self::Async(_) => "Async",
        };
        f.write_str(label)
    }
}

/// Result returned by synchronous [`dispatch_slash_command`].
#[derive(Debug)]
pub enum SlashDispatchOutcome {
    /// Command was resolved and executed, or rejected (role gate, list query, or unknown command).
    Handled(Result<PyRep, BridgeRpcError>),
    /// Command binds an `Async` or `SyncMut` handler requiring [`dispatch_slash_command_async`].
    RequiresAsync,
}

/// Declarative entry in [`SLASH_COMMAND_REGISTRY`].
#[derive(Debug, Clone, Copy)]
pub struct SlashCommandEntry {
    /// Canonical lowercase name WITHOUT leading `'/'`.
    pub name: &'static str,
    /// Additional aliases WITHOUT leading `'/'` recognized on lookup/dispatch.
    pub aliases: &'static [&'static str],
    /// Whether `name` appears in advertised remote slash command lists (`ALL_REMOTE_SLASH_COMMANDS`).
    pub advertised: bool,
    /// Role bitmask checked via `ServerContext::has_gm_role_mask(session.role, min_role)`.
    pub min_role: u64,
    /// Summary usage line (always non-empty).
    pub usage: &'static str,
    /// Legacy `/help <cmd>` detailed usage line when present (`None` matches legacy "(no detailed usage entry)").
    pub detailed_usage: Option<&'static str>,
    /// Short summary description.
    pub description: &'static str,
    /// Whether command head lookup ignores ASCII case (`notify_emitters_character_services` parity).
    pub case_insensitive: bool,
    /// Bound command handler.
    pub handler: SlashHandler,
}

impl SlashCommandEntry {
    /// Const constructor for an exact-case slash command entry (`#1193`, `#1681`).
    #[allow(clippy::too_many_arguments)]
    pub const fn exact(
        name: &'static str,
        aliases: &'static [&'static str],
        advertised: bool,
        min_role: u64,
        usage: &'static str,
        detailed_usage: Option<&'static str>,
        description: &'static str,
        handler: SlashHandler,
    ) -> Self {
        Self {
            name,
            aliases,
            advertised,
            min_role,
            usage,
            detailed_usage,
            description,
            case_insensitive: false,
            handler,
        }
    }

    /// Const constructor for a case-insensitive slash command entry (`#1193`, `#1681`).
    #[allow(clippy::too_many_arguments)]
    pub const fn icase(
        name: &'static str,
        aliases: &'static [&'static str],
        advertised: bool,
        min_role: u64,
        usage: &'static str,
        detailed_usage: Option<&'static str>,
        description: &'static str,
        handler: SlashHandler,
    ) -> Self {
        Self {
            name,
            aliases,
            advertised,
            min_role,
            usage,
            detailed_usage,
            description,
            case_insensitive: true,
            handler,
        }
    }
}

/// Per-service-family descriptor exporting all GM/QA slash commands owned by that family (`#1681`).
#[derive(Debug, Clone, Copy)]
pub struct SlashFamilyDescriptor {
    /// Canonical service-family name aligned with `#1679` layer / crate boundaries.
    pub family: &'static str,
    /// Slash command entries exported by this service family.
    pub commands: &'static [SlashCommandEntry],
}

/// Parsed slash command invocation (`cmd.trim()` starting with `'/'`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlashInvocation<'a> {
    /// Trimmed original input string.
    pub raw: &'a str,
    /// Exact-case command head without leading `'/'` (e.g. `"WHOAMI"` or `"giveisk"`).
    pub head_raw: &'a str,
    /// Lowercased command head without leading `'/'` (e.g. `"whoami"` or `"giveisk"`).
    pub head_lower: String,
    /// Trimmed arguments following the command head.
    pub rest: &'a str,
    /// Whether non-empty whitespace separated command head from following characters in raw input.
    pub had_whitespace_after_head: bool,
}

/// Master declarative slash-command registry assembled from per-family descriptors (`#1193`, `#1681`).
///
/// Sourced from the crate composition root (`crate::DEFAULT_SLASH_COMMAND_ENTRIES`) so
/// `router/slash_registry.rs` names zero service modules directly. Advertised entries are
/// ordered alphabetically to match `ALL_REMOTE_SLASH_COMMANDS`.
pub const SLASH_COMMAND_REGISTRY: &[SlashCommandEntry] = crate::DEFAULT_SLASH_COMMAND_ENTRIES;

const fn count_advertised(entries: &[SlashCommandEntry]) -> usize {
    let mut i = 0;
    let mut count = 0;
    while i < entries.len() {
        if entries[i].advertised {
            count += 1;
        }
        i += 1;
    }
    count
}

const ADVERTISED_COMMAND_COUNT: usize = count_advertised(SLASH_COMMAND_REGISTRY);

const fn build_remote_slash_commands() -> [&'static str; ADVERTISED_COMMAND_COUNT] {
    let mut out = [""; ADVERTISED_COMMAND_COUNT];
    let mut i = 0;
    let mut k = 0;
    while i < SLASH_COMMAND_REGISTRY.len() {
        if SLASH_COMMAND_REGISTRY[i].advertised {
            out[k] = SLASH_COMMAND_REGISTRY[i].name;
            k += 1;
        }
        i += 1;
    }
    out
}

const DERIVED_REMOTE_SLASH_COMMANDS: [&'static str; ADVERTISED_COMMAND_COUNT] =
    build_remote_slash_commands();

/// All advertised slash command names derived directly from [`SLASH_COMMAND_REGISTRY`].
pub const fn all_remote_slash_commands() -> &'static [&'static str] {
    &DERIVED_REMOTE_SLASH_COMMANDS
}

/// Parses `cmd` into a [`SlashInvocation`] when `cmd.trim()` begins with `'/'`.
///
/// This is the canonical leading-slash parser for the server.
pub fn parse_slash_invocation(cmd: &str) -> Option<SlashInvocation<'_>> {
    let trimmed = cmd.trim();
    let without_slash = trimmed.strip_prefix('/')?;
    let split_idx = without_slash
        .find(char::is_whitespace)
        .unwrap_or(without_slash.len());
    let (head_raw, after_head) = without_slash.split_at(split_idx);
    let had_whitespace_after_head = after_head.starts_with(char::is_whitespace);
    Some(SlashInvocation {
        raw: trimmed,
        head_raw,
        head_lower: head_raw.to_ascii_lowercase(),
        rest: after_head.trim(),
        had_whitespace_after_head,
    })
}

/// Returns `true` when `cmd.trim_start()` begins with `'/'`.
#[inline]
pub fn is_slash_command(cmd: &str) -> bool {
    cmd.trim_start().starts_with('/')
}

/// Returns `true` when `cmd.trim()` is bare `"/"` (remote command list query).
#[inline]
pub fn is_slash_list_query(cmd: &str) -> bool {
    cmd.trim() == "/"
}

/// Compiled O(1) slash-command registry assembled from per-family [`SlashFamilyDescriptor`]s (`#1681`).
///
/// Validates uniqueness of canonical command names and aliases (case-insensitively) across
/// every descriptor, maintains alphabetically sorted advertised command names, and dispatches
/// directly through [`SlashHandler`] function pointers with zero `dyn` overhead.
#[derive(Debug, Clone)]
pub struct SlashRegistry {
    entries: Vec<SlashCommandEntry>,
    advertised_names: Vec<&'static str>,
    by_exact_head: HashMap<&'static str, usize>,
    by_lower_head: HashMap<String, usize>,
}

impl Default for SlashRegistry {
    fn default() -> Self {
        Self::default_compiled()
    }
}

struct StagedSlashAdditions {
    entries: Vec<SlashCommandEntry>,
    advertised_names: Vec<&'static str>,
    exact_heads: Vec<(&'static str, usize)>,
    lower_heads: HashMap<String, usize>,
}

impl SlashRegistry {
    /// Returns an empty [`SlashRegistry`] suitable for programmatic composition via
    /// [`Self::try_extend_from_descriptors`] or [`Self::with_extra_descriptors`].
    pub fn empty() -> Self {
        Self {
            entries: Vec::new(),
            advertised_names: Vec::new(),
            by_exact_head: HashMap::new(),
            by_lower_head: HashMap::new(),
        }
    }

    /// Builds the default production slash registry from `crate::default_slash_family_descriptors()`.
    pub fn default_compiled() -> Self {
        Self::from_descriptors(crate::default_slash_family_descriptors())
    }

    /// Builds a slash registry by concatenating per-family [`SlashFamilyDescriptor`]s, panicking
    /// loudly on duplicate command names/aliases or invalid metadata (`#1681`).
    pub fn from_descriptors(descriptors: &[SlashFamilyDescriptor]) -> Self {
        Self::try_from_descriptors(descriptors)
            .unwrap_or_else(|err| panic!("compiled slash registry validation failed: {err}"))
    }

    fn stage_descriptors_against(
        existing_entries_len: usize,
        existing_lower_heads: &HashMap<String, usize>,
        descriptors: &[SlashFamilyDescriptor],
    ) -> Result<StagedSlashAdditions, String> {
        let total_len: usize = descriptors.iter().map(|d| d.commands.len()).sum();
        let mut entries = Vec::with_capacity(total_len);
        let mut advertised_names = Vec::with_capacity(total_len);
        let mut exact_heads = Vec::with_capacity(total_len);
        let mut lower_heads: HashMap<String, usize> = HashMap::with_capacity(total_len);

        for descriptor in descriptors {
            if descriptor.family.trim().is_empty() {
                return Err("slash family descriptor has empty family name".to_string());
            }
            for &entry in descriptor.commands {
                if entry.name.is_empty()
                    || entry.name.starts_with('/')
                    || entry.name.chars().any(char::is_whitespace)
                    || entry.name.chars().any(|c| c.is_ascii_uppercase())
                {
                    return Err(format!(
                        "invalid canonical slash command name {:?} in family '{}'",
                        entry.name, descriptor.family
                    ));
                }
                if entry.usage.trim().is_empty() {
                    return Err(format!(
                        "slash command '{}' in family '{}' has empty usage",
                        entry.name, descriptor.family
                    ));
                }
                if entry.description.trim().is_empty() {
                    return Err(format!(
                        "slash command '{}' in family '{}' has empty description",
                        entry.name, descriptor.family
                    ));
                }
                let lower_name = entry.name.to_ascii_lowercase();
                if existing_lower_heads.contains_key(&lower_name)
                    || lower_heads.contains_key(&lower_name)
                {
                    return Err(format!(
                        "duplicate slash command registration: '{}'",
                        entry.name
                    ));
                }
                let idx = existing_entries_len + entries.len();
                entries.push(entry);
                exact_heads.push((entry.name, idx));
                lower_heads.insert(lower_name, idx);
                if entry.advertised {
                    advertised_names.push(entry.name);
                }

                for &alias in entry.aliases {
                    if alias.is_empty()
                        || alias.starts_with('/')
                        || alias.chars().any(char::is_whitespace)
                    {
                        return Err(format!(
                            "invalid slash command alias {:?} on '{}' in family '{}'",
                            alias, entry.name, descriptor.family
                        ));
                    }
                    let lower_alias = alias.to_ascii_lowercase();
                    if existing_lower_heads.contains_key(&lower_alias)
                        || lower_heads.contains_key(&lower_alias)
                    {
                        return Err(format!(
                            "duplicate slash command alias '{}' on '{}'",
                            alias, entry.name
                        ));
                    }
                    exact_heads.push((alias, idx));
                    lower_heads.insert(lower_alias, idx);
                }
            }
        }

        Ok(StagedSlashAdditions {
            entries,
            advertised_names,
            exact_heads,
            lower_heads,
        })
    }

    /// Atomically extends this slash registry with additional per-family
    /// [`SlashFamilyDescriptor`]s, returning `Err` without mutating `self` on duplicate command
    /// names/aliases or invalid metadata.
    pub fn try_extend_from_descriptors(
        &mut self,
        descriptors: &[SlashFamilyDescriptor],
    ) -> Result<(), String> {
        let staged = Self::stage_descriptors_against(
            self.entries.len(),
            &self.by_lower_head,
            descriptors,
        )?;
        self.entries.extend(staged.entries);
        for (head, idx) in staged.exact_heads {
            self.by_exact_head.insert(head, idx);
        }
        self.by_lower_head.extend(staged.lower_heads);
        if !staged.advertised_names.is_empty() {
            self.advertised_names.extend(staged.advertised_names);
            self.advertised_names.sort_unstable();
        }
        Ok(())
    }

    /// Extends this slash registry with additional per-family [`SlashFamilyDescriptor`]s,
    /// panicking loudly on duplicate command names/aliases or invalid metadata.
    pub fn extend_from_descriptors(&mut self, descriptors: &[SlashFamilyDescriptor]) {
        self.try_extend_from_descriptors(descriptors)
            .unwrap_or_else(|err| panic!("compiled slash registry validation failed: {err}"));
    }

    /// Consumes `self` and returns a slash registry extended with extra descriptors.
    pub fn try_with_extra_descriptors(
        mut self,
        descriptors: &[SlashFamilyDescriptor],
    ) -> Result<Self, String> {
        self.try_extend_from_descriptors(descriptors)?;
        Ok(self)
    }

    /// Consumes `self` and returns a slash registry extended with extra descriptors, panicking
    /// loudly on duplicate command names/aliases or invalid metadata.
    pub fn with_extra_descriptors(mut self, descriptors: &[SlashFamilyDescriptor]) -> Self {
        self.extend_from_descriptors(descriptors);
        self
    }

    /// Builds a slash registry by concatenating per-family [`SlashFamilyDescriptor`]s, returning
    /// `Err` on duplicate command names or aliases (within a family or across families), empty
    /// family/usage/description fields, or malformed command names (`#1681`).
    pub fn try_from_descriptors(descriptors: &[SlashFamilyDescriptor]) -> Result<Self, String> {
        let mut reg = Self::empty();
        reg.try_extend_from_descriptors(descriptors)?;
        reg.entries.shrink_to_fit();
        reg.advertised_names.shrink_to_fit();
        Ok(reg)
    }

    /// Returns all registered slash command entries.
    #[inline]
    pub fn all_entries(&self) -> &[SlashCommandEntry] {
        &self.entries
    }

    /// Returns all advertised slash command names in sorted alphabetical order.
    #[inline]
    pub fn all_remote_slash_commands(&self) -> &[&'static str] {
        &self.advertised_names
    }

    /// Looks up a command entry by exact command head (accepting with or without `'/'`).
    #[inline]
    pub fn lookup_entry(&self, cmd: &str) -> Option<&SlashCommandEntry> {
        let head = extract_slash_head(cmd)?;
        let idx = self.by_exact_head.get(head)?;
        self.entries.get(*idx)
    }

    /// Looks up a command entry case-insensitively on command head (accepting with or without `'/'`).
    #[inline]
    pub fn lookup_entry_icase(&self, cmd: &str) -> Option<&SlashCommandEntry> {
        let head = extract_slash_head(cmd)?;
        let idx = self.by_lower_head.get(&head.to_ascii_lowercase())?;
        self.entries.get(*idx)
    }

    /// Returns the required role bitmask for `cmd` against this assembled registry.
    pub fn required_slash_role(&self, cmd: &str) -> u64 {
        required_slash_role_with(
            cmd,
            |c| self.lookup_entry(c),
            |c| self.lookup_entry_icase(c),
        )
    }

    /// Returns all advertised slash command names permitted for `role`.
    pub fn remote_slash_commands_for_role(&self, role: u64) -> Vec<&'static str> {
        remote_slash_commands_for_role_with(
            role,
            self.all_remote_slash_commands(),
            |c| self.required_slash_role(c),
        )
    }

    /// Formats the `SlashError` remote command list message (`"Commands: [...]"`).
    pub fn format_remote_command_list_reason(&self, role: u64) -> String {
        format_remote_command_list_reason_from(self.remote_slash_commands_for_role(role))
    }

    /// Returns the detailed usage string for command `name` (with or without leading `'/'`).
    pub fn slash_command_usage(&self, name: &str) -> Option<&'static str> {
        self.lookup_entry_icase(name).and_then(|e| e.detailed_usage)
    }

    /// Formats `/help` output for `role`, optionally scoped to a specific `topic`.
    pub fn format_slash_help(&self, role: u64, topic: Option<&str>) -> String {
        format_slash_help_with(
            role,
            topic,
            self.all_remote_slash_commands(),
            |r| self.remote_slash_commands_for_role(r),
            |n| self.slash_command_usage(n),
        )
    }

    /// Prepares a slash command dispatch decision against this assembled registry without retaining
    /// any reference to `&self` in the returned [`PreparedSlashDispatch`].
    fn prepare_dispatch<'a>(
        &self,
        ctx: &crate::router::ServerContext,
        session: &eve_machonet::SessionState,
        service: &str,
        cmd: &'a str,
    ) -> PreparedSlashDispatch<'a> {
        prepare_slash_dispatch_with(
            ctx,
            session,
            service,
            cmd,
            |h| self.lookup_entry(h),
            |h| self.lookup_entry_icase(h),
            |c| self.required_slash_role(c),
            |r| self.format_remote_command_list_reason(r),
            |role, inv| format_slash_help_for_invocation(self, role, inv.rest),
        )
    }

    /// Synchronously dispatches a slash command against this assembled registry.
    pub fn dispatch_slash_command(
        &self,
        ctx: &crate::router::ServerContext,
        session: &eve_machonet::SessionState,
        service: &str,
        args: &[PyRep],
    ) -> SlashDispatchOutcome {
        let cmd = extract_slash_arg(args);
        let prepared = self.prepare_dispatch(ctx, session, service, cmd);
        execute_prepared_slash_sync(ctx, session, prepared)
    }

    /// Asynchronously dispatches a slash command against this assembled registry.
    pub async fn dispatch_slash_command_async(
        &self,
        ctx: &crate::router::ServerContext,
        session: &mut eve_machonet::SessionState,
        service: &str,
        args: &[PyRep],
    ) -> Result<PyRep, BridgeRpcError> {
        let cmd = extract_slash_arg(args);
        let prepared = self.prepare_dispatch(ctx, session, service, cmd);
        execute_prepared_slash_async(ctx, session, prepared).await
    }
}

fn extract_slash_head(cmd: &str) -> Option<&str> {
    let head = if let Some(inv) = parse_slash_invocation(cmd) {
        inv.head_raw
    } else {
        let trimmed = cmd.trim();
        let end = trimmed.find(char::is_whitespace).unwrap_or(trimmed.len());
        &trimmed[..end]
    };
    (!head.is_empty()).then_some(head)
}

fn extract_slash_arg(args: &[PyRep]) -> &str {
    crate::router::rpc_args::RpcArgs::positional(args)
        .get_raw(0, "cmd")
        .and_then(|a| a.as_str())
        .unwrap_or("")
        .trim()
}

fn required_slash_role_with<'a>(
    cmd: &str,
    lookup_exact: impl Fn(&str) -> Option<&'a SlashCommandEntry>,
    lookup_icase: impl Fn(&str) -> Option<&'a SlashCommandEntry>,
) -> u64 {
    let trimmed = cmd.trim();
    if trimmed == "/" {
        return ROLE_ANY_REMOTE;
    }
    let Some(inv) = parse_slash_invocation(trimmed) else {
        return service_roles::ROLE_GM_MASK;
    };
    if inv.head_raw.is_empty() {
        return ROLE_ANY_REMOTE;
    }
    if let Some(entry) = lookup_exact(trimmed) {
        return entry.min_role;
    }
    // Preserve exact-case semantics for commands broader than `ROLE_GM_MASK` (e.g.
    // `/WHOAMI` -> `ROLE_GM_MASK`), while preventing case variations such as `/STRUCTURE`
    // from weakening commands restricted to a narrower GM role subset.
    if let Some(icase_entry) = lookup_icase(trimmed) {
        if (icase_entry.min_role & service_roles::ROLE_GM_MASK) != service_roles::ROLE_GM_MASK {
            return icase_entry.min_role;
        }
    }
    service_roles::ROLE_GM_MASK
}

fn remote_slash_commands_for_role_with(
    role: u64,
    all_advertised: &[&'static str],
    required_role: impl Fn(&str) -> u64,
) -> Vec<&'static str> {
    all_advertised
        .iter()
        .copied()
        .filter(|name| {
            let with_slash = format!("/{name}");
            (role & required_role(&with_slash)) != 0
        })
        .collect()
}

fn format_remote_command_list_reason_from(cmds: Vec<&'static str>) -> String {
    let quoted: Vec<String> = cmds.into_iter().map(|cmd| format!("'{cmd}'")).collect();
    format!("Commands: [{}]", quoted.join(", "))
}

fn format_slash_help_with(
    role: u64,
    topic: Option<&str>,
    all_advertised: &[&'static str],
    for_role: impl Fn(u64) -> Vec<&'static str>,
    usage_lookup: impl Fn(&str) -> Option<&'static str>,
) -> String {
    let cmds = for_role(role);
    let normalized = topic
        .map(|raw| raw.trim().trim_start_matches('/').to_ascii_lowercase())
        .filter(|name| !name.is_empty());
    if let Some(name) = normalized {
        if !cmds.contains(&name.as_str()) {
            if all_advertised.contains(&name.as_str()) {
                return format!(
                    "/{name}: requires a higher role than your current session role. Use /help to list available commands."
                );
            }
            return format!(
                "Unknown slash command '/{name}'. Use /help to list available commands."
            );
        }
        if let Some(usage) = usage_lookup(&name) {
            return usage.to_string();
        }
        return format!(
            "/{name}: available to your role (no detailed usage entry). Use /help to list commands."
        );
    }
    let joined = cmds
        .iter()
        .map(|c| format!("/{c}"))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "Available slash commands ({}): {joined}. Use /help <command> for usage.",
        cmds.len()
    )
}

/// Looks up a registry entry by exact command head (preserving case-sensitivity parity with
/// `required_slash_role`). Accepts either `"/whoami"` or `"whoami"`.
pub fn lookup_slash_entry(cmd: &str) -> Option<&'static SlashCommandEntry> {
    let head = extract_slash_head(cmd)?;
    SLASH_COMMAND_REGISTRY
        .iter()
        .find(|entry| entry.name == head || entry.aliases.contains(&head))
}

/// Looks up a registry entry case-insensitively on command head (accepting with or without `'/'`).
pub fn lookup_slash_entry_icase(cmd: &str) -> Option<&'static SlashCommandEntry> {
    let head = extract_slash_head(cmd)?;
    SLASH_COMMAND_REGISTRY.iter().find(|entry| {
        entry.name.eq_ignore_ascii_case(head)
            || entry
                .aliases
                .iter()
                .any(|alias| alias.eq_ignore_ascii_case(head))
    })
}

/// Returns the required role bitmask for `cmd`, derived directly from [`SLASH_COMMAND_REGISTRY`].
///
/// Matches legacy `auth_cache::required_slash_role` semantics:
/// - Bare `"/"` requires `ROLE_ANY_REMOTE`.
/// - Empty or unrecognized casing/command defaults to `service_roles::ROLE_GM_MASK`.
pub fn required_slash_role(cmd: &str) -> u64 {
    required_slash_role_with(cmd, lookup_slash_entry, lookup_slash_entry_icase)
}

/// Returns all advertised slash command names permitted for `role`, derived from [`SLASH_COMMAND_REGISTRY`].
pub fn remote_slash_commands_for_role(role: u64) -> Vec<&'static str> {
    remote_slash_commands_for_role_with(role, all_remote_slash_commands(), required_slash_role)
}

/// Formats the `SlashError` remote command list message (`"Commands: [...]"`).
pub fn format_remote_command_list_reason(role: u64) -> String {
    format_remote_command_list_reason_from(remote_slash_commands_for_role(role))
}

/// Returns the detailed usage string for command `name` (with or without leading `'/'`),
/// preserving legacy `slash_command_usage` semantics.
pub fn slash_command_usage(name: &str) -> Option<&'static str> {
    lookup_slash_entry_icase(name).and_then(|e| e.detailed_usage)
}

/// Formats `/help` output for `role`, optionally scoped to a specific `topic`,
/// preserving full parity with legacy `/help` and `/help <cmd>` responses.
pub fn format_slash_help(role: u64, topic: Option<&str>) -> String {
    format_slash_help_with(
        role,
        topic,
        all_remote_slash_commands(),
        remote_slash_commands_for_role,
        slash_command_usage,
    )
}

fn slash_list_error_from_reason(reason: String) -> BridgeRpcError {
    BridgeRpcError::user_error_with_args(UserErrorKey::SlashError, [("reason", UserErrorArg::Str(reason))])
}

fn insufficient_slash_role_error(
    service: &str,
    cmd: &str,
    req_role: u64,
    actual_role: u64,
) -> BridgeRpcError {
    BridgeRpcError::insufficient_role(
        req_role,
        actual_role,
        format!("{service}.SlashCmd"),
        format!("{service}.SlashCmd '{cmd}' requires role mask 0x{req_role:x}"),
    )
}

pub(crate) fn unknown_slash_error(cmd: &str) -> BridgeRpcError {
    let msg = format!("Unknown or unsupported slash command '{cmd}'");
    let reason = format!("UnknownSlashCommand: {msg}");
    BridgeRpcError::with_client_error(
        "UnknownSlashCommand",
        msg,
        ClientError::user_with_args(UserErrorKey::SlashError, [("reason", UserErrorArg::Str(reason))]),
    )
}

pub(crate) fn invalid_slash_arg_error(msg: impl Into<String>) -> BridgeRpcError {
    let msg = msg.into();
    let reason = format!("InvalidSlashArgument: {msg}");
    BridgeRpcError::with_client_error(
        "InvalidSlashArgument",
        msg,
        ClientError::user_with_args(UserErrorKey::SlashError, [("reason", UserErrorArg::Str(reason))]),
    )
}

pub(crate) fn invalid_arguments_error(msg: impl Into<String>) -> BridgeRpcError {
    let msg = msg.into();
    let reason = format!("InvalidArguments: {msg}");
    BridgeRpcError::with_client_error(
        "InvalidArguments",
        msg,
        ClientError::user_with_args(UserErrorKey::SlashError, [("reason", UserErrorArg::Str(reason))]),
    )
}

pub(crate) fn char_not_found_error(char_id: i64) -> BridgeRpcError {
    BridgeRpcError::new("CharacterNotFound", format!("Character {char_id} not found"))
}

fn parse_slash_tokens(rest: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut in_token = false;
    for ch in rest.chars() {
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            } else {
                cur.push(ch);
            }
        } else if ch == '"' || ch == '\'' {
            quote = Some(ch);
            in_token = true;
        } else if ch.is_whitespace() {
            if in_token {
                tokens.push(std::mem::take(&mut cur));
                in_token = false;
            }
        } else {
            cur.push(ch);
            in_token = true;
        }
    }
    if in_token {
        tokens.push(cur);
    }
    tokens
}

fn is_me_or_myship(tok: &str) -> bool {
    tok.eq_ignore_ascii_case("me") || tok.eq_ignore_ascii_case("myship")
}

fn record_gm_audit(ctx: &crate::router::ServerContext, char_id: i64, cmd: &str, ok: bool) {
    let ts = ctx.now_unix();
    tracing::info!(char_id, cmd, ts, ok, "GM slash command audit");
    if let Err(err) = ctx.db.append_gm_audit_entry(char_id, cmd, ts, ok) {
        tracing::warn!(char_id, cmd, "record_gm_audit persistence failed: {err}");
    }
}

const GIVEISK_USAGE: &str = "Usage: /giveisk [me|<character_id>] <positive_integer_amount>";
const GIVEITEM_USAGE: &str =
    "Usage: /giveitem [me|<characterID>] <type_id> [quantity] or /createitem [me|<characterID>] <type_id> [quantity]";
const SETSKILL_USAGE: &str =
    "Usage: /setskill [me|<characterID>] <typeID> <0-5> or /giveskill [me|<characterID>] <typeID> <0-5>";

fn parse_optional_target_char(caller_cid: i64, target: &str) -> Option<i64> {
    if target.eq_ignore_ascii_case("me") || target.eq_ignore_ascii_case("self") {
        Some(caller_cid)
    } else {
        target.parse::<i64>().ok().filter(|&id| id > 0)
    }
}

/// Typed arguments parsed for `/giveisk [me|self|<character_id>] <positive_integer_amount>`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct GiveIskArgs {
    pub target_char_id: i64,
    pub amount_cents: eve_db::IskCents,
}

impl GiveIskArgs {
    /// Parses `/giveisk` arguments without mutating world state, rejecting bad targets,
    /// non-integer or non-positive amounts, and cent-overflow values.
    pub(crate) fn parse(caller_cid: i64, rest: &str) -> Result<Self, BridgeRpcError> {
        let tokens = parse_slash_tokens(rest);
        let token_strs: Vec<&str> = tokens.iter().map(String::as_str).collect();
        let (target_char_id, amount_tok) = match token_strs.as_slice() {
            [amt] => (caller_cid, *amt),
            [target, amt] => {
                let Some(target_id) = parse_optional_target_char(caller_cid, target) else {
                    return Err(invalid_slash_arg_error(GIVEISK_USAGE));
                };
                (target_id, *amt)
            }
            _ => return Err(invalid_slash_arg_error(GIVEISK_USAGE)),
        };
        let Ok(amount_isk) = amount_tok.parse::<i64>() else {
            return Err(invalid_slash_arg_error(GIVEISK_USAGE));
        };
        if amount_isk <= 0 {
            return Err(invalid_slash_arg_error("Amount for /giveisk must be positive"));
        }
        let Some(raw_cents) = amount_isk.checked_mul(100) else {
            return Err(BridgeRpcError::with_client_error(
                "BalanceOverflow",
                "Adding ISK would overflow balance",
                ClientError::user_with_args(
                    UserErrorKey::SlashError,
                    [(
                        "reason",
                        UserErrorArg::Str("BalanceOverflow: Adding ISK would overflow balance".to_string()),
                    )],
                ),
            ));
        };
        Ok(Self {
            target_char_id,
            amount_cents: eve_db::IskCents::from_raw_cents(raw_cents),
        })
    }
}

/// Typed arguments parsed for `/setskill` and `/giveskill` (`[me|self|<characterID>] <typeID> <0-5>`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SetSkillArgs {
    pub target_char_id: i64,
    pub skill_type_id: eve_sde::TypeId,
    pub level: u8,
}

impl SetSkillArgs {
    /// Parses `/setskill` or `/giveskill` arguments without mutating world state, validating
    /// target character syntax, positive `typeID`, and bounded skill level `0..=5`.
    pub(crate) fn parse(caller_cid: i64, rest: &str) -> Result<Self, BridgeRpcError> {
        let tokens = parse_slash_tokens(rest);
        let token_strs: Vec<&str> = tokens.iter().map(String::as_str).collect();
        let (target_char_id, skill_id_str, lvl_str) = match token_strs.as_slice() {
            [s, l] => (caller_cid, *s, *l),
            [target, s, l] => {
                let Some(target_id) = parse_optional_target_char(caller_cid, target) else {
                    return Err(invalid_slash_arg_error(SETSKILL_USAGE));
                };
                (target_id, *s, *l)
            }
            _ => return Err(invalid_slash_arg_error(SETSKILL_USAGE)),
        };
        let Some(skill_type_id) = skill_id_str.parse::<u32>().ok().filter(|&id| id > 0) else {
            return Err(invalid_slash_arg_error("Invalid skill_id for /setskill"));
        };
        let Ok(level) = lvl_str.parse::<u8>() else {
            return Err(invalid_slash_arg_error("Invalid level for /setskill"));
        };
        if level > 5 {
            return Err(invalid_slash_arg_error("Level for /setskill must be between 0 and 5"));
        }
        Ok(Self {
            target_char_id,
            skill_type_id,
            level,
        })
    }
}

/// Syntax-level target/argument representation for `/giveitem` and `/createitem`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GiveItemArgs {
    Explicit {
        target_char_id: i64,
        type_id: u32,
        quantity: i32,
    },
    /// Two positive integers `[a, b]` could mean either `<charID> <typeID>` (qty = 1) or
    /// `<typeID> <quantity>` targeting the caller; resolved against world characters + SDE.
    AmbiguousNumericPair {
        caller_char_id: i64,
        first: i64,
        second: i32,
    },
}

/// Fully resolved arguments for `/giveitem` and `/createitem`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ResolvedGiveItemArgs {
    pub target_char_id: i64,
    pub type_id: u32,
    pub quantity: i32,
}

impl GiveItemArgs {
    /// Parses `/giveitem` or `/createitem` syntax without mutating world state, validating
    /// target tokens, positive `typeID`, and positive `i32` quantity.
    pub(crate) fn parse(caller_cid: i64, rest: &str) -> Result<Self, BridgeRpcError> {
        let tokens = parse_slash_tokens(rest);
        let token_strs: Vec<&str> = tokens.iter().map(String::as_str).collect();
        match token_strs.as_slice() {
            [type_str] => {
                let Some(type_id) = type_str.parse::<u32>().ok().filter(|&id| id > 0) else {
                    return Err(invalid_slash_arg_error("Invalid type_id for /giveitem"));
                };
                Ok(Self::Explicit {
                    target_char_id: caller_cid,
                    type_id,
                    quantity: 1,
                })
            }
            [who, type_str, qty_str] => {
                let Some(target_char_id) = parse_optional_target_char(caller_cid, who) else {
                    return Err(invalid_slash_arg_error(GIVEITEM_USAGE));
                };
                let Some(type_id) = type_str.parse::<u32>().ok().filter(|&id| id > 0) else {
                    return Err(invalid_slash_arg_error("Invalid type_id for /giveitem"));
                };
                let Ok(quantity) = qty_str.parse::<i32>() else {
                    return Err(invalid_slash_arg_error("Quantity for /giveitem must be positive"));
                };
                if quantity <= 0 {
                    return Err(invalid_slash_arg_error("Quantity for /giveitem must be positive"));
                }
                Ok(Self::Explicit {
                    target_char_id,
                    type_id,
                    quantity,
                })
            }
            [tok0, tok1] => {
                if tok0.eq_ignore_ascii_case("me") || tok0.eq_ignore_ascii_case("self") {
                    let Some(type_id) = tok1.parse::<u32>().ok().filter(|&id| id > 0) else {
                        return Err(invalid_slash_arg_error("Invalid type_id for /giveitem"));
                    };
                    return Ok(Self::Explicit {
                        target_char_id: caller_cid,
                        type_id,
                        quantity: 1,
                    });
                }
                let Some(first) = tok0.parse::<i64>().ok().filter(|&id| id > 0) else {
                    return Err(invalid_slash_arg_error(GIVEITEM_USAGE));
                };
                let Ok(second) = tok1.parse::<i32>() else {
                    return Err(invalid_slash_arg_error("Quantity for /giveitem must be positive"));
                };
                if second <= 0 {
                    return Err(invalid_slash_arg_error("Quantity for /giveitem must be positive"));
                }
                Ok(Self::AmbiguousNumericPair {
                    caller_char_id: caller_cid,
                    first,
                    second,
                })
            }
            _ => Err(invalid_slash_arg_error(GIVEITEM_USAGE)),
        }
    }

    /// Resolves ambiguous two-integer invocations against known characters and SDE types.
    pub(crate) fn resolve(
        self,
        sde: &eve_sde::SdeRegistry,
        char_exists: impl FnOnce(i64) -> bool,
    ) -> Result<ResolvedGiveItemArgs, BridgeRpcError> {
        match self {
            Self::Explicit {
                target_char_id,
                type_id,
                quantity,
            } => Ok(ResolvedGiveItemArgs {
                target_char_id,
                type_id,
                quantity,
            }),
            Self::AmbiguousNumericPair {
                caller_char_id,
                first,
                second,
            } => {
                if char_exists(first) {
                    return Ok(ResolvedGiveItemArgs {
                        target_char_id: first,
                        type_id: second as u32,
                        quantity: 1,
                    });
                }
                let second_is_valid_type = sde
                    .types
                    .get(&(second as u32))
                    .is_some_and(|rec| rec.category_id != 0);
                let first_is_known_type = u32::try_from(first)
                    .ok()
                    .is_some_and(|t| sde.types.contains_key(&t));
                if !first_is_known_type && second_is_valid_type {
                    return Err(char_not_found_error(first));
                }
                if let Ok(type_id) = u32::try_from(first) {
                    Ok(ResolvedGiveItemArgs {
                        target_char_id: caller_char_id,
                        type_id,
                        quantity: second,
                    })
                } else {
                    Err(char_not_found_error(first))
                }
            }
        }
    }
}

const HEAL_USAGE: &str = "Usage: /heal [me|self|myship|<targetID>]";
const KILL_USAGE: &str = "Usage: /kill <me|self|myship|targetID>";

fn is_self_ship_alias(tok: &str) -> bool {
    is_me_or_myship(tok)
        || tok.eq_ignore_ascii_case("self")
}

/// Target parsed for `/heal [me|self|myship|<targetID>]` (`#1193`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HealSlashTarget {
    SelfShip,
    EntityOrCharId(i64),
}

/// Typed arguments parsed for `/heal` (`#1193`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct HealSlashArgs {
    pub target: HealSlashTarget,
}

/// Parses `/heal` arguments, accepting empty args, self aliases, or a single positive entity/character ID.
pub(crate) fn parse_heal_slash_args(rest: &str) -> Result<HealSlashArgs, BridgeRpcError> {
    let tokens = parse_slash_tokens(rest);
    let token_strs: Vec<&str> = tokens.iter().map(String::as_str).collect();
    match token_strs.as_slice() {
        [] => Ok(HealSlashArgs {
            target: HealSlashTarget::SelfShip,
        }),
        [tok] if is_self_ship_alias(tok) => Ok(HealSlashArgs {
            target: HealSlashTarget::SelfShip,
        }),
        [tok] => tok
            .parse::<i64>()
            .ok()
            .filter(|&id| id > 0)
            .map(|id| HealSlashArgs {
                target: HealSlashTarget::EntityOrCharId(id),
            })
            .ok_or_else(|| invalid_slash_arg_error(HEAL_USAGE)),
        _ => Err(invalid_slash_arg_error(HEAL_USAGE)),
    }
}

/// Target parsed for `/kill <me|self|myship|targetID>` (`#1193`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KillSlashTarget {
    SelfChar,
    EntityOrCharId(i64),
}

/// Typed arguments parsed for `/kill` (`#1193`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct KillSlashArgs {
    pub target: KillSlashTarget,
}

/// Parses `/kill` arguments, requiring either a self alias or a single positive target entity/character ID.
pub(crate) fn parse_kill_slash_args(rest: &str) -> Result<KillSlashArgs, BridgeRpcError> {
    let tokens = parse_slash_tokens(rest);
    let token_strs: Vec<&str> = tokens.iter().map(String::as_str).collect();
    match token_strs.as_slice() {
        [tok] if is_self_ship_alias(tok) => Ok(KillSlashArgs {
            target: KillSlashTarget::SelfChar,
        }),
        [tok] => tok
            .parse::<i64>()
            .ok()
            .filter(|&id| id > 0)
            .map(|id| KillSlashArgs {
                target: KillSlashTarget::EntityOrCharId(id),
            })
            .ok_or_else(|| invalid_slash_arg_error(KILL_USAGE)),
        _ => Err(invalid_slash_arg_error(KILL_USAGE)),
    }
}

const TELEPORT_USAGE: &str =
    "Usage: /teleport|/tr|/translocate|/moveme [me|myship|<char_id>] <location_id> [noblock]";

/// Target resolved syntactically for `/teleport`, `/tr`, `/translocate`, and `/moveme` (`#1193`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TeleportSlashTarget {
    SelfChar,
    CharId(i64),
}

/// Typed arguments parsed for `/teleport`, `/tr`, `/translocate`, and `/moveme` (`#1193`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TeleportSlashArgs {
    pub target: TeleportSlashTarget,
    pub location_id: i64,
    pub noblock: bool,
}

/// Parses `/teleport`, `/tr`, `/translocate`, and `/moveme` arguments, accepting
/// `[me|myship|<char_id>] <location_id> [noblock]` and `<location_id> [me|myship] [noblock]`.
pub(crate) fn parse_teleport_slash_args(rest: &str) -> Result<TeleportSlashArgs, BridgeRpcError> {
    let tokens = parse_slash_tokens(rest);
    let mut noblock = false;
    let mut positional: Vec<&str> = Vec::with_capacity(tokens.len());
    for tok in &tokens {
        if tok.eq_ignore_ascii_case("noblock") {
            noblock = true;
        } else {
            positional.push(tok.as_str());
        }
    }
    let parse_pos_id = |tok: &str| tok.parse::<i64>().ok().filter(|&id| id > 0);
    let usage_err = || invalid_slash_arg_error(TELEPORT_USAGE);
    match positional.as_slice() {
        [loc_tok] => Ok(TeleportSlashArgs {
            target: TeleportSlashTarget::SelfChar,
            location_id: parse_pos_id(loc_tok).ok_or_else(usage_err)?,
            noblock,
        }),
        [first, loc_tok]
            if is_me_or_myship(first) =>
        {
            Ok(TeleportSlashArgs {
                target: TeleportSlashTarget::SelfChar,
                location_id: parse_pos_id(loc_tok).ok_or_else(usage_err)?,
                noblock,
            })
        }
        [loc_tok, second]
            if is_me_or_myship(second) =>
        {
            Ok(TeleportSlashArgs {
                target: TeleportSlashTarget::SelfChar,
                location_id: parse_pos_id(loc_tok).ok_or_else(usage_err)?,
                noblock,
            })
        }
        [char_tok, loc_tok] => {
            let char_id = parse_pos_id(char_tok).ok_or_else(usage_err)?;
            let location_id = parse_pos_id(loc_tok).ok_or_else(usage_err)?;
            Ok(TeleportSlashArgs {
                target: TeleportSlashTarget::CharId(char_id),
                location_id,
                noblock,
            })
        }
        _ => Err(usage_err()),
    }
}

const FIT_USAGE: &str = "Usage: /fit [me|myship|<ship_id|char_id>] <type_id> [flag_id]";

/// Typed arguments parsed syntactically for `/fit` (`#1193`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FitSlashArgs {
    /// `[me|myship] <type_id> [flag_id]` or `<type_id>` targeting the caller's active ship.
    CallerShip {
        type_id: u32,
        explicit_flag: Option<eve_db::InventoryFlag>,
    },
    /// `<first_i64> <second_u32> [third_flag_u16]`: resolved in `dispatch_fit_slash` against
    /// world items and characters between `<ship_id|char_id> <type_id> [flag_id]` and
    /// `<type_id> <flag_id>` on the caller's ship.
    NumericPrefix {
        first: i64,
        second: u32,
        third_flag: Option<eve_db::InventoryFlag>,
    },
}

/// Parses `/fit` arguments syntactically without querying DB/SDE (`#1193`).
pub(crate) fn parse_fit_slash_args(rest: &str) -> Result<FitSlashArgs, BridgeRpcError> {
    let tokens = parse_slash_tokens(rest);
    let token_strs: Vec<&str> = tokens.iter().map(String::as_str).collect();
    let parse_pos_u32 = |tok: &str| tok.parse::<u32>().ok().filter(|&id| id > 0);
    let parse_pos_i64 = |tok: &str| tok.parse::<i64>().ok().filter(|&id| id > 0);
    let parse_pos_flag = |tok: &str| {
        tok.parse::<u16>()
            .ok()
            .filter(|&id| id > 0)
            .map(eve_db::InventoryFlag::from_u16)
    };

    match token_strs.as_slice() {
        [alias] if is_me_or_myship(alias) => {
            Err(invalid_slash_arg_error("Usage: /fit me <type_id> [flag_id]"))
        }
        [alias, tid_tok]
            if is_me_or_myship(alias) =>
        {
            let type_id = parse_pos_u32(tid_tok)
                .ok_or_else(|| invalid_slash_arg_error("Usage: /fit me <type_id> [flag_id]"))?;
            Ok(FitSlashArgs::CallerShip {
                type_id,
                explicit_flag: None,
            })
        }
        [alias, tid_tok, flag_tok]
            if is_me_or_myship(alias) =>
        {
            let type_id = parse_pos_u32(tid_tok)
                .ok_or_else(|| invalid_slash_arg_error("Usage: /fit me <type_id> [flag_id]"))?;
            let explicit_flag = Some(
                parse_pos_flag(flag_tok)
                    .ok_or_else(|| invalid_slash_arg_error("Invalid flag_id for /fit"))?,
            );
            Ok(FitSlashArgs::CallerShip {
                type_id,
                explicit_flag,
            })
        }
        [tid_tok] => {
            let type_id =
                parse_pos_u32(tid_tok).ok_or_else(|| invalid_slash_arg_error(FIT_USAGE))?;
            Ok(FitSlashArgs::CallerShip {
                type_id,
                explicit_flag: None,
            })
        }
        [first_tok, second_tok] => {
            let first =
                parse_pos_i64(first_tok).ok_or_else(|| invalid_slash_arg_error(FIT_USAGE))?;
            let second =
                parse_pos_u32(second_tok).ok_or_else(|| invalid_slash_arg_error(FIT_USAGE))?;
            Ok(FitSlashArgs::NumericPrefix {
                first,
                second,
                third_flag: None,
            })
        }
        [first_tok, second_tok, third_tok] => {
            let first = parse_pos_i64(first_tok).ok_or_else(|| {
                invalid_slash_arg_error("Usage: /fit <ship_id|char_id> <type_id> [flag_id]")
            })?;
            let second = parse_pos_u32(second_tok).ok_or_else(|| {
                invalid_slash_arg_error("Usage: /fit <ship_id|char_id> <type_id> [flag_id]")
            })?;
            let third_flag = Some(
                parse_pos_flag(third_tok)
                    .ok_or_else(|| invalid_slash_arg_error("Invalid flag_id for /fit"))?,
            );
            Ok(FitSlashArgs::NumericPrefix {
                first,
                second,
                third_flag,
            })
        }
        _ => Err(invalid_slash_arg_error(FIT_USAGE)),
    }
}

const LOAD_USAGE: &str = "Usage: /load [target|me] <type_id> [quantity]";

/// Typed arguments parsed syntactically for `/load` (`#1193`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LoadSlashArgs {
    /// `[me|myship] <type_id> [quantity]` or `<type_id>` targeting the caller.
    Caller { type_id: u32, quantity: i32 },
    /// `<target_id> <type_id> <quantity>` targeting a specific character, container, ship, or station.
    TargetId {
        target_id: i64,
        type_id: u32,
        quantity: i32,
    },
    /// Two positive integers `[first, second]`: resolved against stations, characters, items, and
    /// structures between `<target_id> <type_id>` (qty 1) and `<type_id> <quantity>` on caller.
    NumericPair { first: i64, second: i32 },
}

/// Parses `/load` arguments syntactically with positive quantity validation (`#1193`).
pub(crate) fn parse_load_slash_args(rest: &str) -> Result<LoadSlashArgs, BridgeRpcError> {
    let tokens = parse_slash_tokens(rest);
    let token_strs: Vec<&str> = tokens.iter().map(String::as_str).collect();
    let parse_pos_u32 = |tok: &str| tok.parse::<u32>().ok().filter(|&id| id > 0);
    let parse_pos_i64 = |tok: &str| tok.parse::<i64>().ok().filter(|&id| id > 0);
    let parse_pos_qty = |tok: &str| {
        tok.parse::<i32>()
            .ok()
            .filter(|&q| q > 0)
            .ok_or_else(|| invalid_slash_arg_error("Quantity for /load must be a positive integer"))
    };

    match token_strs.as_slice() {
        [alias] if is_me_or_myship(alias) => {
            Err(invalid_slash_arg_error("Usage: /load me <type_id> [quantity]"))
        }
        [alias, tid_tok]
            if is_me_or_myship(alias) =>
        {
            let type_id = parse_pos_u32(tid_tok)
                .ok_or_else(|| invalid_slash_arg_error(LOAD_USAGE))?;
            Ok(LoadSlashArgs::Caller {
                type_id,
                quantity: 1,
            })
        }
        [alias, tid_tok, qty_tok]
            if is_me_or_myship(alias) =>
        {
            let type_id = parse_pos_u32(tid_tok)
                .ok_or_else(|| invalid_slash_arg_error(LOAD_USAGE))?;
            let quantity = parse_pos_qty(qty_tok)?;
            Ok(LoadSlashArgs::Caller { type_id, quantity })
        }
        [tid_tok] => {
            let type_id =
                parse_pos_u32(tid_tok).ok_or_else(|| invalid_slash_arg_error(LOAD_USAGE))?;
            Ok(LoadSlashArgs::Caller {
                type_id,
                quantity: 1,
            })
        }
        [first_tok, second_tok] => {
            let first =
                parse_pos_i64(first_tok).ok_or_else(|| invalid_slash_arg_error(LOAD_USAGE))?;
            let second = parse_pos_qty(second_tok)?;
            Ok(LoadSlashArgs::NumericPair { first, second })
        }
        [target_tok, tid_tok, qty_tok] => {
            let target_id =
                parse_pos_i64(target_tok).ok_or_else(|| invalid_slash_arg_error(LOAD_USAGE))?;
            let type_id =
                parse_pos_u32(tid_tok).ok_or_else(|| invalid_slash_arg_error(LOAD_USAGE))?;
            let quantity = parse_pos_qty(qty_tok)?;
            Ok(LoadSlashArgs::TargetId {
                target_id,
                type_id,
                quantity,
            })
        }
        _ => Err(invalid_slash_arg_error(LOAD_USAGE)),
    }
}

const SPAWN_USAGE: &str = "Usage: /spawn [char_id] <type_id> [quantity]";
const SPAWNNPC_USAGE: &str = "Usage: /spawnnpc [me|<characterID>] <type_id>";
const UNSPAWN_USAGE: &str = "Usage: /unspawn <entity_id>";
const SETATTR_USAGE: &str = "Usage: /setattr <item_id|me> <attribute_id> <value>";
const SPAWNWRECK_USAGE: &str = "Usage: /spawnwreck <typeID> [count]";
const SOAK_USAGE: &str = "Usage: /soak logi <count|status|stop>";
const DEADWARP_USAGE: &str = "Usage: /deadwarp [status|stop]";
const SYSJUNKCLEAR_USAGE: &str = "Usage: /sysjunkclear";
const BACKINTIME_USAGE: &str = "Usage: /backintime";
const MAX_SPAWN_QUANTITY: i32 = 100;
const MAX_SOAK_LOGI_ARGS_COUNT: usize = 50;
const MAX_SPAWNWRECK_ARGS_COUNT: usize = 50;

/// Syntax-level arguments parsed for `/spawn [me|<char_id>] <type_id> [quantity]` (`#1193`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SpawnSlashArgs {
    Caller {
        type_id: u32,
        quantity: i32,
    },
    CharId {
        target_char_id: i64,
        type_id: u32,
        quantity: i32,
    },
    NumericPair {
        first: i64,
        second: i64,
    },
}

/// Resolved arguments for `/spawn` after checking whether an integer prefix matches a character (`#1193`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ResolvedSpawnSlashArgs {
    pub target_char_id: i64,
    pub type_id: u32,
    pub quantity: i32,
}

impl SpawnSlashArgs {
    /// Resolves ambiguous two-integer invocations against known characters without mutating state.
    pub(crate) fn resolve(
        self,
        caller_cid: i64,
        is_known_char: impl FnOnce(i64) -> bool,
    ) -> Result<ResolvedSpawnSlashArgs, BridgeRpcError> {
        match self {
            Self::Caller { type_id, quantity } => Ok(ResolvedSpawnSlashArgs {
                target_char_id: caller_cid,
                type_id,
                quantity,
            }),
            Self::CharId {
                target_char_id,
                type_id,
                quantity,
            } => {
                if target_char_id != caller_cid && !is_known_char(target_char_id) {
                    return Err(char_not_found_error(target_char_id));
                }
                Ok(ResolvedSpawnSlashArgs {
                    target_char_id,
                    type_id,
                    quantity,
                })
            }
            Self::NumericPair { first, second } => {
                if first > 0 && (first == caller_cid || is_known_char(first)) {
                    let type_id = u32::try_from(second)
                        .map_err(|_| invalid_slash_arg_error(SPAWN_USAGE))?;
                    return Ok(ResolvedSpawnSlashArgs {
                        target_char_id: first,
                        type_id,
                        quantity: 1,
                    });
                }
                let type_id =
                    u32::try_from(first).map_err(|_| invalid_slash_arg_error(SPAWN_USAGE))?;
                let qty = i32::try_from(second).map_err(|_| {
                    invalid_slash_arg_error("Quantity for /spawn must be between 1 and 100")
                })?;
                if !(1..=MAX_SPAWN_QUANTITY).contains(&qty) {
                    return Err(invalid_slash_arg_error(
                        "Quantity for /spawn must be between 1 and 100",
                    ));
                }
                Ok(ResolvedSpawnSlashArgs {
                    target_char_id: caller_cid,
                    type_id,
                    quantity: qty,
                })
            }
        }
    }
}

/// Parses `/spawn` arguments syntactically (`#1193`).
pub(crate) fn parse_spawn_slash_args(rest: &str) -> Result<SpawnSlashArgs, BridgeRpcError> {
    let tokens = parse_slash_tokens(rest);
    let token_strs: Vec<&str> = tokens.iter().map(String::as_str).collect();
    let parse_qty = |tok: &str| {
        tok.parse::<i32>()
            .ok()
            .filter(|q| (1..=MAX_SPAWN_QUANTITY).contains(q))
            .ok_or_else(|| {
                invalid_slash_arg_error("Quantity for /spawn must be between 1 and 100")
            })
    };

    match token_strs.as_slice() {
        [alias] if is_self_ship_alias(alias) => Err(invalid_slash_arg_error(SPAWN_USAGE)),
        [tid_tok] => {
            let type_id = tid_tok
                .parse::<u32>()
                .map_err(|_| invalid_slash_arg_error(SPAWN_USAGE))?;
            Ok(SpawnSlashArgs::Caller {
                type_id,
                quantity: 1,
            })
        }
        [alias, tid_tok] if is_self_ship_alias(alias) => {
            let type_id = tid_tok
                .parse::<u32>()
                .map_err(|_| invalid_slash_arg_error(SPAWN_USAGE))?;
            Ok(SpawnSlashArgs::Caller {
                type_id,
                quantity: 1,
            })
        }
        [alias, tid_tok, qty_tok] if is_self_ship_alias(alias) => {
            let type_id = tid_tok
                .parse::<u32>()
                .map_err(|_| invalid_slash_arg_error(SPAWN_USAGE))?;
            let quantity = parse_qty(qty_tok)?;
            Ok(SpawnSlashArgs::Caller { type_id, quantity })
        }
        [first_tok, second_tok] => {
            let first = first_tok
                .parse::<i64>()
                .ok()
                .filter(|&v| v >= 0)
                .ok_or_else(|| invalid_slash_arg_error(SPAWN_USAGE))?;
            let second = second_tok
                .parse::<i64>()
                .ok()
                .ok_or_else(|| {
                    invalid_slash_arg_error("Quantity for /spawn must be between 1 and 100")
                })?;
            Ok(SpawnSlashArgs::NumericPair { first, second })
        }
        [who_tok, tid_tok, qty_tok] => {
            let target_char_id = who_tok
                .parse::<i64>()
                .ok()
                .filter(|&id| id > 0)
                .ok_or_else(|| invalid_slash_arg_error(SPAWN_USAGE))?;
            let type_id = tid_tok
                .parse::<u32>()
                .map_err(|_| invalid_slash_arg_error(SPAWN_USAGE))?;
            let quantity = parse_qty(qty_tok)?;
            Ok(SpawnSlashArgs::CharId {
                target_char_id,
                type_id,
                quantity,
            })
        }
        _ => Err(invalid_slash_arg_error(SPAWN_USAGE)),
    }
}

/// Target syntax parsed for `/spawnnpc [me|<characterID>] <type_id>` (`#1193`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SpawnNpcTarget {
    Caller,
    ExplicitCharId(i64),
}

/// Typed arguments parsed for `/spawnnpc` (`#1193`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SpawnNpcSlashArgs {
    pub target: SpawnNpcTarget,
    pub type_id: u32,
}

/// Parses `/spawnnpc` arguments syntactically (`#1193`).
pub(crate) fn parse_spawn_npc_slash_args(rest: &str) -> Result<SpawnNpcSlashArgs, BridgeRpcError> {
    let tokens = parse_slash_tokens(rest);
    let token_strs: Vec<&str> = tokens.iter().map(String::as_str).collect();
    let (target, type_str) = match token_strs.as_slice() {
        [type_str] => (SpawnNpcTarget::Caller, *type_str),
        [who, type_str] => {
            if who.eq_ignore_ascii_case("me") || who.eq_ignore_ascii_case("self") {
                (SpawnNpcTarget::Caller, *type_str)
            } else {
                let target_cid = who
                    .parse::<i64>()
                    .ok()
                    .filter(|&id| id > 0)
                    .ok_or_else(|| invalid_slash_arg_error(SPAWNNPC_USAGE))?;
                (SpawnNpcTarget::ExplicitCharId(target_cid), *type_str)
            }
        }
        _ => return Err(invalid_slash_arg_error(SPAWNNPC_USAGE)),
    };
    let type_id = type_str
        .parse::<u32>()
        .map_err(|_| invalid_slash_arg_error(SPAWNNPC_USAGE))?;
    Ok(SpawnNpcSlashArgs { target, type_id })
}

/// Typed arguments parsed for `/unspawn` and `/despawn` (`#1193`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct UnspawnSlashArgs {
    pub target_id: i64,
}

/// Parses `/unspawn` / `/despawn` arguments, requiring a single positive entity ID (`#1193`).
pub(crate) fn parse_unspawn_slash_args(rest: &str) -> Result<UnspawnSlashArgs, BridgeRpcError> {
    let tokens = parse_slash_tokens(rest);
    let token_strs: Vec<&str> = tokens.iter().map(String::as_str).collect();
    match token_strs.as_slice() {
        [tok] => tok
            .parse::<i64>()
            .ok()
            .filter(|&id| id > 0)
            .map(|target_id| UnspawnSlashArgs { target_id })
            .ok_or_else(|| invalid_slash_arg_error(UNSPAWN_USAGE)),
        _ => Err(invalid_slash_arg_error(UNSPAWN_USAGE)),
    }
}

/// Target syntax parsed for `/setattr <item_id|me> <attribute_id> <value>` (`#1193`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SetAttrTarget {
    SelfShip,
    ItemOrCharId(i64),
}

/// Typed arguments parsed for `/setattr` (`#1193`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SetAttrSlashArgs {
    pub target: SetAttrTarget,
    pub attr_id: u16,
    pub value: f64,
}

/// Parses `/setattr` arguments, validating target syntax, `u16` attribute ID, and finite `f64` value (`#1193`).
pub(crate) fn parse_setattr_slash_args(rest: &str) -> Result<SetAttrSlashArgs, BridgeRpcError> {
    let tokens = parse_slash_tokens(rest);
    let token_strs: Vec<&str> = tokens.iter().map(String::as_str).collect();
    let [item_tok, attr_tok, val_tok] = token_strs.as_slice() else {
        return Err(invalid_slash_arg_error(SETATTR_USAGE));
    };
    let attr_id = attr_tok
        .parse::<u16>()
        .map_err(|_| invalid_slash_arg_error(SETATTR_USAGE))?;
    let value = val_tok
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())
        .ok_or_else(|| {
            invalid_slash_arg_error("Attribute value for /setattr must be a finite number")
        })?;
    let target = if is_self_ship_alias(item_tok) {
        SetAttrTarget::SelfShip
    } else {
        let id = item_tok.parse::<i64>().map_err(|_| {
            invalid_slash_arg_error(format!("Invalid item_id '{item_tok}' for /setattr"))
        })?;
        SetAttrTarget::ItemOrCharId(id)
    };
    Ok(SetAttrSlashArgs {
        target,
        attr_id,
        value,
    })
}

/// Syntax-level arguments parsed for `/spawnwreck [me|<char_id>] <typeID> [count]` (`#1193`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SpawnWreckSlashArgs {
    Caller {
        source_type_id: u32,
        count: usize,
    },
    CharId {
        target_char_id: i64,
        source_type_id: u32,
        count: usize,
    },
    NumericPair {
        first: i64,
        second: i64,
    },
}

/// Resolved arguments for `/spawnwreck` after checking whether an integer prefix matches a character (`#1193`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ResolvedSpawnWreckSlashArgs {
    pub target_char_id: i64,
    pub source_type_id: u32,
    pub count: usize,
}

impl SpawnWreckSlashArgs {
    /// Resolves ambiguous two-integer invocations against known characters without mutating state.
    pub(crate) fn resolve(
        self,
        caller_cid: i64,
        is_known_char: impl FnOnce(i64) -> bool,
    ) -> Result<ResolvedSpawnWreckSlashArgs, BridgeRpcError> {
        match self {
            Self::Caller {
                source_type_id,
                count,
            } => Ok(ResolvedSpawnWreckSlashArgs {
                target_char_id: caller_cid,
                source_type_id,
                count,
            }),
            Self::CharId {
                target_char_id,
                source_type_id,
                count,
            } => {
                if target_char_id != caller_cid && !is_known_char(target_char_id) {
                    return Err(char_not_found_error(target_char_id));
                }
                Ok(ResolvedSpawnWreckSlashArgs {
                    target_char_id,
                    source_type_id,
                    count,
                })
            }
            Self::NumericPair { first, second } => {
                if first > 0 && (first == caller_cid || is_known_char(first)) {
                    let source_type_id = u32::try_from(second)
                        .ok()
                        .filter(|&id| id > 0)
                        .ok_or_else(|| invalid_arguments_error(SPAWNWRECK_USAGE))?;
                    return Ok(ResolvedSpawnWreckSlashArgs {
                        target_char_id: first,
                        source_type_id,
                        count: 1,
                    });
                }
                let source_type_id = u32::try_from(first)
                    .ok()
                    .filter(|&id| id > 0)
                    .ok_or_else(|| invalid_arguments_error(SPAWNWRECK_USAGE))?;
                let count = usize::try_from(second)
                    .ok()
                    .filter(|n| (1..=MAX_SPAWNWRECK_ARGS_COUNT).contains(n))
                    .ok_or_else(|| {
                        invalid_arguments_error(format!(
                            "Count for /spawnwreck must be between 1 and {MAX_SPAWNWRECK_ARGS_COUNT}"
                        ))
                    })?;
                Ok(ResolvedSpawnWreckSlashArgs {
                    target_char_id: caller_cid,
                    source_type_id,
                    count,
                })
            }
        }
    }
}

/// Parses `/spawnwreck` arguments syntactically (`#1193`).
pub(crate) fn parse_spawnwreck_slash_args(
    rest: &str,
) -> Result<SpawnWreckSlashArgs, BridgeRpcError> {
    let tokens = parse_slash_tokens(rest);
    let token_strs: Vec<&str> = tokens.iter().map(String::as_str).collect();
    let parse_pos_u32 = |tok: &str| tok.parse::<u32>().ok().filter(|&id| id > 0);
    let parse_count = |tok: &str| {
        tok.parse::<usize>()
            .ok()
            .filter(|n| (1..=MAX_SPAWNWRECK_ARGS_COUNT).contains(n))
            .ok_or_else(|| {
                invalid_arguments_error(format!(
                    "Count for /spawnwreck must be between 1 and {MAX_SPAWNWRECK_ARGS_COUNT}"
                ))
            })
    };

    match token_strs.as_slice() {
        [tid_tok] => {
            let source_type_id =
                parse_pos_u32(tid_tok).ok_or_else(|| invalid_arguments_error(SPAWNWRECK_USAGE))?;
            Ok(SpawnWreckSlashArgs::Caller {
                source_type_id,
                count: 1,
            })
        }
        [alias, tid_tok] if is_self_ship_alias(alias) => {
            let source_type_id =
                parse_pos_u32(tid_tok).ok_or_else(|| invalid_arguments_error(SPAWNWRECK_USAGE))?;
            Ok(SpawnWreckSlashArgs::Caller {
                source_type_id,
                count: 1,
            })
        }
        [alias, tid_tok, count_tok] if is_self_ship_alias(alias) => {
            let source_type_id =
                parse_pos_u32(tid_tok).ok_or_else(|| invalid_arguments_error(SPAWNWRECK_USAGE))?;
            let count = parse_count(count_tok)?;
            Ok(SpawnWreckSlashArgs::Caller {
                source_type_id,
                count,
            })
        }
        [first_tok, second_tok] => {
            let first = first_tok
                .parse::<i64>()
                .ok()
                .filter(|&id| id > 0)
                .ok_or_else(|| invalid_arguments_error(SPAWNWRECK_USAGE))?;
            let second = second_tok.parse::<i64>().map_err(|_| {
                invalid_arguments_error(format!(
                    "Count for /spawnwreck must be between 1 and {MAX_SPAWNWRECK_ARGS_COUNT}"
                ))
            })?;
            Ok(SpawnWreckSlashArgs::NumericPair { first, second })
        }
        [who_tok, tid_tok, count_tok] => {
            let target_char_id = who_tok
                .parse::<i64>()
                .ok()
                .filter(|&id| id > 0)
                .ok_or_else(|| invalid_arguments_error(SPAWNWRECK_USAGE))?;
            let source_type_id =
                parse_pos_u32(tid_tok).ok_or_else(|| invalid_arguments_error(SPAWNWRECK_USAGE))?;
            let count = parse_count(count_tok)?;
            Ok(SpawnWreckSlashArgs::CharId {
                target_char_id,
                source_type_id,
                count,
            })
        }
        _ => Err(invalid_arguments_error(SPAWNWRECK_USAGE)),
    }
}

/// Sub-action parsed for `/soak logi <count|status|stop>` (`#1193`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SoakLogiAction {
    Status,
    Stop,
    Start { count: usize },
}

/// Typed arguments parsed for `/soak` (`#1193`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SoakSlashArgs {
    Logi(SoakLogiAction),
}

/// Parses `/soak` arguments syntactically (`#1193`).
pub(crate) fn parse_soak_slash_args(rest: &str) -> Result<SoakSlashArgs, BridgeRpcError> {
    let tokens = parse_slash_tokens(rest);
    let token_strs: Vec<&str> = tokens.iter().map(String::as_str).collect();
    let arg = match token_strs.as_slice() {
        ["logi", arg] => *arg,
        ["status"] => "status",
        ["stop"] => "stop",
        _ => return Err(invalid_arguments_error(SOAK_USAGE)),
    };
    if arg.eq_ignore_ascii_case("status") {
        return Ok(SoakSlashArgs::Logi(SoakLogiAction::Status));
    }
    if arg.eq_ignore_ascii_case("stop") {
        return Ok(SoakSlashArgs::Logi(SoakLogiAction::Stop));
    }
    let Ok(count) = arg.parse::<usize>() else {
        return Err(invalid_arguments_error(SOAK_USAGE));
    };
    if !(1..=MAX_SOAK_LOGI_ARGS_COUNT).contains(&count) {
        return Err(invalid_arguments_error(format!(
            "Logi soak cruiser count must be between 1 and {MAX_SOAK_LOGI_ARGS_COUNT}"
        )));
    }
    Ok(SoakSlashArgs::Logi(SoakLogiAction::Start { count }))
}

/// Typed arguments parsed for `/deadwarp [start|status|stop]` (`#1193`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DeadwarpSlashArgs {
    Start,
    Status,
    Stop,
}

/// Parses `/deadwarp` arguments syntactically (`#1193`).
pub(crate) fn parse_deadwarp_slash_args(rest: &str) -> Result<DeadwarpSlashArgs, BridgeRpcError> {
    let tokens = parse_slash_tokens(rest);
    let token_strs: Vec<&str> = tokens.iter().map(String::as_str).collect();
    match token_strs.as_slice() {
        [] => Ok(DeadwarpSlashArgs::Start),
        [sub] if sub.eq_ignore_ascii_case("start") => Ok(DeadwarpSlashArgs::Start),
        [sub] if sub.eq_ignore_ascii_case("status") => Ok(DeadwarpSlashArgs::Status),
        [sub] if sub.eq_ignore_ascii_case("stop") => Ok(DeadwarpSlashArgs::Stop),
        _ => Err(invalid_arguments_error(DEADWARP_USAGE)),
    }
}

/// Typed zero-argument marker parsed for `/sysjunkclear` (`#1193`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SysJunkClearSlashArgs;

/// Parses `/sysjunkclear` arguments, rejecting any extraneous tokens (`#1193`).
pub(crate) fn parse_sysjunkclear_slash_args(
    rest: &str,
) -> Result<SysJunkClearSlashArgs, BridgeRpcError> {
    let tokens = parse_slash_tokens(rest);
    if tokens.is_empty() {
        Ok(SysJunkClearSlashArgs)
    } else {
        Err(invalid_arguments_error(SYSJUNKCLEAR_USAGE))
    }
}

/// Typed marker parsed for `/backintime [me]` (`#1193`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BackInTimeSlashArgs;

/// Parses `/backintime` arguments, accepting empty arguments or `"me"` (`#1193`).
pub(crate) fn parse_backintime_slash_args(
    rest: &str,
) -> Result<BackInTimeSlashArgs, BridgeRpcError> {
    let tokens = parse_slash_tokens(rest);
    let token_strs: Vec<&str> = tokens.iter().map(String::as_str).collect();
    match token_strs.as_slice() {
        [] => Ok(BackInTimeSlashArgs),
        [tok] if tok.eq_ignore_ascii_case("me") => Ok(BackInTimeSlashArgs),
        _ => Err(invalid_arguments_error(BACKINTIME_USAGE)),
    }
}

enum PreparedSlashDispatch<'a> {
    Immediate(Result<PyRep, BridgeRpcError>),
    Help {
        cid: i64,
        cmd: &'a str,
        reply: String,
    },
    Execute {
        cid: i64,
        cmd: &'a str,
        inv: SlashInvocation<'a>,
        handler: SlashHandler,
    },
}

fn format_slash_help_for_invocation(reg: &SlashRegistry, role: u64, rest: &str) -> String {
    let tokens = parse_slash_tokens(rest);
    let topic = tokens.split_first().map(|(first, _)| first.as_str());
    reg.format_slash_help(role, topic)
}

/// Identifies the built-in `/help` handler bound from `SLASH_COMMAND_REGISTRY` so per-context
/// `SlashRegistry` dispatch renders help from the active context's commands while leaving any
/// custom test override handler untouched (and avoiding edits to forbidden `services/` files).
fn is_builtin_help_entry(entry: &SlashCommandEntry) -> bool {
    entry.name == "help"
        && matches!(
            (entry.handler, lookup_slash_entry("help").map(|b| b.handler)),
            (SlashHandler::Sync(h), Some(SlashHandler::Sync(builtin_h)))
                if std::ptr::fn_addr_eq(h, builtin_h)
        )
}

#[allow(clippy::too_many_arguments)]
fn prepare_slash_dispatch_with<'a, 'r>(
    ctx: &crate::router::ServerContext,
    session: &eve_machonet::SessionState,
    service: &str,
    cmd: &'a str,
    lookup_exact: impl Fn(&str) -> Option<&'r SlashCommandEntry>,
    lookup_icase: impl Fn(&str) -> Option<&'r SlashCommandEntry>,
    required_role: impl Fn(&str) -> u64,
    format_list_reason: impl Fn(u64) -> String,
    format_help: impl Fn(u64, &SlashInvocation<'_>) -> String,
) -> PreparedSlashDispatch<'a> {
    if is_slash_list_query(cmd) {
        if service == "publicQaToolsServer" {
            let (_, cid) = match crate::router::ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return PreparedSlashDispatch::Immediate(Err(e)),
            };
            let req_role = required_role(cmd);
            if !crate::router::ServerContext::has_gm_role_mask(session.role, req_role) {
                record_gm_audit(ctx, cid, cmd, false);
                return PreparedSlashDispatch::Immediate(Err(insufficient_slash_role_error(
                    service,
                    cmd,
                    req_role,
                    session.role,
                )));
            }
            record_gm_audit(ctx, cid, cmd, false);
            return PreparedSlashDispatch::Immediate(Err(slash_list_error_from_reason(
                format_list_reason(session.role),
            )));
        }
        if let Err(e) = crate::router::ServerContext::require_auth(session) {
            return PreparedSlashDispatch::Immediate(Err(e));
        }
        return PreparedSlashDispatch::Immediate(Err(slash_list_error_from_reason(
            format_list_reason(session.role),
        )));
    }

    let (_, cid) = match crate::router::ServerContext::require_character(session) {
        Ok(v) => v,
        Err(e) => return PreparedSlashDispatch::Immediate(Err(e)),
    };

    let req_role = required_role(cmd);
    if !crate::router::ServerContext::has_gm_role_mask(session.role, req_role) {
        record_gm_audit(ctx, cid, cmd, false);
        return PreparedSlashDispatch::Immediate(Err(insufficient_slash_role_error(
            service,
            cmd,
            req_role,
            session.role,
        )));
    }

    let Some(inv) = parse_slash_invocation(cmd) else {
        record_gm_audit(ctx, cid, cmd, false);
        return PreparedSlashDispatch::Immediate(Err(unknown_slash_error(cmd)));
    };

    if let Some(entry) = lookup_exact(inv.head_raw) {
        if is_builtin_help_entry(entry) {
            return PreparedSlashDispatch::Help {
                cid,
                cmd,
                reply: format_help(session.role, &inv),
            };
        }
        return PreparedSlashDispatch::Execute {
            cid,
            cmd,
            inv,
            handler: entry.handler,
        };
    }

    // `notify_emitters_character_services` commands (e.g. `/STRUCTURE`, `/FastCheckout`)
    // match heads case-insensitively while `character_gm_tools` / `gm_soak_commands` rows
    // match exact-case (e.g. `/WHOAMI` fails).
    if let Some(icase_entry) = lookup_icase(inv.head_raw) {
        if icase_entry.case_insensitive {
            if is_builtin_help_entry(icase_entry) {
                return PreparedSlashDispatch::Help {
                    cid,
                    cmd,
                    reply: format_help(session.role, &inv),
                };
            }
            return PreparedSlashDispatch::Execute {
                cid,
                cmd,
                inv,
                handler: icase_entry.handler,
            };
        }
    }

    record_gm_audit(ctx, cid, cmd, false);
    PreparedSlashDispatch::Immediate(Err(unknown_slash_error(cmd)))
}

fn execute_prepared_slash_sync(
    ctx: &crate::router::ServerContext,
    session: &eve_machonet::SessionState,
    prepared: PreparedSlashDispatch<'_>,
) -> SlashDispatchOutcome {
    match prepared {
        PreparedSlashDispatch::Immediate(res) => SlashDispatchOutcome::Handled(res),
        PreparedSlashDispatch::Help { cid, cmd, reply } => {
            record_gm_audit(ctx, cid, cmd, true);
            SlashDispatchOutcome::Handled(Ok(PyRep::String(reply)))
        }
        PreparedSlashDispatch::Execute {
            cid,
            cmd,
            inv,
            handler: SlashHandler::Sync(handler),
        } => {
            let res = handler(ctx, session, &inv);
            record_gm_audit(ctx, cid, cmd, res.is_ok());
            SlashDispatchOutcome::Handled(res)
        }
        PreparedSlashDispatch::Execute {
            handler: SlashHandler::SyncMut(_) | SlashHandler::Async(_),
            ..
        } => SlashDispatchOutcome::RequiresAsync,
    }
}

async fn execute_prepared_slash_async(
    ctx: &crate::router::ServerContext,
    session: &mut eve_machonet::SessionState,
    prepared: PreparedSlashDispatch<'_>,
) -> Result<PyRep, BridgeRpcError> {
    match prepared {
        PreparedSlashDispatch::Immediate(res) => res,
        PreparedSlashDispatch::Help { cid, cmd, reply } => {
            record_gm_audit(ctx, cid, cmd, true);
            Ok(PyRep::String(reply))
        }
        PreparedSlashDispatch::Execute {
            cid,
            cmd,
            inv,
            handler,
        } => {
            let res = match handler {
                SlashHandler::Sync(f) => f(ctx, session, &inv),
                SlashHandler::SyncMut(f) => f(ctx, session, &inv),
                SlashHandler::Async(f) => f(ctx, session, &inv).await,
            };
            record_gm_audit(ctx, cid, cmd, res.is_ok());
            res
        }
    }
}

/// Central single-entry synchronous dispatcher for `slash.SlashCmd` and `publicQaToolsServer.SlashCmd` (`#1193`).
///
/// Parses the command head once, enforces authentication/character selection and the row's
/// `min_role`, invokes bound [`SlashHandler::Sync`] entries directly, yields
/// [`SlashDispatchOutcome::RequiresAsync`] for `SyncMut`/`Async` entries requiring
/// [`dispatch_slash_command_async`], and rejects unknown slash commands.
pub fn dispatch_slash_command(
    ctx: &crate::router::ServerContext,
    session: &eve_machonet::SessionState,
    service: &str,
    args: &[PyRep],
) -> SlashDispatchOutcome {
    let cmd = extract_slash_arg(args);
    let prepared = {
        let registry = ctx.slash_registry();
        registry.prepare_dispatch(ctx, session, service, cmd)
    };
    execute_prepared_slash_sync(ctx, session, prepared)
}

/// Central single-entry asynchronous dispatcher for `slash.SlashCmd` and
/// `publicQaToolsServer.SlashCmd` (`#1193`).
///
/// Executes synchronous (`Sync` / `SyncMut`) and asynchronous (`Async`) bound registry handlers
/// while sharing identical list-query, character-selection, role-gate, audit, and unknown-command
/// rejection behavior with [`dispatch_slash_command`].
pub async fn dispatch_slash_command_async(
    ctx: &crate::router::ServerContext,
    session: &mut eve_machonet::SessionState,
    service: &str,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let cmd = extract_slash_arg(args);
    let prepared = {
        let registry = ctx.slash_registry();
        registry.prepare_dispatch(ctx, session, service, cmd)
    };
    execute_prepared_slash_async(ctx, session, prepared).await
}

#[cfg(test)]
pub(crate) fn parse_slash_invocation_preserving_trailing_ws(
    cmd: &str,
) -> Option<SlashInvocation<'_>> {
    let trimmed_start = cmd.trim_start();
    let without_slash = trimmed_start.strip_prefix('/')?;
    let split_idx = without_slash
        .find(char::is_whitespace)
        .unwrap_or(without_slash.len());
    let (head_raw, after_head) = without_slash.split_at(split_idx);
    let had_whitespace_after_head = after_head.starts_with(char::is_whitespace);
    Some(SlashInvocation {
        raw: trimmed_start.trim_end(),
        head_raw,
        head_lower: head_raw.to_ascii_lowercase(),
        rest: after_head.trim(),
        had_whitespace_after_head,
    })
}

#[cfg(test)]
pub(crate) async fn dispatch_registered_for_test(
    ctx: &crate::router::ServerContext,
    session: &mut eve_machonet::SessionState,
    inv: &SlashInvocation<'_>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    let (handler, help_reply) = {
        let registry = ctx.slash_registry();
        let entry = *registry.lookup_entry(inv.head_raw).or_else(|| {
            registry
                .lookup_entry_icase(inv.head_raw)
                .filter(|e| e.case_insensitive)
        })?;
        let help_reply = is_builtin_help_entry(&entry)
            .then(|| format_slash_help_for_invocation(&registry, session.role, inv.rest));
        (entry.handler, help_reply)
    };
    if let Some(reply) = help_reply {
        return Some(Ok(PyRep::String(reply)));
    }
    let res = match handler {
        SlashHandler::Sync(f) => f(ctx, session, inv),
        SlashHandler::SyncMut(f) => f(ctx, session, inv),
        SlashHandler::Async(f) => f(ctx, session, inv).await,
    };
    Some(res)
}

#[cfg(test)]
#[path = "slash_registry_tests.rs"]
mod slash_registry_tests;

#[cfg(test)]
mod extension_tests {
    use super::*;

    fn test_sync_slash(
        _ctx: &crate::router::ServerContext,
        _session: &eve_machonet::SessionState,
        inv: &SlashInvocation<'_>,
    ) -> Result<PyRep, BridgeRpcError> {
        Ok(PyRep::String(format!("sync:{}", inv.head_raw)))
    }

    static BASE_COMMANDS: &[SlashCommandEntry] = &[SlashCommandEntry {
        name: "zeta",
        aliases: &["zeta_alias"],
        min_role: ROLE_GM,
        advertised: true,
        case_insensitive: true,
        usage: "/zeta",
        description: "Base zeta command",
        detailed_usage: Some("Usage: /zeta"),
        handler: SlashHandler::Sync(test_sync_slash),
    }];

    static EXTRA_COMMANDS: &[SlashCommandEntry] = &[
        SlashCommandEntry {
            name: "alpha",
            aliases: &["AlphaAlias"],
            min_role: ROLE_QA_GM,
            advertised: true,
            case_insensitive: false,
            usage: "/alpha",
            description: "Extra alpha command",
            detailed_usage: Some("Usage: /alpha"),
            handler: SlashHandler::Sync(test_sync_slash),
        },
        SlashCommandEntry {
            name: "hidden_cmd",
            aliases: &[],
            min_role: ROLE_GM,
            advertised: false,
            case_insensitive: true,
            usage: "/hidden_cmd",
            description: "Extra unadvertised command",
            detailed_usage: None,
            handler: SlashHandler::Sync(test_sync_slash),
        },
    ];

    static BASE_DESC: &[SlashFamilyDescriptor] = &[SlashFamilyDescriptor {
        family: "base_slash_family",
        commands: BASE_COMMANDS,
    }];

    static EXTRA_DESC: &[SlashFamilyDescriptor] = &[SlashFamilyDescriptor {
        family: "extra_slash_family",
        commands: EXTRA_COMMANDS,
    }];

    #[test]
    fn extend_from_descriptors_adds_commands_aliases_and_keeps_sorted_order() {
        let mut reg = SlashRegistry::from_descriptors(BASE_DESC);
        assert_eq!(reg.all_remote_slash_commands(), &["zeta"]);

        reg.extend_from_descriptors(EXTRA_DESC);
        assert_eq!(reg.all_entries().len(), 3);
        assert_eq!(reg.all_remote_slash_commands(), &["alpha", "zeta"]);
        assert_eq!(
            reg.lookup_entry("/AlphaAlias").map(|e| e.name),
            Some("alpha")
        );
        assert_eq!(
            reg.lookup_entry_icase("/alphaalias").map(|e| e.name),
            Some("alpha")
        );
        assert_eq!(
            reg.lookup_entry("/hidden_cmd").map(|e| e.name),
            Some("hidden_cmd")
        );
        assert_eq!(reg.required_slash_role("/alpha"), ROLE_QA_GM);
        assert_eq!(
            reg.format_remote_command_list_reason(eve_machonet::service_roles::ROLE_QA),
            "Commands: ['alpha']"
        );
        assert_eq!(
            reg.format_remote_command_list_reason(ROLE_QA_GM),
            "Commands: ['alpha', 'zeta']"
        );
        assert_eq!(reg.slash_command_usage("alpha"), Some("Usage: /alpha"));

        let chained = SlashRegistry::from_descriptors(BASE_DESC).with_extra_descriptors(EXTRA_DESC);
        assert_eq!(chained.all_remote_slash_commands(), &["alpha", "zeta"]);
    }

    #[test]
    fn try_extend_from_descriptors_rejects_duplicates_and_bad_metadata_atomically() {
        let mut reg = SlashRegistry::from_descriptors(BASE_DESC);

        static DUP_NAME_CMDS: &[SlashCommandEntry] = &[
            SlashCommandEntry {
                name: "fresh_before_dup",
                aliases: &[],
                min_role: ROLE_GM,
                advertised: true,
                case_insensitive: false,
                usage: "/fresh_before_dup",
                description: "Fresh command before collision",
                detailed_usage: None,
                handler: SlashHandler::Sync(test_sync_slash),
            },
            SlashCommandEntry {
                name: "zeta",
                aliases: &[],
                min_role: ROLE_GM,
                advertised: true,
                case_insensitive: false,
                usage: "/zeta",
                description: "Duplicate zeta",
                detailed_usage: None,
                handler: SlashHandler::Sync(test_sync_slash),
            },
        ];
        static DUP_NAME_DESC: &[SlashFamilyDescriptor] = &[SlashFamilyDescriptor {
            family: "dup_slash_family",
            commands: DUP_NAME_CMDS,
        }];
        let err = reg
            .try_extend_from_descriptors(DUP_NAME_DESC)
            .expect_err("duplicate command name must fail");
        assert!(err.contains("duplicate slash command registration: 'zeta'"));
        assert_eq!(reg.all_entries().len(), 1);
        assert!(reg.lookup_entry("/fresh_before_dup").is_none());

        static DUP_ALIAS_CMDS: &[SlashCommandEntry] = &[SlashCommandEntry {
            name: "other_cmd",
            aliases: &["ZETA_ALIAS"],
            min_role: ROLE_GM,
            advertised: true,
            case_insensitive: false,
            usage: "/other_cmd",
            description: "Collides case-insensitively with zeta alias",
            detailed_usage: None,
            handler: SlashHandler::Sync(test_sync_slash),
        }];
        static DUP_ALIAS_DESC: &[SlashFamilyDescriptor] = &[SlashFamilyDescriptor {
            family: "dup_alias_family",
            commands: DUP_ALIAS_CMDS,
        }];
        let alias_err = reg
            .try_extend_from_descriptors(DUP_ALIAS_DESC)
            .expect_err("case-insensitive alias collision must fail");
        assert!(alias_err.contains("duplicate slash command alias 'ZETA_ALIAS'"));
        assert_eq!(reg.all_entries().len(), 1);

        static UPPERCASE_CMDS: &[SlashCommandEntry] = &[SlashCommandEntry {
            name: "BadUpper",
            aliases: &[],
            min_role: ROLE_GM,
            advertised: false,
            case_insensitive: false,
            usage: "/badupper",
            description: "Invalid uppercase command name",
            detailed_usage: None,
            handler: SlashHandler::Sync(test_sync_slash),
        }];
        static UPPERCASE_DESC: &[SlashFamilyDescriptor] = &[SlashFamilyDescriptor {
            family: "bad_upper_family",
            commands: UPPERCASE_CMDS,
        }];
        assert!(reg.try_extend_from_descriptors(UPPERCASE_DESC).is_err());
        assert_eq!(reg.all_entries().len(), 1);
    }

    #[test]
    #[should_panic(expected = "duplicate slash command registration: 'zeta'")]
    fn extend_from_descriptors_panics_on_duplicate_command() {
        let mut reg = SlashRegistry::from_descriptors(BASE_DESC);
        reg.extend_from_descriptors(BASE_DESC);
    }
}
