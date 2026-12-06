//! Shared workspace layout discovery for server-family crates and integration-test directories
//! (`#1679` Step 5a, `#1680`).
//!
//! Centralizes:
//! 1. Multi-server-crate source discovery (`server_source_roots`): discovers `crates/eve-server/src`
//!    today plus any split server-family crates added in Phases 1–3 (`crates/eve-esi/src`,
//!    `crates/eve-quasar-grpc/src`, `crates/eve-server-*/src`, etc.) while excluding non-server
//!    foundation crates (`eve-db`, `eve-proto`, etc.), `eve-testkit`, and `eve-server-it`.
//! 2. Dual-path integration-test discovery (`resolve_it_tests_dir`, `resolve_it_scan_roots`):
//!    resolves either `crates/eve-server-it/tests/it` / `crates/eve-server-it/src` (post-`#1680`)
//!    or `crates/eve-server/tests/it` (current layout), failing loudly when neither exists.

#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

/// Crates under `crates/` that are foundation libraries, test harnesses, or integration-test crates
/// rather than server production crates.
pub const NON_SERVER_CRATES: &[&str] = &[
    "eve-db",
    "eve-destiny",
    "eve-dogma",
    "eve-machonet",
    "eve-proto",
    "eve-sde",
    "eve-server-it",
    "eve-testkit",
];

/// Primary server crate directory name prior to and during crate splitting.
pub const PRIMARY_SERVER_CRATE: &str = "eve-server";

/// Extracted integration-test crate directory name introduced by `#1680`.
pub const EXTRACTED_IT_CRATE: &str = "eve-server-it";

/// Discovered server-family crate root and its `src/` directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrateSourceRoot {
    /// Cargo crate directory name under `crates/` (e.g. `"eve-server"`, `"eve-esi"`).
    pub crate_name: String,
    /// Path to `<workspace_root>/crates/<crate_name>`.
    pub crate_dir: PathBuf,
    /// Path to `<workspace_root>/crates/<crate_name>/src`.
    pub src_dir: PathBuf,
}

impl CrateSourceRoot {
    /// Returns `true` for the primary `eve-server` crate.
    pub fn is_primary_server(&self) -> bool {
        self.crate_name == PRIMARY_SERVER_CRATE
    }

    /// Formats the canonical repo-relative ratchet/report key for a file relative to `src/`:
    /// always `crates/<crate_name>/src/<rel_in_src>` (including for `eve-server`, `#1679` Step 5b).
    pub fn ratchet_key_for_src_rel(&self, rel_in_src: &str) -> String {
        self.repo_rel_for_src_rel(rel_in_src)
    }

    /// Formats the canonical repo-relative ratchet/report key for a file under `src/services/`:
    /// always `crates/<crate_name>/src/services/<rel_in_services>` (including for `eve-server`,
    /// `#1679` Step 5b).
    pub fn ratchet_key_for_services_rel(&self, rel_in_services: &str) -> String {
        format!("crates/{}/src/services/{rel_in_services}", self.crate_name)
    }

    /// Always formats the repo-relative `crates/<crate_name>/src/<rel_in_src>` path.
    pub fn repo_rel_for_src_rel(&self, rel_in_src: &str) -> String {
        format!("crates/{}/src/{rel_in_src}", self.crate_name)
    }

    /// Always formats the repo-relative `crates/<crate_name>/<rel_in_crate>` path.
    pub fn repo_rel_for_crate_rel(&self, rel_in_crate: &str) -> String {
        format!("crates/{}/{rel_in_crate}", self.crate_name)
    }
}

/// Returns the workspace root containing `crates/` derived from `CARGO_MANIFEST_DIR`.
pub fn default_workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("CARGO_MANIFEST_DIR must point to crates/eve-testkit")
        .to_path_buf()
}

/// Returns `true` if `crate_name` is a known non-server crate (foundation, testkit, or IT crate).
pub fn is_non_server_crate(crate_name: &str) -> bool {
    NON_SERVER_CRATES.contains(&crate_name)
}

/// Returns `true` for designated split router/runtime transport crates (`eve-router`,
/// `eve-server-router`, `eve-server-runtime`, `eve-runtime`) that may host extracted router or
/// transport plumbing modules (`slash_registry`, `binding`, `delta_*`, `session`, `dispatch`,
/// `macho_listener`, `cache_notifications`, `notify_registry`).
pub(crate) fn is_router_runtime_crate(crate_name: &str) -> bool {
    matches!(
        crate_name,
        "eve-router" | "eve-server-router" | "eve-server-runtime" | "eve-runtime"
    )
}

/// Returns `true` for designated split system-actor crates (`eve-system-actor`,
/// `eve-server-system-actor`).
pub(crate) fn is_system_actor_crate(crate_name: &str) -> bool {
    matches!(crate_name, "eve-system-actor" | "eve-server-system-actor")
}

/// Discovers every server-family crate `src/` root under `workspace_root`.
///
/// When `<workspace_root>/Cargo.toml` is present and defines `[workspace] members`, discovery
/// restricts candidates to listed `crates/*` workspace members so stray untracked directories
/// cannot skew ratchet scans. When `Cargo.toml` is absent (e.g. minimal synthetic test layouts),
/// all subdirectories under `<workspace_root>/crates/` are considered. Non-server crates in
/// [`NON_SERVER_CRATES`] are always excluded. Fails loudly if `crates/` is missing or yields
/// zero server source roots.
pub fn server_source_roots(workspace_root: &Path) -> Result<Vec<CrateSourceRoot>, String> {
    let crates_dir = workspace_root.join("crates");
    if !crates_dir.is_dir() {
        return Err(format!(
            "Workspace crates directory not found at {}",
            crates_dir.display()
        ));
    }

    let candidate_names: BTreeSet<String> =
        match workspace_member_crate_names(workspace_root, &crates_dir)? {
            Some(names) => names,
            None => {
                let mut names = BTreeSet::new();
                collect_crate_dir_names(&crates_dir, &mut names)?;
                names
            }
        };

    let mut roots = Vec::new();
    for crate_name in candidate_names {
        if is_non_server_crate(&crate_name) {
            continue;
        }
        let crate_dir = crates_dir.join(&crate_name);
        let src_dir = crate_dir.join("src");
        if src_dir.is_dir() {
            roots.push(CrateSourceRoot {
                crate_name,
                crate_dir,
                src_dir,
            });
        }
    }

    if roots.is_empty() {
        return Err(format!(
            "No server-family crate source roots found under {}",
            crates_dir.display()
        ));
    }

    Ok(roots)
}

/// Returns the primary `eve-server/src` directory (or the first discovered server root when
/// `eve-server` itself has been replaced) under `workspace_root`.
pub fn resolve_primary_server_src_dir(workspace_root: &Path) -> Result<PathBuf, String> {
    let roots = server_source_roots(workspace_root)?;
    if let Some(primary) = roots.iter().find(|r| r.is_primary_server()) {
        return Ok(primary.src_dir.clone());
    }
    Ok(roots[0].src_dir.clone())
}

/// Resolves the primary server `src/` directory in the live workspace.
pub fn default_server_src_dir() -> Result<PathBuf, String> {
    resolve_primary_server_src_dir(&default_workspace_root())
}

/// Resolves the integration-test directory using dual-path auto-detection:
/// 1. `crates/eve-server-it/tests/it` (`#1680` test-target layout, when active in `Cargo.toml`)
/// 2. `crates/eve-server-it/src` (`#1680` library/src layout, when active in `Cargo.toml`)
/// 3. `crates/eve-server/tests/it` (legacy in-crate layout)
///
/// When `<workspace_root>/Cargo.toml` defines `[workspace].members`, `crates/eve-server-it` is
/// only considered active when listed as a workspace member, preventing untracked/stale dirs from
/// shadowing `crates/eve-server/tests/it`. Fails loudly with every checked candidate path if none exist.
pub fn resolve_it_tests_dir(workspace_root: &Path) -> Result<PathBuf, String> {
    let it_active = is_extracted_it_crate_active(workspace_root)?;
    let candidates: Vec<PathBuf> = if it_active {
        it_candidate_paths(workspace_root).into_iter().collect()
    } else {
        vec![workspace_root.join("crates/eve-server/tests/it")]
    };
    for candidate in &candidates {
        if candidate.is_dir() {
            return Ok(candidate.clone());
        }
    }
    Err(format_missing_it_err(&candidates))
}

/// Resolves all existing integration-test source directories for `workspace_root`.
///
/// Collects every present directory across:
/// - `crates/eve-server-it/tests/it` (when `eve-server-it` is active in `[workspace].members` or no `Cargo.toml` exists),
/// - `crates/eve-server/tests/it` (never skipped if both legacy and extracted suites co-exist during `#1680`),
/// - `crates/eve-server-it/src` (when `eve-server-it` is active).
///
/// Fails loudly with checked candidate paths if none exist.
pub fn resolve_it_scan_roots(workspace_root: &Path) -> Result<Vec<PathBuf>, String> {
    let it_active = is_extracted_it_crate_active(workspace_root)?;
    let extracted_it = workspace_root.join("crates/eve-server-it/tests/it");
    let extracted_src = workspace_root.join("crates/eve-server-it/src");
    let legacy_it = workspace_root.join("crates/eve-server/tests/it");

    let mut roots = Vec::new();
    if it_active && extracted_it.is_dir() {
        roots.push(extracted_it);
    }
    if legacy_it.is_dir() {
        roots.push(legacy_it);
    }
    if it_active && extracted_src.is_dir() {
        roots.push(extracted_src);
    }
    if !roots.is_empty() {
        return Ok(roots);
    }

    let checked: Vec<PathBuf> = if it_active {
        it_candidate_paths(workspace_root).into_iter().collect()
    } else {
        vec![workspace_root.join("crates/eve-server/tests/it")]
    };
    Err(format_missing_it_err(&checked))
}

/// Returns `Some(<workspace_root>/crates/eve-server-it)` when the `#1680` extracted IT crate is
/// active (`Cargo.toml` member or absent `Cargo.toml`, and `tests/it` or `src` directory exists),
/// or `None` under the legacy layout.
pub fn resolve_it_crate_dir(workspace_root: &Path) -> Option<PathBuf> {
    if !is_extracted_it_crate_active(workspace_root).unwrap_or(false) {
        return None;
    }
    let it_crate = workspace_root.join("crates").join(EXTRACTED_IT_CRATE);
    if it_crate.join("tests/it").is_dir() || it_crate.join("src").is_dir() {
        Some(it_crate)
    } else {
        None
    }
}

fn is_extracted_it_crate_active(workspace_root: &Path) -> Result<bool, String> {
    let crates_dir = workspace_root.join("crates");
    Ok(
        match workspace_member_crate_names(workspace_root, &crates_dir)? {
            Some(members) => members.contains(EXTRACTED_IT_CRATE),
            None => true,
        },
    )
}

fn workspace_member_crate_names(
    workspace_root: &Path,
    crates_dir: &Path,
) -> Result<Option<BTreeSet<String>>, String> {
    let cargo_toml_path = workspace_root.join("Cargo.toml");
    if !cargo_toml_path.is_file() {
        return Ok(None);
    }
    let raw = std::fs::read_to_string(&cargo_toml_path)
        .map_err(|e| format!("failed to read {}: {e}", cargo_toml_path.display()))?;
    let members = parse_workspace_members(&raw)?;
    if members.is_empty() {
        return Err(format!(
            "{} has no [workspace] members entries",
            cargo_toml_path.display()
        ));
    }
    let mut names = BTreeSet::new();
    for member in members {
        let norm = member.replace('\\', "/");
        let trimmed = norm.trim_start_matches("./").trim_end_matches('/');
        if trimmed == "crates/*" {
            if crates_dir.is_dir() {
                collect_crate_dir_names(crates_dir, &mut names)?;
            }
        } else if let Some(crate_name) = trimmed.strip_prefix("crates/") {
            if !crate_name.is_empty() && !crate_name.contains('/') {
                names.insert(crate_name.to_string());
            }
        }
    }
    Ok(Some(names))
}

/// Resolves the live workspace's integration-test directory via [`resolve_it_tests_dir`].
pub fn default_it_tests_dir() -> Result<PathBuf, String> {
    resolve_it_tests_dir(&default_workspace_root())
}

/// Extracts the repo-relative `"crates/<crate>/..."` prefix from `dir` when `dir` resides inside
/// a `crates/<crate>/...` tree, falling back to `fallback` for synthetic temp paths outside `crates/`.
///
/// Lexically normalizes `.` and `..` components first so uncanonicalized sibling paths such as
/// `CARGO_MANIFEST_DIR.join("../eve-server/tests/it")` resolve to `"crates/eve-server/tests/it"`.
pub fn repo_rel_prefix_for_dir(dir: &Path, fallback: &str) -> String {
    let mut comps: Vec<String> = Vec::new();
    for c in dir.components() {
        match c {
            Component::Normal(s) => comps.push(s.to_string_lossy().to_string()),
            Component::ParentDir => {
                let _ = comps.pop();
            }
            Component::RootDir | Component::Prefix(_) => comps.clear(),
            Component::CurDir => {}
        }
    }

    // Only match `"crates/<eve-*>/..."` so synthetic temp dirs located under an unrelated
    // `/.../crates/` ancestor directory safely fall back to `fallback`.
    if let Some(pos) = comps
        .windows(2)
        .rposition(|w| w[0] == "crates" && w[1].starts_with("eve-"))
    {
        return comps[pos..].join("/");
    }
    fallback.trim_end_matches('/').to_string()
}

/// Looks up a baseline count for `rel_file` in `baseline`, seamlessly bridging legacy
/// crate-relative keys (`"services/foo.rs"`) and repo-relative keys (`"crates/eve-server/src/services/foo.rs"`).
pub fn lookup_baseline_count(
    baseline: &std::collections::BTreeMap<String, usize>,
    rel_file: &str,
    legacy_eve_server_prefix: Option<&str>,
) -> Option<usize> {
    if let Some(&count) = baseline.get(rel_file) {
        return Some(count);
    }
    let prefix = legacy_eve_server_prefix?;
    if let Some(stripped) = rel_file.strip_prefix(prefix) {
        return baseline.get(stripped).copied();
    }
    if !rel_file.starts_with("crates/") {
        let prefixed = format!("{prefix}{rel_file}");
        return baseline.get(&prefixed).copied();
    }
    None
}

fn it_candidate_paths(workspace_root: &Path) -> [PathBuf; 3] {
    [
        workspace_root.join("crates/eve-server-it/tests/it"),
        workspace_root.join("crates/eve-server-it/src"),
        workspace_root.join("crates/eve-server/tests/it"),
    ]
}

fn format_missing_it_err(candidates: &[PathBuf]) -> String {
    let checked: Vec<String> = candidates.iter().map(|p| p.display().to_string()).collect();
    format!(
        "Integration test directory not found; checked: [{}]",
        checked.join(", ")
    )
}

fn collect_crate_dir_names(crates_dir: &Path, out: &mut BTreeSet<String>) -> Result<(), String> {
    let entries = std::fs::read_dir(crates_dir)
        .map_err(|e| format!("failed to read {}: {e}", crates_dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("failed reading dir entry in {}: {e}", crates_dir.display()))?;
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
            out.insert(name.to_string());
        }
    }
    Ok(())
}

/// Strips `#` line comments outside TOML quotes and extracts strings from `[workspace] members = [...]`.
fn parse_workspace_members(cargo_toml: &str) -> Result<Vec<String>, String> {
    let cleaned = strip_toml_comments(cargo_toml);
    let mut in_workspace = false;
    let mut members_body = String::new();
    let mut collecting_members = false;
    let mut bracket_depth = 0usize;

    for line in cleaned.lines() {
        let trimmed = line.trim();
        if !collecting_members && trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_workspace = trimmed == "[workspace]";
            continue;
        }
        if !in_workspace {
            continue;
        }
        if !collecting_members {
            if let Some(after_key) = trimmed.strip_prefix("members") {
                let after_eq = after_key.trim_start();
                if let Some(rhs) = after_eq.strip_prefix('=') {
                    collecting_members = true;
                    append_bracket_slice(rhs, &mut members_body, &mut bracket_depth);
                    if bracket_depth == 0 && members_body.contains(']') {
                        break;
                    }
                }
            }
        } else {
            append_bracket_slice(trimmed, &mut members_body, &mut bracket_depth);
            if bracket_depth == 0 {
                break;
            }
        }
    }

    if !collecting_members {
        return Ok(Vec::new());
    }
    extract_toml_string_list(&members_body)
}

fn strip_toml_comments(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut in_double = false;
    let mut in_single = false;
    let mut chars = src.chars().peekable();
    while let Some(c) = chars.next() {
        if in_double {
            out.push(c);
            if c == '\\' {
                if let Some(esc) = chars.next() {
                    out.push(esc);
                }
            } else if c == '"' {
                in_double = false;
            }
        } else if in_single {
            out.push(c);
            if c == '\'' {
                in_single = false;
            }
        } else if c == '#' {
            for skip in chars.by_ref() {
                if skip == '\n' {
                    out.push('\n');
                    break;
                }
            }
        } else {
            if c == '"' {
                in_double = true;
            } else if c == '\'' {
                in_single = true;
            }
            out.push(c);
        }
    }
    out
}

fn append_bracket_slice(segment: &str, out: &mut String, depth: &mut usize) {
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    for ch in segment.chars() {
        out.push(ch);
        if in_double {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            }
            continue;
        }
        if in_single {
            if ch == '\'' {
                in_single = false;
            }
            continue;
        }
        match ch {
            '"' => in_double = true,
            '\'' => in_single = true,
            '[' => *depth += 1,
            ']' => {
                *depth = depth.saturating_sub(1);
                if *depth == 0 {
                    break;
                }
            }
            _ => {}
        }
    }
    out.push('\n');
}

fn extract_toml_string_list(body: &str) -> Result<Vec<String>, String> {
    let start = body
        .find('[')
        .ok_or_else(|| "Cargo.toml [workspace].members must be a TOML array".to_string())?;
    let mut items = Vec::new();
    let mut chars = body[start + 1..].chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => {
                let mut val = String::new();
                let mut escaped = false;
                for inner in chars.by_ref() {
                    if escaped {
                        val.push(inner);
                        escaped = false;
                    } else if inner == '\\' {
                        escaped = true;
                    } else if inner == '"' {
                        break;
                    } else {
                        val.push(inner);
                    }
                }
                items.push(val);
            }
            '\'' => {
                let mut val = String::new();
                for inner in chars.by_ref() {
                    if inner == '\'' {
                        break;
                    }
                    val.push(inner);
                }
                items.push(val);
            }
            ']' => break,
            _ => {}
        }
    }
    Ok(items)
}

#[cfg(test)]
#[path = "workspace_layout_tests.rs"]
mod workspace_layout_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

    struct TempDirGuard(PathBuf);

    impl TempDirGuard {
        fn new(label: &str) -> Self {
            let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "evomu_workspace_layout_{label}_{}_{seq}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("create tempdir");
            Self(dir)
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn live_workspace_discovers_server_crates_and_current_it_dir() {
        let root = default_workspace_root();
        let servers = server_source_roots(&root).expect("discover server roots");
        let names: Vec<&str> = servers.iter().map(|r| r.crate_name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "eve-esi",
                "eve-quasar-grpc",
                "eve-server",
                "eve-server-bin",
                "eve-server-economy",
                "eve-server-social",
            ]
        );
        assert_eq!(servers[0].src_dir, root.join("crates/eve-esi/src"));
        assert_eq!(servers[1].src_dir, root.join("crates/eve-quasar-grpc/src"));
        assert_eq!(servers[2].src_dir, root.join("crates/eve-server/src"));
        assert_eq!(servers[3].src_dir, root.join("crates/eve-server-bin/src"));
        assert_eq!(servers[4].src_dir, root.join("crates/eve-server-economy/src"));
        assert_eq!(servers[5].src_dir, root.join("crates/eve-server-social/src"));

        let it_dir = resolve_it_tests_dir(&root).expect("resolve live IT dir");
        assert_eq!(it_dir, root.join("crates/eve-server-it/tests/it"));
    }

    #[test]
    fn dual_path_it_discovery_supports_all_layouts_and_fails_loudly_when_missing() {
        // 1. Legacy crates/eve-server/tests/it layout
        let legacy = TempDirGuard::new("it_legacy");
        std::fs::create_dir_all(legacy.0.join("crates/eve-server/tests/it")).unwrap();
        assert_eq!(
            resolve_it_tests_dir(&legacy.0).expect("legacy IT dir"),
            legacy.0.join("crates/eve-server/tests/it")
        );
        assert_eq!(
            resolve_it_scan_roots(&legacy.0).expect("legacy IT scan roots"),
            vec![legacy.0.join("crates/eve-server/tests/it")]
        );
        assert!(resolve_it_crate_dir(&legacy.0).is_none());

        // 2. Extracted crates/eve-server-it/tests/it layout (with optional src/)
        let extracted_tests = TempDirGuard::new("it_extracted_tests");
        std::fs::create_dir_all(extracted_tests.0.join("crates/eve-server-it/tests/it")).unwrap();
        std::fs::create_dir_all(extracted_tests.0.join("crates/eve-server-it/src")).unwrap();
        assert_eq!(
            resolve_it_tests_dir(&extracted_tests.0).expect("extracted tests/it"),
            extracted_tests.0.join("crates/eve-server-it/tests/it")
        );
        assert_eq!(
            resolve_it_scan_roots(&extracted_tests.0).expect("extracted scan roots"),
            vec![
                extracted_tests.0.join("crates/eve-server-it/tests/it"),
                extracted_tests.0.join("crates/eve-server-it/src"),
            ]
        );
        assert_eq!(
            resolve_it_crate_dir(&extracted_tests.0),
            Some(extracted_tests.0.join("crates/eve-server-it"))
        );

        // 3. Extracted crates/eve-server-it/src layout without tests/it/
        let extracted_src = TempDirGuard::new("it_extracted_src");
        std::fs::create_dir_all(extracted_src.0.join("crates/eve-server-it/src")).unwrap();
        assert_eq!(
            resolve_it_tests_dir(&extracted_src.0).expect("extracted src"),
            extracted_src.0.join("crates/eve-server-it/src")
        );
        assert_eq!(
            resolve_it_scan_roots(&extracted_src.0).expect("extracted src scan roots"),
            vec![extracted_src.0.join("crates/eve-server-it/src")]
        );

        // 4. Incremental #1680 extraction: BOTH legacy `crates/eve-server/tests/it` and active
        // `crates/eve-server-it` exist -> include all roots so legacy tests are never shadowed.
        let both = TempDirGuard::new("it_both_active");
        std::fs::write(
            both.0.join("Cargo.toml"),
            "[workspace]\nmembers = [\"crates/eve-server\", \"crates/eve-server-it\"]\n",
        )
        .unwrap();
        std::fs::create_dir_all(both.0.join("crates/eve-server/tests/it")).unwrap();
        std::fs::create_dir_all(both.0.join("crates/eve-server-it/tests/it")).unwrap();
        std::fs::create_dir_all(both.0.join("crates/eve-server-it/src")).unwrap();
        assert_eq!(
            resolve_it_scan_roots(&both.0).expect("both active IT dirs"),
            vec![
                both.0.join("crates/eve-server-it/tests/it"),
                both.0.join("crates/eve-server/tests/it"),
                both.0.join("crates/eve-server-it/src"),
            ]
        );

        // 5. Stale untracked `crates/eve-server-it/src` on disk while `Cargo.toml` omits it ->
        // ignored cleanly so `crates/eve-server/tests/it` stays resolved and untracked dir isn't picked.
        let stale_untracked = TempDirGuard::new("it_stale_untracked");
        std::fs::write(
            stale_untracked.0.join("Cargo.toml"),
            "[workspace]\nmembers = [\"crates/eve-server\"]\n",
        )
        .unwrap();
        std::fs::create_dir_all(stale_untracked.0.join("crates/eve-server/tests/it")).unwrap();
        std::fs::create_dir_all(stale_untracked.0.join("crates/eve-server-it/src")).unwrap();
        assert_eq!(
            resolve_it_tests_dir(&stale_untracked.0).expect("ignores unlisted eve-server-it"),
            stale_untracked.0.join("crates/eve-server/tests/it")
        );
        assert_eq!(
            resolve_it_scan_roots(&stale_untracked.0).expect("scan roots ignore unlisted dir"),
            vec![stale_untracked.0.join("crates/eve-server/tests/it")]
        );
        assert!(resolve_it_crate_dir(&stale_untracked.0).is_none());

        // 6. Neither exists -> loud error naming all checked candidates
        let missing = TempDirGuard::new("it_missing");
        std::fs::create_dir_all(missing.0.join("crates/eve-server/src")).unwrap();
        let err = resolve_it_tests_dir(&missing.0).expect_err("missing IT dir must fail loudly");
        assert!(
            err.contains("eve-server-it") && err.contains("eve-server"),
            "missing IT error must list checked paths, got: {err}"
        );
        let scan_err =
            resolve_it_scan_roots(&missing.0).expect_err("missing IT scan roots must fail loudly");
        assert!(scan_err.contains("eve-server-it") && scan_err.contains("eve-server"));
    }

    #[test]
    fn ratchet_keys_are_always_repo_relative_for_primary_and_sibling_crates() {
        for crate_name in ["eve-server", "eve-quasar-grpc", "eve-esi", "eve-server-bin"] {
            let root = CrateSourceRoot {
                crate_name: crate_name.to_string(),
                crate_dir: PathBuf::from(format!("crates/{crate_name}")),
                src_dir: PathBuf::from(format!("crates/{crate_name}/src")),
            };
            assert_eq!(
                root.ratchet_key_for_src_rel("services/market_orders.rs"),
                format!("crates/{crate_name}/src/services/market_orders.rs")
            );
            assert_eq!(
                root.ratchet_key_for_src_rel("main.rs"),
                format!("crates/{crate_name}/src/main.rs")
            );
            assert_eq!(
                root.ratchet_key_for_services_rel("market_orders.rs"),
                format!("crates/{crate_name}/src/services/market_orders.rs")
            );
        }
    }

    #[test]
    fn lookup_baseline_count_bridges_legacy_and_repo_rel_without_leaking_to_siblings() {
        let mut baseline = std::collections::BTreeMap::new();
        baseline.insert("services/foo.rs".to_string(), 3usize);
        baseline.insert("crates/eve-server/src/services/bar.rs".to_string(), 5usize);
        baseline.insert("crates/eve-esi/src/baz.rs".to_string(), 2usize);

        let prefix = Some("crates/eve-server/src/");
        // Direct hit & reverse repo-rel lookup for eve-server
        assert_eq!(lookup_baseline_count(&baseline, "services/foo.rs", prefix), Some(3));
        assert_eq!(
            lookup_baseline_count(&baseline, "crates/eve-server/src/services/foo.rs", prefix),
            Some(3)
        );
        assert_eq!(lookup_baseline_count(&baseline, "services/bar.rs", prefix), Some(5));
        assert_eq!(
            lookup_baseline_count(&baseline, "crates/eve-server/src/services/bar.rs", prefix),
            Some(5)
        );
        // Sibling crate never inherits eve-server crate-relative baseline
        assert_eq!(
            lookup_baseline_count(&baseline, "crates/eve-esi/src/services/foo.rs", prefix),
            None
        );
        assert_eq!(
            lookup_baseline_count(&baseline, "crates/eve-esi/src/baz.rs", prefix),
            Some(2)
        );
    }

    #[test]
    fn server_source_roots_discovers_sibling_server_crates_and_ignores_non_server_crates() {
        let tmp = TempDirGuard::new("multi_server_roots");
        std::fs::write(
            tmp.0.join("Cargo.toml"),
            r#"
[workspace]
resolver = "2"
members = [
    "crates/eve-proto",
    "crates/eve-db",
    "crates/eve-server",
    "crates/eve-esi",
    "crates/eve-quasar-grpc",
    "crates/eve-server-it",
    "crates/eve-testkit",
]
"#,
        )
        .unwrap();
        for crate_name in [
            "eve-proto",
            "eve-db",
            "eve-server",
            "eve-esi",
            "eve-quasar-grpc",
            "eve-server-it",
            "eve-testkit",
            "unlisted-stray",
        ] {
            std::fs::create_dir_all(tmp.0.join("crates").join(crate_name).join("src")).unwrap();
        }

        let roots = server_source_roots(&tmp.0).expect("discover multi-crate server roots");
        let names: Vec<&str> = roots.iter().map(|r| r.crate_name.as_str()).collect();
        assert_eq!(names, vec!["eve-esi", "eve-quasar-grpc", "eve-server"]);

        // Empty or non-server-only workspace fails loudly
        let empty = TempDirGuard::new("empty_servers");
        std::fs::create_dir_all(empty.0.join("crates/eve-db/src")).unwrap();
        let err = server_source_roots(&empty.0).expect_err("zero server roots must fail loudly");
        assert!(err.contains("No server-family crate source roots found"));
    }

    #[test]
    fn repo_rel_prefix_handles_nested_crates_parent_and_fallback() {
        let nested = PathBuf::from("/tmp/crates/checkout/crates/eve-server-it/tests/it");
        assert_eq!(
            repo_rel_prefix_for_dir(&nested, "fallback"),
            "crates/eve-server-it/tests/it"
        );
        let ancestor_crates = PathBuf::from("/tmp/crates/synth/it");
        assert_eq!(
            repo_rel_prefix_for_dir(&ancestor_crates, "crates/eve-server/tests/it"),
            "crates/eve-server/tests/it"
        );
        let sibling_server = PathBuf::from("/repo/crates/eve-testkit/../eve-server/tests/it");
        assert_eq!(
            repo_rel_prefix_for_dir(&sibling_server, "fallback"),
            "crates/eve-server/tests/it"
        );
        let sibling_extracted =
            PathBuf::from("/repo/crates/eve-testkit/./../eve-server-it/tests/it");
        assert_eq!(
            repo_rel_prefix_for_dir(&sibling_extracted, "fallback"),
            "crates/eve-server-it/tests/it"
        );
        let escaped_crate = PathBuf::from("/repo/crates/eve-testkit/../../target/tmp/it");
        assert_eq!(
            repo_rel_prefix_for_dir(&escaped_crate, "crates/eve-server/tests/it"),
            "crates/eve-server/tests/it"
        );
    }
}
