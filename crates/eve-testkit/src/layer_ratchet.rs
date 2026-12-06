//! Layered dependency scanner and shrink-only wrong-direction ratchet across
//! `crates/eve-server/src/` (`#1678`, `#1679`).
//!
//! Loads layer ordering and module-to-layer rules from
//! `crates/eve-testkit/ratchets/layer_ratchet.json`, scans production and test-only `.rs` files
//! separately (stripping comments, string/char literals, and—for production files—`#[cfg(test)]`
//! items via [`crate::classification_ratchet::clean_non_test_source`]), expands nested `use`
//! trees, and records cross-layer reference counts per ordered `(from_layer, to_layer)` pair.

#![forbid(unsafe_code)]

#[cfg(test)]
#[path = "layer_ratchet_tests.rs"]
mod layer_ratchet_tests;

use crate::classification_ratchet::clean_non_test_source;
use crate::client_harness::{is_ident_byte, strip_rust_comments_and_literals};
use crate::notify_ratchet::{
    collect_rs_files_recursive, find_cfg_test_attr_end, is_test_only_rel_path,
};
use crate::workspace_layout::{default_workspace_root, server_source_roots, CrateSourceRoot};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::path::{Component, Path, PathBuf};

/// Per-direction wrong-way reference budgets (`"<from>-><to>"` -> max allowed count).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LayerBudgets {
    #[serde(default)]
    pub production: BTreeMap<String, usize>,
    #[serde(default)]
    pub test: BTreeMap<String, usize>,
}

/// Data-driven layer ordering, module mapping rules, and shrink-only wrong-direction budgets
/// loaded from `crates/eve-testkit/ratchets/layer_ratchet.json` (`#1678`, `#1679`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LayerRatchet {
    pub version: u32,
    #[serde(default)]
    pub owning_issue: u64,
    #[serde(default)]
    pub description: String,
    pub enforce: bool,
    pub layers: Vec<String>,
    pub top_level: BTreeMap<String, String>,
    pub service_exact: BTreeMap<String, String>,
    pub service_prefix: BTreeMap<String, String>,
    pub service_default: String,
    #[serde(default)]
    pub service_aliases: BTreeMap<String, String>,
    #[serde(default)]
    pub budgets: LayerBudgets,
}

/// Cross-layer reference summary for either production files or test-only files.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LayerScopeReport {
    pub files_scanned: usize,
    pub total_cross_layer_refs: usize,
    pub wrong_direction_total: usize,
    pub pair_counts: BTreeMap<(String, String), usize>,
    pub per_file_wrong_direction: BTreeMap<String, usize>,
    pub per_file_total: BTreeMap<String, usize>,
    pub file_layers: BTreeMap<String, String>,
}

impl LayerScopeReport {
    /// Returns the observed cross-layer reference count for `(from_layer, to_layer)`.
    pub fn count_pair(&self, from_layer: &str, to_layer: &str) -> usize {
        self.pair_counts.get(&(from_layer.to_string(), to_layer.to_string())).copied().unwrap_or(0)
    }

    /// Returns up to `limit` files with the highest wrong-direction reference count in this scope.
    pub fn top_wrong_direction_files(&self, limit: usize) -> Vec<(&str, usize, &str)> {
        let mut items: Vec<(&str, usize, &str)> = self
            .per_file_wrong_direction
            .iter()
            .filter(|(_, &c)| c > 0)
            .map(|(f, &c)| (f.as_str(), c, self.file_layers.get(f).map(String::as_str).unwrap_or("")))
            .collect();
        items.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
        items.truncate(limit);
        items
    }
}

/// Full scan output returned by [`LayerRatchet::scan`], separated into production and test files.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LayerScanReport {
    pub layers: Vec<String>,
    pub production: LayerScopeReport,
    pub test: LayerScopeReport,
}

impl LayerScanReport {
    /// Returns up to `limit` files across production and test scopes sorted by descending
    /// wrong-direction count (`(rel_path, is_test, wrong_count, layer)`).
    pub fn top_wrong_direction_files(&self, limit: usize) -> Vec<(&str, bool, usize, &str)> {
        let mut items: Vec<(&str, bool, usize, &str)> = self
            .production
            .top_wrong_direction_files(usize::MAX)
            .into_iter()
            .map(|(f, c, l)| (f, false, c, l))
            .chain(self.test.top_wrong_direction_files(usize::MAX).into_iter().map(|(f, c, l)| (f, true, c, l)))
            .collect();
        items.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(b.0)));
        items.truncate(limit);
        items
    }

    /// Formats the full production and test layer matrices plus the top-20 wrong-direction files.
    pub fn format_matrix_report(&self) -> String {
        let mut out = String::new();
        format_scope_matrix(&mut out, "Production", &self.layers, &self.production);
        out.push('\n');
        format_scope_matrix(&mut out, "Test", &self.layers, &self.test);
        out.push_str("\nTop 20 files with most wrong-direction references (combined):\n");
        for (idx, (file, is_test, count, layer)) in self.top_wrong_direction_files(20).into_iter().enumerate() {
            let kind = if is_test { "test" } else { "prod" };
            let _ = writeln!(out, "  {:>2}. {:>4} [{kind}] {file} ({layer})", idx + 1, count);
        }
        for (label, scope) in [("production", &self.production), ("test", &self.test)] {
            let _ = writeln!(out, "\nTop 20 {label} files with most wrong-direction references:");
            for (idx, (file, count, layer)) in scope.top_wrong_direction_files(20).into_iter().enumerate() {
                let _ = writeln!(out, "  {:>2}. {:>4} {file} ({layer})", idx + 1, count);
            }
        }
        out
    }
}

fn format_scope_matrix(out: &mut String, label: &str, layers: &[String], scope: &LayerScopeReport) {
    let rank: HashMap<&str, usize> = layers.iter().enumerate().map(|(i, s)| (s.as_str(), i)).collect();
    let _ = writeln!(
        out,
        "=== {label} Layer Matrix (files={}, cross_layer_refs={}, wrong_direction={}) ===",
        scope.files_scanned, scope.total_cross_layer_refs, scope.wrong_direction_total
    );
    let _ = write!(out, "{:<12}", "from \\ to");
    for layer in layers {
        let short: String = layer.chars().take(6).collect();
        let _ = write!(out, " {:>6}", short);
    }
    let _ = writeln!(out, " | {:>6}", "wrong");
    for from_layer in layers {
        let from_rank = rank.get(from_layer.as_str()).copied().unwrap_or(0);
        let _ = write!(out, "{:<12}", from_layer);
        let mut row_wrong = 0usize;
        for to_layer in layers {
            if from_layer == to_layer {
                let _ = write!(out, " {:>6}", ".");
            } else {
                let count = scope.count_pair(from_layer, to_layer);
                if from_rank < rank.get(to_layer.as_str()).copied().unwrap_or(0) {
                    row_wrong += count;
                }
                let _ = write!(out, " {:>6}", count);
            }
        }
        let _ = writeln!(out, " | {:>6}", row_wrong);
    }
}

/// Returns the default repository path to `crates/eve-testkit/ratchets/layer_ratchet.json`.
pub fn default_ratchet_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("ratchets").join("layer_ratchet.json")
}

/// Returns the default workspace `crates/eve-server/src` directory path.
pub fn default_server_src_dir() -> PathBuf {
    crate::workspace_layout::default_server_src_dir().unwrap_or_else(|e| panic!("{e}"))
}

#[derive(Debug, Default)]
struct ScanIndex {
    known_top_modules: BTreeSet<String>,
    crate_top_modules: BTreeMap<String, BTreeSet<String>>,
    non_service_prod_stems: BTreeSet<String>,
    non_service_test_stems: BTreeSet<String>,
    service_prod_stems: BTreeSet<String>,
    nested_service_prod_stems: BTreeSet<String>,
    service_file_is_test: BTreeMap<String, bool>,
    crate_service_stems: BTreeMap<String, BTreeSet<String>>,
    service_stem_owners: BTreeMap<String, BTreeSet<String>>,
    server_crate_idents: BTreeMap<String, String>,
}

#[derive(Clone, Copy)]
struct ServicePathContext<'a> {
    in_services: bool,
    service_subdir: Option<&'a str>,
    is_nested_mod: bool,
    is_crate_root: bool,
}

impl<'a> ServicePathContext<'a> {
    fn from_rel_in_src(rel_in_src: &'a str) -> Self {
        if let Some(rest) = rel_in_src.strip_prefix("services/") {
            let (service_subdir, is_nested_mod) = match rest.rsplit_once('/') {
                Some((dir, file)) => (Some(dir), file == "mod.rs"),
                None => (None, false),
            };
            return Self { in_services: true, service_subdir, is_nested_mod, is_crate_root: false };
        }
        Self {
            in_services: false,
            service_subdir: None,
            is_nested_mod: false,
            is_crate_root: rel_in_src == "lib.rs",
        }
    }
}

struct FileScanOutcome {
    emit_key: String,
    is_test: bool,
    from_layer: String,
    from_rank: usize,
    targets: Vec<(String, usize)>,
}

impl LayerRatchet {
    /// Loads and validates `layer_ratchet.json` from its default workspace location.
    pub fn load_default() -> Result<Self, String> {
        Self::load_from_path(&default_ratchet_path())
    }

    /// Loads and validates a `layer_ratchet.json` file from `path`.
    pub fn load_from_path(path: &Path) -> Result<Self, String> {
        let raw = std::fs::read_to_string(path)
            .map_err(|err| format!("Failed to read layer ratchet '{}': {err}", path.display()))?;
        let ratchet: Self = serde_json::from_str(&raw)
            .map_err(|err| format!("Failed to parse layer ratchet '{}': {err}", path.display()))?;
        ratchet.validate_schema()?;
        Ok(ratchet)
    }

    /// Validates schema version, unique layer ordering, mapping target layers, and budget keys.
    pub fn validate_schema(&self) -> Result<(), String> {
        if self.version != 1 {
            return Err(format!("layer_ratchet.json unsupported version {} (expected 1)", self.version));
        }
        if self.layers.is_empty() {
            return Err("layer_ratchet.json `layers` must not be empty".to_string());
        }
        let mut rank_map = HashMap::with_capacity(self.layers.len());
        for (idx, layer) in self.layers.iter().enumerate() {
            if layer.trim().is_empty() {
                return Err("layer_ratchet.json contains an empty layer name".to_string());
            }
            if rank_map.insert(layer.as_str(), idx).is_some() {
                return Err(format!("layer_ratchet.json duplicate layer '{layer}'"));
            }
        }
        if !rank_map.contains_key(self.service_default.as_str()) {
            return Err(format!("layer_ratchet.json unknown `service_default` '{}'", self.service_default));
        }
        for (sec, map) in [("top_level", &self.top_level), ("service_exact", &self.service_exact), ("service_prefix", &self.service_prefix)] {
            for (module, layer) in map {
                if !rank_map.contains_key(layer.as_str()) {
                    return Err(format!("layer_ratchet.json `{sec}` '{module}' -> unknown layer '{layer}'"));
                }
            }
        }
        if self.service_aliases.iter().any(|(a, t)| a.trim().is_empty() || t.trim().is_empty()) {
            return Err("layer_ratchet.json `service_aliases` must be non-empty".to_string());
        }
        validate_budget_map("budgets.production", &self.budgets.production, &rank_map)?;
        validate_budget_map("budgets.test", &self.budgets.test, &rank_map)
    }

    /// Scans all server-family crate `src/` directories in the live workspace without enforcing budgets.
    pub fn scan_default(&self) -> Result<LayerScanReport, String> {
        self.scan_workspace(&default_workspace_root())
    }

    /// Scans all server-family crate `src/` directories under `workspace_root` without enforcing budgets.
    pub fn scan_workspace(&self, workspace_root: &Path) -> Result<LayerScanReport, String> {
        let roots = server_source_roots(workspace_root)?;
        self.scan_roots(&roots)
    }

    /// Scans every `.rs` file under `server_src_dir` and returns separate production and test
    /// dependency matrices, wrong-direction totals, and per-file counts.
    pub fn scan(&self, server_src_dir: &Path) -> Result<LayerScanReport, String> {
        let single = CrateSourceRoot {
            crate_name: crate::workspace_layout::PRIMARY_SERVER_CRATE.to_string(),
            crate_dir: server_src_dir.parent().unwrap_or(server_src_dir).to_path_buf(),
            src_dir: server_src_dir.to_path_buf(),
        };
        self.scan_roots(&[single])
    }

    fn scan_roots(&self, roots: &[CrateSourceRoot]) -> Result<LayerScanReport, String> {
        self.validate_schema()?;

        struct FileWorkEntry {
            crate_name: String,
            emit_key: String,
            rel_in_src: String,
            raw: String,
            is_test: bool,
        }

        let mut index = ScanIndex::default();
        for top in self.top_level.keys().filter(|k| !k.contains('/')) {
            index.known_top_modules.insert(top.clone());
        }

        let mut file_entries = Vec::new();
        for root in roots {
            index
                .server_crate_idents
                .insert(root.crate_name.replace('-', "_"), root.crate_name.clone());

            let mut files = Vec::new();
            collect_rs_files_recursive(&root.src_dir, &root.src_dir, &mut files)?;
            files.sort_by(|a, b| a.0.cmp(&b.0));

            let mut raw_by_rel = BTreeMap::<String, String>::new();
            let mut cfg_test_targets = BTreeSet::<String>::new();
            for (rel_unix, path) in &files {
                let raw = std::fs::read_to_string(path)
                    .map_err(|err| format!("Failed to read '{}': {err}", path.display()))?;
                collect_cfg_test_module_targets(rel_unix, &raw, &mut cfg_test_targets);
                raw_by_rel.insert(rel_unix.clone(), raw);
            }

            for (rel_unix, raw) in raw_by_rel {
                let is_test = is_test_only_file(&rel_unix, &cfg_test_targets);
                if let Some(stem) = direct_service_file_stem(&rel_unix) {
                    index.service_file_is_test.insert(stem.to_string(), is_test);
                    index
                        .crate_service_stems
                        .entry(root.crate_name.clone())
                        .or_default()
                        .insert(stem.to_string());
                    index
                        .service_stem_owners
                        .entry(stem.to_string())
                        .or_default()
                        .insert(root.crate_name.clone());
                    if !is_test {
                        index.service_prod_stems.insert(stem.to_string());
                    }
                } else if let Some(nested) = nested_service_file_stem(&rel_unix) {
                    index.service_file_is_test.insert(nested.to_string(), is_test);
                    index
                        .crate_service_stems
                        .entry(root.crate_name.clone())
                        .or_default()
                        .insert(nested.to_string());
                    index
                        .service_stem_owners
                        .entry(nested.to_string())
                        .or_default()
                        .insert(root.crate_name.clone());
                    if !is_test {
                        index.nested_service_prod_stems.insert(nested.to_string());
                    }
                } else if !rel_unix.starts_with("services/") {
                    if let Some(slash) = rel_unix.find('/') {
                        let top = &rel_unix[..slash];
                        index
                            .crate_top_modules
                            .entry(root.crate_name.clone())
                            .or_default()
                            .insert(top.to_string());
                        if root.is_primary_server() {
                            index.known_top_modules.insert(top.to_string());
                        }
                    } else if let Some(stem) = rel_unix.strip_suffix(".rs") {
                        if !matches!(stem, "lib" | "main") {
                            index
                                .crate_top_modules
                                .entry(root.crate_name.clone())
                                .or_default()
                                .insert(stem.to_string());
                        }
                        if root.is_primary_server() {
                            index.known_top_modules.insert(stem.to_string());
                            if is_test {
                                index.non_service_test_stems.insert(stem.to_string());
                            } else {
                                index.non_service_prod_stems.insert(stem.to_string());
                            }
                        }
                    }
                }
                let emit_key = root.ratchet_key_for_src_rel(&rel_unix);
                file_entries.push(FileWorkEntry {
                    crate_name: root.crate_name.clone(),
                    emit_key,
                    rel_in_src: rel_unix,
                    raw,
                    is_test,
                });
            }
        }

        let rank_map: HashMap<&str, usize> =
            self.layers.iter().enumerate().map(|(i, s)| (s.as_str(), i)).collect();
        let workers = if file_entries.len() >= 16 {
            std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(1, 4)
        } else {
            1
        };
        let chunk_size = file_entries.len().div_ceil(workers).max(1);
        let outcomes: Vec<Result<FileScanOutcome, String>> = std::thread::scope(|scope| {
            let handles: Vec<_> = file_entries
                .chunks(chunk_size)
                .map(|chunk| {
                    let (idx_ref, rank_ref) = (&index, &rank_map);
                    scope.spawn(move || {
                        chunk
                            .iter()
                            .map(|entry| {
                                self.scan_single_file(
                                    &entry.crate_name,
                                    &entry.emit_key,
                                    &entry.rel_in_src,
                                    &entry.raw,
                                    entry.is_test,
                                    idx_ref,
                                    rank_ref,
                                )
                            })
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            handles.into_iter().flat_map(|h| h.join().expect("layer_ratchet worker panicked")).collect()
        });

        let mut errors = Vec::new();
        let mut report = LayerScanReport {
            layers: self.layers.clone(),
            production: new_scope_report(&self.layers),
            test: new_scope_report(&self.layers),
        };
        for outcome_res in outcomes {
            let out = match outcome_res {
                Ok(out) => out,
                Err(err) => {
                    errors.push(err);
                    continue;
                }
            };
            let scope = if out.is_test { &mut report.test } else { &mut report.production };
            scope.files_scanned += 1;
            scope.file_layers.insert(out.emit_key.clone(), out.from_layer.clone());
            let (mut file_total, mut file_wrong) = (0usize, 0usize);
            for (to_layer, to_rank) in out.targets {
                if to_layer == out.from_layer {
                    continue;
                }
                file_total += 1;
                scope.total_cross_layer_refs += 1;
                *scope.pair_counts.entry((out.from_layer.clone(), to_layer)).or_insert(0) += 1;
                if out.from_rank < to_rank {
                    file_wrong += 1;
                    scope.wrong_direction_total += 1;
                }
            }
            if file_total > 0 {
                scope.per_file_total.insert(out.emit_key.clone(), file_total);
            }
            if file_wrong > 0 {
                scope.per_file_wrong_direction.insert(out.emit_key, file_wrong);
            }
        }
        if !errors.is_empty() {
            return Err(format!(
                "Unclassified top-level module(s) under server source root(s) (#1679 §8.6):\n  - {}",
                errors.join("\n  - ")
            ));
        }
        Ok(report)
    }

    /// Scans all server-family crates in the live workspace and verifies the ratchet
    /// (enforcing budgets only when `self.enforce`).
    pub fn verify_default(&self) -> Result<LayerScanReport, String> {
        self.verify_workspace(&default_workspace_root())
    }

    /// Scans all server-family crate `src/` trees under `workspace_root` and verifies schema
    /// invariants and (when `self.enforce`) shrink-only budgets.
    pub fn verify_workspace(&self, workspace_root: &Path) -> Result<LayerScanReport, String> {
        let report = self.scan_workspace(workspace_root)?;
        self.assert_ratchet(&report)?;
        Ok(report)
    }

    /// Scans `server_src_dir` and verifies schema invariants and (when `self.enforce`) shrink-only budgets.
    pub fn verify_dir(&self, server_src_dir: &Path) -> Result<LayerScanReport, String> {
        let report = self.scan(server_src_dir)?;
        self.assert_ratchet(&report)?;
        Ok(report)
    }

    /// Verifies a previously produced [`LayerScanReport`] against this ratchet configuration.
    pub fn assert_ratchet(&self, report: &LayerScanReport) -> Result<(), String> {
        self.validate_schema()?;
        let valid_layers: BTreeSet<&str> = self.layers.iter().map(String::as_str).collect();
        for (scope_name, scope) in [("production", &report.production), ("test", &report.test)] {
            for (file, layer) in &scope.file_layers {
                if !valid_layers.contains(layer.as_str()) {
                    return Err(format!("{scope_name} file '{file}' resolved to unknown layer '{layer}'"));
                }
            }
        }
        if !self.enforce {
            return Ok(());
        }
        let mut violations = Vec::new();
        for (scope_name, scope, budgets) in [
            ("production", &report.production, &self.budgets.production),
            ("test", &report.test, &self.budgets.test),
        ] {
            for (from_idx, from_layer) in self.layers.iter().enumerate() {
                for to_layer in &self.layers[from_idx + 1..] {
                    let observed = scope.count_pair(from_layer, to_layer);
                    let key = format!("{from_layer}->{to_layer}");
                    let allowed = budgets.get(&key).copied().unwrap_or(0);
                    if observed > allowed {
                        violations.push(format!("{scope_name} {key}: observed {observed} > budget {allowed}"));
                    }
                }
            }
        }
        if violations.is_empty() {
            Ok(())
        } else {
            Err(format!("Layer ratchet regressed above wrong-direction budgets (#1679):\n  - {}", violations.join("\n  - ")))
        }
    }

    fn scan_single_file(
        &self,
        crate_name: &str,
        emit_key: &str,
        rel_in_src: &str,
        raw: &str,
        is_test: bool,
        index: &ScanIndex,
        rank_map: &HashMap<&str, usize>,
    ) -> Result<FileScanOutcome, String> {
        let from_layer = self.resolve_crate_file_layer(crate_name, emit_key, rel_in_src, is_test, index)?;
        let from_rank = rank_map.get(from_layer.as_str()).copied().unwrap_or(0);
        let cleaned = if is_test { strip_rust_comments_and_literals(raw) } else { clean_non_test_source(raw) };
        let tokens = tokenize_rust(&cleaned);
        let mut targets = Vec::new();
        let path_ctx = ServicePathContext::from_rel_in_src(rel_in_src);
        self.scan_tokens(&tokens, crate_name, emit_key, path_ctx, index, |target_layer| {
            let target_rank = rank_map.get(target_layer.as_str()).copied().unwrap_or(0);
            targets.push((target_layer, target_rank));
        })?;
        Ok(FileScanOutcome { emit_key: emit_key.to_string(), is_test, from_layer, from_rank, targets })
    }

    fn resolve_crate_fallback_layer(&self, crate_name: &str) -> Option<String> {
        if crate_name == "eve-server-bin" {
            return self.top_level.get("main").cloned();
        }
        let suffix = crate_name
            .strip_prefix("eve-server-")
            .or_else(|| crate_name.strip_prefix("eve-"))?;
        let mod_name = suffix.replace('-', "_");
        if let Some(layer) = self.top_level.get(&mod_name).or_else(|| self.top_level.get(suffix)) {
            return Some(layer.clone());
        }
        if let Some(layer) = self.layers.iter().find(|l| *l == suffix || *l == &mod_name) {
            return Some(layer.clone());
        }
        None
    }

    fn resolve_crate_file_layer(
        &self,
        crate_name: &str,
        emit_key: &str,
        rel_in_src: &str,
        is_test: bool,
        index: &ScanIndex,
    ) -> Result<String, String> {
        // For non-primary split crates that map to a crate-level layer (e.g. `eve-esi`,
        // `eve-server-economy`), only per-service submodules under `services/` (excluding
        // `services/mod.rs`) consult `service_*`; non-service files (e.g. `eve-esi/src/router.rs`)
        // classify under that split crate's own layer first so names never collide with `eve-server`'s
        // `top_level` map.
        let crate_fallback = if crate_name != crate::workspace_layout::PRIMARY_SERVER_CRATE {
            self.resolve_crate_fallback_layer(crate_name)
        } else {
            None
        };
        if let Some(ref fallback) = crate_fallback {
            let is_service_submodule = rel_in_src.starts_with("services/")
                && rel_in_src != "services/mod.rs"
                && !rel_in_src.starts_with("services/mod_")
                && rel_in_src != "services/descriptors.rs"
                && rel_in_src != "services/descriptors/mod.rs";
            if !is_service_submodule {
                return Ok(fallback.clone());
            }
        }
        match self.resolve_file_layer_with_fallback(
            rel_in_src,
            is_test,
            crate_fallback.as_deref(),
            index,
        ) {
            Ok(layer) => Ok(layer),
            Err(err) => {
                if let Some(fallback) = crate_fallback {
                    return Ok(fallback);
                }
                if crate_name != crate::workspace_layout::PRIMARY_SERVER_CRATE {
                    return Err(format!("{err} (file '{emit_key}')"));
                }
                Err(err)
            }
        }
    }

    fn services_mod_layer_for_crate(&self, crate_name: &str) -> Result<String, String> {
        if crate_name != crate::workspace_layout::PRIMARY_SERVER_CRATE {
            if let Some(layer) = self.resolve_crate_fallback_layer(crate_name) {
                return Ok(layer);
            }
        }
        self.services_mod_layer()
    }

    fn services_mod_layer(&self) -> Result<String, String> {
        self.top_level
            .get("services/mod.rs")
            .cloned()
            .ok_or_else(|| {
                "layer_ratchet.json `top_level` is missing required 'services/mod.rs' classification".to_string()
            })
    }

    fn resolve_root_stem_layer(&self, raw_stem: &str, is_test: bool, index: &ScanIndex) -> Option<String> {
        let effective_stem = if is_test {
            let cands = self
                .top_level
                .keys()
                .filter(|k| !k.contains('/'))
                .map(String::as_str)
                .chain(index.non_service_prod_stems.iter().map(String::as_str));
            longest_stem_prefix_match(raw_stem, cands).unwrap_or(raw_stem)
        } else {
            raw_stem
        };
        self.top_level.get(effective_stem).cloned()
    }

    fn resolve_file_layer_with_fallback(
        &self,
        rel_unix: &str,
        is_test: bool,
        split_crate_fallback: Option<&str>,
        index: &ScanIndex,
    ) -> Result<String, String> {
        if rel_unix == "services/mod.rs" {
            return split_crate_fallback
                .map(str::to_string)
                .map_or_else(|| self.services_mod_layer(), Ok);
        }
        if let Some(rest) = rel_unix.strip_prefix("services/") {
            let rest_no_ext = rest.strip_suffix(".rs").unwrap_or(rest);
            if rest_no_ext.contains('/') {
                if let Some(layer) = self.resolve_nested_service_layer(rest_no_ext, is_test, index) {
                    return Ok(layer);
                }
            }
            let stem_part = rest.split('/').next().unwrap_or(rest);
            let stem = stem_part.strip_suffix(".rs").unwrap_or(stem_part);
            return Ok(self.resolve_service_stem_layer_with_fallback(
                stem,
                is_test,
                split_crate_fallback,
                index,
            ));
        }
        if let Some(slash) = rel_unix.find('/') {
            let top_mod = &rel_unix[..slash];
            return self.top_level.get(top_mod).cloned().ok_or_else(|| {
                format!(
                    "Unclassified top-level module directory '{top_mod}' (file '{rel_unix}'): add '{top_mod}' to layer_ratchet.json `top_level`"
                )
            });
        }
        let raw_stem = rel_unix.strip_suffix(".rs").unwrap_or(rel_unix);
        self.resolve_root_stem_layer(raw_stem, is_test, index).ok_or_else(|| {
            format!(
                "Unclassified top-level module/file '{rel_unix}' (stem '{raw_stem}'): add it to layer_ratchet.json `top_level`"
            )
        })
    }

    fn resolve_service_stem_layer_with_fallback(
        &self,
        stem: &str,
        is_test: bool,
        split_crate_fallback: Option<&str>,
        index: &ScanIndex,
    ) -> String {
        let effective_stem = if is_test {
            let cands = index
                .service_prod_stems
                .iter()
                .map(String::as_str)
                .chain(self.service_exact.keys().map(String::as_str));
            longest_stem_prefix_match(stem, cands).unwrap_or(stem)
        } else {
            stem
        };
        if let Some(layer) = self.service_exact.get(effective_stem) {
            if split_crate_fallback.is_none() || effective_stem != "descriptors" {
                return layer.clone();
            }
        }
        let first_word = effective_stem.split('_').next().unwrap_or(effective_stem);
        self.service_prefix
            .get(first_word)
            .cloned()
            .or_else(|| split_crate_fallback.map(str::to_string))
            .unwrap_or_else(|| self.service_default.clone())
    }

    fn resolve_nested_service_layer(&self, nested: &str, is_test: bool, index: &ScanIndex) -> Option<String> {
        let effective = if is_test {
            let cands = index
                .nested_service_prod_stems
                .iter()
                .map(String::as_str)
                .chain(self.service_exact.keys().filter(|k| k.contains('/')).map(String::as_str));
            longest_stem_prefix_match(nested, cands).unwrap_or(nested)
        } else {
            nested
        };
        self.service_exact.get(effective).cloned()
    }

    fn resolve_nested_segments_in_dir(
        &self,
        dir: &str,
        segments: &[&str],
        index: &ScanIndex,
    ) -> Option<String> {
        let first = *segments.first()?;
        let mapped = self.service_aliases.get(first).map(String::as_str).unwrap_or(first);
        let nested = format!("{dir}/{mapped}");
        let &is_target_test = index.service_file_is_test.get(nested.as_str())?;
        self.resolve_nested_service_layer(&nested, is_target_test, index)
    }

    fn layer_rank(&self, layer: &str) -> usize {
        self.layers
            .iter()
            .position(|l| l == layer)
            .unwrap_or(0)
    }

    fn resolve_service_owner_fallback(
        &self,
        stem: &str,
        owner_crate: Option<&str>,
        index: &ScanIndex,
    ) -> Option<String> {
        if let Some(c) = owner_crate {
            if index
                .crate_service_stems
                .get(c)
                .is_some_and(|stems| stems.contains(stem))
            {
                return (c != crate::workspace_layout::PRIMARY_SERVER_CRATE)
                    .then(|| self.resolve_crate_fallback_layer(c))
                    .flatten();
            }
        }
        if let Some(owners) = index.service_stem_owners.get(stem) {
            if owners.contains(crate::workspace_layout::PRIMARY_SERVER_CRATE) {
                return None;
            }
            // Conservatively pick the highest-ranked owning split-crate layer so multi-crate
            // unclassified stem collisions cannot mask upward dependency violations.
            return owners
                .iter()
                .filter_map(|c| self.resolve_crate_fallback_layer(c))
                .max_by_key(|layer| self.layer_rank(layer));
        }
        owner_crate
            .filter(|c| *c != crate::workspace_layout::PRIMARY_SERVER_CRATE)
            .and_then(|c| self.resolve_crate_fallback_layer(c))
    }

    fn resolve_service_segments_for_crate(
        &self,
        segments: &[&str],
        owner_crate: Option<&str>,
        index: &ScanIndex,
    ) -> Option<String> {
        let mut last_layer = None;
        let mut prefix_segments: Vec<&str> = Vec::new();
        for &seg in segments {
            if seg == "super" || seg == "self" {
                prefix_segments.clear();
                last_layer = None;
                continue;
            }
            let mapped = self.service_aliases.get(seg).map(String::as_str).unwrap_or(seg);
            prefix_segments.push(mapped);
            if prefix_segments.len() >= 2 {
                let nested = prefix_segments.join("/");
                if let Some(&is_target_test) = index.service_file_is_test.get(nested.as_str()) {
                    if let Some(layer) = self.resolve_nested_service_layer(&nested, is_target_test, index) {
                        last_layer = Some(layer);
                        continue;
                    }
                    if let Some(fallback) =
                        self.resolve_service_owner_fallback(&nested, owner_crate, index)
                    {
                        last_layer = Some(fallback);
                        continue;
                    }
                }
            }
            if let Some(&is_target_test) = index.service_file_is_test.get(mapped) {
                let fallback = self.resolve_service_owner_fallback(mapped, owner_crate, index);
                last_layer = Some(self.resolve_service_stem_layer_with_fallback(
                    mapped,
                    is_target_test,
                    fallback.as_deref(),
                    index,
                ));
            }
        }
        last_layer
    }

    fn resolve_top_level_ref(&self, rel_unix: &str, name: &str, index: &ScanIndex) -> Result<Option<String>, String> {
        if let Some(layer) = self.top_level.get(name) {
            return Ok(Some(layer.clone()));
        }
        if index.non_service_test_stems.contains(name) {
            if let Some(layer) = self.resolve_root_stem_layer(name, true, index) {
                return Ok(Some(layer));
            }
        }
        if index.known_top_modules.contains(name) {
            return Err(format!(
                "Unclassified top-level module '{name}' referenced in '{rel_unix}': add '{name}' to layer_ratchet.json `top_level`"
            ));
        }
        Ok(None)
    }

    fn resolve_path(
        &self,
        from_crate: &str,
        rel_unix: &str,
        segments: &[&str],
        path_ctx: ServicePathContext<'_>,
        in_use: bool,
        index: &ScanIndex,
    ) -> Result<Option<String>, String> {
        let Some(&first) = segments.first() else {
            return Ok(None);
        };
        if first == "crate" || first == "eve_server" {
            let Some(&top) = segments.get(1) else {
                return Ok(None);
            };
            let ref_crate = if first == "eve_server" {
                crate::workspace_layout::PRIMARY_SERVER_CRATE
            } else {
                from_crate
            };
            if top == "services" {
                if segments.len() == 2 {
                    return if in_use {
                        self.services_mod_layer_for_crate(ref_crate).map(Some)
                    } else {
                        Ok(None)
                    };
                }
                return match self.resolve_service_segments_for_crate(
                    &segments[2..],
                    Some(ref_crate),
                    index,
                ) {
                    Some(layer) => Ok(Some(layer)),
                    None => self.services_mod_layer_for_crate(ref_crate).map(Some),
                };
            }
            if ref_crate != crate::workspace_layout::PRIMARY_SERVER_CRATE {
                let owned_by_crate = index
                    .crate_top_modules
                    .get(ref_crate)
                    .is_some_and(|mods| mods.contains(top));
                if !owned_by_crate {
                    if let Some(layer) = self.top_level.get(top) {
                        return Ok(Some(layer.clone()));
                    }
                }
                if let Some(layer) = self.resolve_crate_fallback_layer(ref_crate) {
                    return Ok(Some(layer));
                }
            }
            return self.resolve_top_level_ref(rel_unix, top, index);
        }
        if let Some(target_crate) = index.server_crate_idents.get(first) {
            if let Some(&top) = segments.get(1) {
                if top == "services" {
                    if segments.len() == 2 {
                        return if in_use {
                            self.services_mod_layer_for_crate(target_crate).map(Some)
                        } else {
                            Ok(None)
                        };
                    }
                    return match self.resolve_service_segments_for_crate(
                        &segments[2..],
                        Some(target_crate),
                        index,
                    ) {
                        Some(layer) => Ok(Some(layer)),
                        None => self.services_mod_layer_for_crate(target_crate).map(Some),
                    };
                }
                if target_crate != crate::workspace_layout::PRIMARY_SERVER_CRATE {
                    if let Some(layer) = self.resolve_crate_fallback_layer(target_crate) {
                        return Ok(Some(layer));
                    }
                }
                if let Some(layer) = self.resolve_top_level_ref(rel_unix, top, index)? {
                    return Ok(Some(layer));
                }
            }
            return Ok(self.resolve_crate_fallback_layer(target_crate));
        }
        if first == "services" && segments.len() >= 2 {
            return match self.resolve_service_segments_for_crate(
                &segments[1..],
                Some(from_crate),
                index,
            ) {
                Some(layer) => Ok(Some(layer)),
                None => self.services_mod_layer_for_crate(from_crate).map(Some),
            };
        }
        if path_ctx.is_crate_root && first != "services" && (segments.len() >= 2 || in_use) {
            let has_split_crate_layer = from_crate != crate::workspace_layout::PRIMARY_SERVER_CRATE
                && self.resolve_crate_fallback_layer(from_crate).is_some();
            if !has_split_crate_layer {
                if let Some(layer) = self.resolve_top_level_ref(rel_unix, first, index)? {
                    return Ok(Some(layer));
                }
            }
        }
        if path_ctx.in_services {
            if first == "super" || first == "self" {
                if segments.len() < 2 {
                    return Ok(None);
                }
                if let Some(dir) = path_ctx.service_subdir {
                    let try_in_dir = (first == "self" && path_ctx.is_nested_mod)
                        || (first == "super"
                            && !path_ctx.is_nested_mod
                            && segments[1] != "super"
                            && segments[1] != "self");
                    if try_in_dir {
                        if let Some(layer) =
                            self.resolve_nested_segments_in_dir(dir, &segments[1..], index)
                        {
                            return Ok(Some(layer));
                        }
                    }
                }
                return Ok(self.resolve_service_segments_for_crate(
                    &segments[1..],
                    Some(from_crate),
                    index,
                ));
            }
            if path_ctx.is_nested_mod && (segments.len() >= 2 || in_use) {
                if let Some(dir) = path_ctx.service_subdir {
                    if let Some(layer) = self.resolve_nested_segments_in_dir(dir, segments, index) {
                        return Ok(Some(layer));
                    }
                }
            }
            let mapped = self.service_aliases.get(first).map(String::as_str).unwrap_or(first);
            if index.service_file_is_test.contains_key(mapped) && (segments.len() >= 2 || in_use) {
                return Ok(self.resolve_service_segments_for_crate(
                    segments,
                    Some(from_crate),
                    index,
                ));
            }
        }
        Ok(None)
    }

    fn scan_tokens<'a, F>(
        &self,
        tokens: &[Token<'a>],
        from_crate: &str,
        rel_unix: &str,
        path_ctx: ServicePathContext<'_>,
        index: &ScanIndex,
        mut on_ref: F,
    ) -> Result<(), String>
    where
        F: FnMut(String),
    {
        let mut i = 0usize;
        while i < tokens.len() {
            if let Token::Ident { name, is_raw } = tokens[i] {
                let prev_sep = i > 0 && matches!(tokens[i - 1], Token::ColonColon | Token::Dot);
                if !prev_sep && !is_raw && name == "use" {
                    let j = i + 1 + usize::from(tokens.get(i + 1) == Some(&Token::ColonColon));
                    let (mut prefix, mut leaves) = (Vec::new(), Vec::new());
                    if let Some(end_pos) = parse_use_tree(tokens, j, &mut prefix, &mut leaves, 0) {
                        if tokens.get(end_pos) == Some(&Token::Semi) {
                            for leaf in leaves {
                                if let Some(layer) = self.resolve_path(
                                    from_crate,
                                    rel_unix,
                                    &leaf,
                                    path_ctx,
                                    true,
                                    index,
                                )? {
                                    on_ref(layer);
                                }
                            }
                            i = end_pos + 1;
                            continue;
                        }
                    }
                }
                if !prev_sep {
                    let mut segs = vec![name];
                    let mut j = i + 1;
                    while j + 1 < tokens.len() && tokens[j] == Token::ColonColon {
                        if let Token::Ident { name: next_name, .. } = tokens[j + 1] {
                            segs.push(next_name);
                            j += 2;
                        } else {
                            break;
                        }
                    }
                    if segs.len() >= 2 {
                        if let Some(layer) = self.resolve_path(
                            from_crate,
                            rel_unix,
                            &segs,
                            path_ctx,
                            false,
                            index,
                        )? {
                            on_ref(layer);
                        }
                        i = j;
                        continue;
                    }
                }
            }
            i += 1;
        }
        Ok(())
    }
}

fn new_scope_report(layers: &[String]) -> LayerScopeReport {
    let mut pair_counts = BTreeMap::new();
    for from_layer in layers {
        for to_layer in layers {
            pair_counts.insert((from_layer.clone(), to_layer.clone()), 0);
        }
    }
    LayerScopeReport { pair_counts, ..LayerScopeReport::default() }
}

fn validate_budget_map(label: &str, budgets: &BTreeMap<String, usize>, rank_map: &HashMap<&str, usize>) -> Result<(), String> {
    for key in budgets.keys() {
        let Some((from, to)) = key.split_once("->") else {
            return Err(format!("layer_ratchet.json `{label}` key '{key}' must use '<from>-><to>'"));
        };
        let Some(&fr) = rank_map.get(from) else {
            return Err(format!("layer_ratchet.json `{label}` unknown source '{from}' in '{key}'"));
        };
        let Some(&tr) = rank_map.get(to) else {
            return Err(format!("layer_ratchet.json `{label}` unknown target '{to}' in '{key}'"));
        };
        if fr >= tr {
            return Err(format!("layer_ratchet.json `{label}` key '{key}' is not wrong-direction ({fr} >= {tr})"));
        }
    }
    Ok(())
}

fn longest_stem_prefix_match<'a, I>(stem: &str, candidates: I) -> Option<&'a str>
where
    I: IntoIterator<Item = &'a str>,
{
    let mut best: Option<&'a str> = None;
    for cand in candidates {
        let matches = stem == cand || stem.strip_prefix(cand).is_some_and(|rest| rest.starts_with('_'));
        if matches && best.map_or(true, |prev| cand.len() > prev.len()) {
            best = Some(cand);
        }
    }
    best
}

fn direct_service_file_stem(rel_unix: &str) -> Option<&str> {
    let rest = rel_unix.strip_prefix("services/")?;
    if let Some(stem) = rest.strip_suffix("/mod.rs") {
        return (!stem.is_empty() && !stem.contains('/')).then_some(stem);
    }
    (!rest.contains('/') && rest != "mod.rs").then(|| rest.strip_suffix(".rs")).flatten()
}

fn nested_service_file_stem(rel_unix: &str) -> Option<&str> {
    let rest = rel_unix.strip_prefix("services/")?;
    let rest_no_ext = rest.strip_suffix(".rs")?;
    (rest_no_ext.contains('/') && !rest_no_ext.ends_with("/mod")).then_some(rest_no_ext)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Token<'a> {
    Ident { name: &'a str, is_raw: bool },
    ColonColon,
    LBrace,
    RBrace,
    Comma,
    Semi,
    Star,
    Dot,
    Other,
}

fn tokenize_rust(src: &str) -> Vec<Token<'_>> {
    let bytes = src.as_bytes();
    let (n, mut tokens, mut i) = (bytes.len(), Vec::new(), 0usize);
    while i < n {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b == b':' && bytes.get(i + 1) == Some(&b':') {
            tokens.push(Token::ColonColon);
            i += 2;
            continue;
        }
        if b == b'r'
            && bytes.get(i + 1) == Some(&b'#')
            && bytes.get(i + 2).is_some_and(|&c| c.is_ascii_alphabetic() || c == b'_')
            && (i == 0 || !is_ident_byte(bytes[i - 1]))
        {
            let mut end = i + 3;
            while end < n && is_ident_byte(bytes[end]) {
                end += 1;
            }
            tokens.push(Token::Ident { name: &src[i + 2..end], is_raw: true });
            i = end;
            continue;
        }
        if b.is_ascii_alphabetic() || b == b'_' {
            let mut end = i + 1;
            while end < n && is_ident_byte(bytes[end]) {
                end += 1;
            }
            tokens.push(Token::Ident { name: &src[i..end], is_raw: false });
            i = end;
            continue;
        }
        tokens.push(match b {
            b'{' => Token::LBrace,
            b'}' => Token::RBrace,
            b',' => Token::Comma,
            b';' => Token::Semi,
            b'*' => Token::Star,
            b'.' => Token::Dot,
            _ => Token::Other,
        });
        i += 1;
    }
    tokens
}

fn parse_use_tree<'a>(
    tokens: &[Token<'a>],
    mut pos: usize,
    prefix: &mut Vec<&'a str>,
    leaves: &mut Vec<Vec<&'a str>>,
    depth: usize,
) -> Option<usize> {
    if depth > 64 || pos >= tokens.len() {
        return None;
    }
    match tokens[pos] {
        Token::LBrace => {
            pos += 1;
            while pos < tokens.len() && tokens[pos] != Token::RBrace {
                if tokens[pos] == Token::Comma {
                    pos += 1;
                    continue;
                }
                pos = parse_use_tree(tokens, pos, prefix, leaves, depth + 1)?;
                if pos < tokens.len() && tokens[pos] == Token::Comma {
                    pos += 1;
                } else if pos < tokens.len() && tokens[pos] != Token::RBrace {
                    return None;
                }
            }
            (tokens.get(pos) == Some(&Token::RBrace)).then_some(pos + 1)
        }
        Token::Star => {
            let mut leaf = prefix.clone();
            leaf.push("*");
            leaves.push(leaf);
            Some(pos + 1)
        }
        Token::Ident { name, is_raw } => {
            pos += 1;
            if tokens.get(pos) == Some(&Token::ColonColon) {
                prefix.push(name);
                let next_pos = parse_use_tree(tokens, pos + 1, prefix, leaves, depth + 1);
                prefix.pop();
                return next_pos;
            }
            if matches!(tokens.get(pos), Some(Token::Ident { name: "as", is_raw: false })) {
                if !matches!(tokens.get(pos + 1), Some(Token::Ident { .. })) {
                    return None;
                }
                pos += 2;
            }
            if name == "self" && !is_raw {
                if !prefix.is_empty() {
                    leaves.push(prefix.clone());
                }
            } else {
                let mut leaf = prefix.clone();
                leaf.push(name);
                leaves.push(leaf);
            }
            Some(pos)
        }
        _ => None,
    }
}

fn is_test_only_file(rel_unix: &str, cfg_test_targets: &BTreeSet<String>) -> bool {
    let file_name = rel_unix.rsplit('/').next().unwrap_or(rel_unix);
    is_test_only_rel_path(rel_unix)
        || rel_unix.starts_with("test_helpers/")
        || rel_unix.contains("/test_helpers/")
        || file_name.contains("test_helpers")
        || cfg_test_targets.contains(rel_unix)
}

fn skip_ws(bytes: &[u8], mut start: usize) -> usize {
    while start < bytes.len() && bytes[start].is_ascii_whitespace() {
        start += 1;
    }
    start
}

fn starts_with_word(bytes: &[u8], idx: usize, word: &[u8]) -> bool {
    idx + word.len() <= bytes.len()
        && &bytes[idx..idx + word.len()] == word
        && (idx == 0 || !is_ident_byte(bytes[idx - 1]))
        && (idx + word.len() == bytes.len() || !is_ident_byte(bytes[idx + word.len()]))
}

fn collect_cfg_test_module_targets(rel_unix: &str, raw: &str, targets: &mut BTreeSet<String>) {
    if !raw.contains("cfg") || !raw.contains("test") || !raw.contains("mod") {
        return;
    }
    let stripped = strip_rust_comments_and_literals(raw);
    let (raw_bytes, bytes) = (raw.as_bytes(), stripped.as_bytes());
    let mod_base = external_module_base_dir(rel_unix);
    let file_dir = Path::new(rel_unix).parent().map(|p| p.to_string_lossy().replace('\\', "/")).unwrap_or_default();
    let mut i = 0usize;
    while i + 1 < bytes.len() {
        if bytes[i] == b'#' && bytes[i + 1] == b'[' {
            let (has_cfg_test, path_override, after_attrs) = collect_contiguous_outer_attrs(bytes, raw_bytes, i);
            if has_cfg_test {
                if let Some((mod_name, end_pos)) = parse_external_mod_item(bytes, after_attrs) {
                    if let Some(explicit_path) = path_override {
                        targets.insert(join_rel_unix(&file_dir, &explicit_path));
                    } else {
                        targets.insert(join_rel_unix(&mod_base, &format!("{mod_name}.rs")));
                        targets.insert(join_rel_unix(&mod_base, &format!("{mod_name}/mod.rs")));
                    }
                    i = end_pos;
                    continue;
                }
            }
            i = after_attrs;
            continue;
        }
        i += 1;
    }
}

fn collect_contiguous_outer_attrs(clean_bytes: &[u8], raw_bytes: &[u8], mut pos: usize) -> (bool, Option<String>, usize) {
    let (mut has_cfg_test, mut path_override) = (false, None);
    loop {
        pos = skip_ws(clean_bytes, pos);
        if pos + 1 < clean_bytes.len() && clean_bytes[pos] == b'#' && clean_bytes[pos + 1] == b'[' {
            if find_cfg_test_attr_end(clean_bytes, pos).is_some() {
                has_cfg_test = true;
            }
            let attr_end = find_delim_end(clean_bytes, pos + 2, b'[', b']');
            let slice_start = (pos + 2).min(raw_bytes.len());
            let slice_end = attr_end.saturating_sub(1).min(raw_bytes.len()).max(slice_start);
            if let Ok(raw_attr) = std::str::from_utf8(&raw_bytes[slice_start..slice_end]) {
                if let Some(p) = extract_path_attr_value(raw_attr) {
                    path_override = Some(p);
                }
            }
            pos = attr_end;
            continue;
        }
        break;
    }
    (has_cfg_test, path_override, pos)
}

fn find_delim_end(bytes: &[u8], mut pos: usize, open: u8, close: u8) -> usize {
    let mut depth = 1usize;
    while pos < bytes.len() && depth > 0 {
        if bytes[pos] == open { depth += 1; } else if bytes[pos] == close { depth -= 1; }
        pos += 1;
    }
    pos
}

fn parse_external_mod_item(clean_bytes: &[u8], mut pos: usize) -> Option<(String, usize)> {
    pos = skip_ws(clean_bytes, pos);
    if starts_with_word(clean_bytes, pos, b"pub") {
        pos = skip_ws(clean_bytes, pos + 3);
        if clean_bytes.get(pos) == Some(&b'(') {
            pos = find_delim_end(clean_bytes, pos + 1, b'(', b')');
        }
    }
    pos = skip_ws(clean_bytes, pos);
    if !starts_with_word(clean_bytes, pos, b"mod") {
        return None;
    }
    pos = skip_ws(clean_bytes, pos + 3);
    let first = *clean_bytes.get(pos)?;
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return None;
    }
    let name_start = pos;
    pos += 1;
    while pos < clean_bytes.len() && is_ident_byte(clean_bytes[pos]) {
        pos += 1;
    }
    let mod_name = std::str::from_utf8(&clean_bytes[name_start..pos]).ok()?;
    let semi = skip_ws(clean_bytes, pos);
    (clean_bytes.get(semi) == Some(&b';')).then(|| (mod_name.to_string(), semi + 1))
}

fn extract_path_attr_value(raw_attr: &str) -> Option<String> {
    let rest = raw_attr.trim().strip_prefix("path")?;
    if !rest.chars().next().is_some_and(|c| c.is_ascii_whitespace() || c == '=') {
        return None;
    }
    let rhs = rest.trim_start().strip_prefix('=')?.trim();
    rhs.strip_prefix("r\"").and_then(|s| s.strip_suffix('"')).or_else(|| rhs.strip_prefix('"').and_then(|s| s.strip_suffix('"'))).map(str::to_string)
}

fn external_module_base_dir(rel_unix: &str) -> String {
    let path = Path::new(rel_unix);
    let file_name = path.file_name().and_then(|s| s.to_str()).unwrap_or(rel_unix);
    let parent = path.parent().map(|p| p.to_string_lossy().replace('\\', "/")).unwrap_or_default();
    if matches!(file_name, "mod.rs" | "lib.rs" | "main.rs") {
        parent
    } else {
        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
        if parent.is_empty() { stem.to_string() } else { format!("{parent}/{stem}") }
    }
}

fn join_rel_unix(base: &str, sub: &str) -> String {
    let combined = if base.is_empty() { PathBuf::from(sub) } else { PathBuf::from(base).join(sub) };
    let mut parts: Vec<String> = Vec::new();
    for comp in combined.components() {
        match comp {
            Component::Normal(seg) => parts.push(seg.to_string_lossy().to_string()),
            Component::ParentDir => { parts.pop(); }
            Component::CurDir | Component::RootDir | Component::Prefix(_) => {}
        }
    }
    parts.join("/")
}

fn validate_repo_report(ratchet: &LayerRatchet, report: &LayerScanReport) -> Result<(), String> {
    if let Err(err) = ratchet.assert_ratchet(report) {
        return Err(format!("{err}\n\n{}", report.format_matrix_report()));
    }
    if report.production.files_scanned == 0 {
        return Err("layer scanner scanned 0 production files — check scanner roots".to_string());
    }
    if report.test.files_scanned == 0 {
        return Err("layer scanner scanned 0 test files — check scanner roots".to_string());
    }
    if report.production.total_cross_layer_refs == 0 {
        return Err(
            "layer scanner returned 0 production cross-layer refs — check scanner roots"
                .to_string(),
        );
    }
    if report.test.total_cross_layer_refs == 0 {
        return Err(
            "layer scanner returned 0 test cross-layer refs — check scanner roots".to_string(),
        );
    }
    let valid_layers: BTreeSet<&str> = ratchet.layers.iter().map(String::as_str).collect();
    for (scope_name, scope) in [("production", &report.production), ("test", &report.test)] {
        for (file, layer) in &scope.file_layers {
            if !valid_layers.contains(layer.as_str()) {
                return Err(format!("{scope_name} file '{file}' unknown layer '{layer}'"));
            }
        }
    }
    Ok(())
}

/// Loads `layer_ratchet.json`, scans `crates/eve-server/src`, validates schema/layer
/// assignments and (when `enforce == true`) wrong-direction budgets, and returns
/// `(ratchet, report)` (panicking on failure).
pub fn verify_repo_ratchet() -> (LayerRatchet, LayerScanReport) {
    let ratchet = LayerRatchet::load_default().expect("load layer_ratchet.json");
    assert_eq!(ratchet.version, 1);
    let report = ratchet
        .scan_default()
        .expect("scan crates/eve-server/src");
    if let Err(err) = validate_repo_report(&ratchet, &report) {
        panic!("{err}");
    }
    (ratchet, report)
}

/// Loads `layer_ratchet.json` and panics if any top-level module is unclassified or (when
/// `enforce == true`) any wrong-direction budget is exceeded.
pub fn assert_ratchet() {
    let _ = verify_repo_ratchet();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_eve_server_layer_scan_and_ratchet_report() {
        let (ratchet, report) = verify_repo_ratchet();
        assert!(
            ratchet.enforce,
            "Option 2D layer_ratchet.json must enforce wrong-direction budgets (`enforce: true`)"
        );
        assert_eq!(
            ratchet.layers,
            vec!["runtime", "platform", "world-sim", "economy", "social", "esi"]
        );
        println!("{}", report.format_matrix_report());
    }

    #[test]
    fn verify_repo_report_allows_zero_wrong_direction_and_still_rejects_regressions() {
        struct ScratchDir(PathBuf);
        impl Drop for ScratchDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let dir = ScratchDir(std::env::temp_dir().join(format!(
            "evomu_layer_ratchet_zero_wrong_dir_{}",
            std::process::id()
        )));
        let _ = std::fs::remove_dir_all(&dir.0);
        std::fs::create_dir_all(&dir.0).expect("create scratch dir");
        std::fs::write(dir.0.join("lib.rs"), "pub mod router;\npub mod domain;\n").expect("write lib.rs");
        std::fs::write(dir.0.join("router.rs"), "pub fn wake() {}\n").expect("write router.rs");
        std::fs::write(
            dir.0.join("domain.rs"),
            "pub fn init() { crate::router::wake(); }\n",
        )
        .expect("write domain.rs");
        std::fs::write(
            dir.0.join("domain_tests.rs"),
            "#[test]\nfn ok() { crate::router::wake(); }\n",
        )
        .expect("write domain_tests.rs");

        let mut ratchet = LayerRatchet {
            version: 1,
            owning_issue: 1682,
            description: "zero wrong-direction non-vacuity test".to_string(),
            enforce: true,
            layers: vec!["runtime".into(), "platform".into()],
            top_level: BTreeMap::from([
                ("lib".into(), "runtime".into()),
                ("router".into(), "runtime".into()),
                ("domain".into(), "platform".into()),
            ]),
            service_exact: BTreeMap::new(),
            service_prefix: BTreeMap::new(),
            service_default: "platform".to_string(),
            service_aliases: BTreeMap::new(),
            budgets: LayerBudgets {
                production: BTreeMap::from([("runtime->platform".into(), 0)]),
                test: BTreeMap::from([("runtime->platform".into(), 0)]),
            },
        };

        // 1. Both production and test have files_scanned > 0, total_cross_layer_refs > 0,
        //    and wrong_direction_total == 0: repo validation must PASS.
        let clean = ratchet.scan(&dir.0).expect("scan clean zero-wrong-direction tree");
        assert!(clean.production.files_scanned > 0);
        assert!(clean.test.files_scanned > 0);
        assert!(clean.production.total_cross_layer_refs > 0);
        assert!(clean.test.total_cross_layer_refs > 0);
        assert_eq!(clean.production.wrong_direction_total, 0);
        assert_eq!(clean.test.wrong_direction_total, 0);
        validate_repo_report(&ratchet, &clean)
            .expect("zero wrong_direction_total in both prod and test must pass");

        // 2. Real non-vacuity guard must still fail when cross-layer refs or scanned files drop to 0.
        let mut empty_prod_refs = clean.clone();
        empty_prod_refs.production.total_cross_layer_refs = 0;
        let err_prod_refs = validate_repo_report(&ratchet, &empty_prod_refs)
            .expect_err("0 production cross-layer refs must fail non-vacuity check");
        assert!(err_prod_refs.contains("0 production cross-layer refs"), "got: {err_prod_refs}");

        let mut empty_test_refs = clean.clone();
        empty_test_refs.test.total_cross_layer_refs = 0;
        let err_test_refs = validate_repo_report(&ratchet, &empty_test_refs)
            .expect_err("0 test cross-layer refs must fail non-vacuity check");
        assert!(err_test_refs.contains("0 test cross-layer refs"), "got: {err_test_refs}");

        // 3. Regressing test wrong-direction above its 0 ceiling must still fail loudly.
        std::fs::write(
            dir.0.join("router_tests.rs"),
            "#[test]\nfn bad() { crate::domain::init(); }\n",
        )
        .expect("write router_tests.rs");
        let test_regressed = ratchet.scan(&dir.0).expect("scan regressed test tree");
        assert_eq!(test_regressed.test.wrong_direction_total, 1);
        let err_test_reg = validate_repo_report(&ratchet, &test_regressed)
            .expect_err("test regression above 0 ceiling must fail");
        assert!(
            err_test_reg.contains("test runtime->platform: observed 1 > budget 0"),
            "got: {err_test_reg}"
        );

        // 4. Mixed state (non-zero prod within ceiling, test == 0) passes, and prod > ceiling fails.
        std::fs::remove_file(dir.0.join("router_tests.rs")).expect("remove router_tests.rs");
        std::fs::write(
            dir.0.join("router.rs"),
            "pub fn wake() { crate::domain::init(); }\n",
        )
        .expect("write regressed router.rs");
        let prod_regressed = ratchet.scan(&dir.0).expect("scan regressed prod tree");
        assert_eq!(prod_regressed.production.wrong_direction_total, 1);
        assert_eq!(prod_regressed.test.wrong_direction_total, 0);
        let err_prod_reg = validate_repo_report(&ratchet, &prod_regressed)
            .expect_err("prod regression above 0 ceiling must fail");
        assert!(
            err_prod_reg.contains("production runtime->platform: observed 1 > budget 0"),
            "got: {err_prod_reg}"
        );

        ratchet.budgets.production.insert("runtime->platform".into(), 1);
        validate_repo_report(&ratchet, &prod_regressed)
            .expect("non-zero prod within ceiling with test wrong_direction_total == 0 must pass");
    }
}
