//! Shrink-only per-file full-table-walk ratchet for `WorldStateSnapshot::{items, characters}`
//! across non-test `crates/eve-server/src/` (`#1543`, `#1538`).
//!
//! Scans production `.rs` sources under `crates/eve-server/src/` (excluding test-only files,
//! external `#[cfg(test)]` modules, comments, string/char literals, and inline `#[cfg(test)]`
//! items via [`crate::classification_ratchet::clean_non_test_source`]) for whole-table `.items`
//! and `.characters` full-walk forms:
//! - Method calls: `.<table_field>.(iter|values|keys|iter_mut|values_mut|retain|into_iter)(...)`
//!   and `(&[mut] ...<table_field>).into_iter(...)`
//! - Direct `IntoIterator` loops: `for ... in [&[mut]] ...<table_field> {`
//!
//! Enforces per-file shrink-only ceilings (`observed <= baseline`; unlisted files default to `0`)
//! stored in `crates/eve-testkit/ratchets/full_table_walk_ratchet.json` (`version: 1`).

#![forbid(unsafe_code)]

use crate::arch_debt_ratchet::{
    validate_per_file_baseline, validate_per_file_counts_with_prefix,
};
use crate::classification_ratchet::{
    clean_non_test_source, collect_cfg_test_module_targets, is_excluded_rel_path,
};
use crate::client_harness::is_ident_byte;
use crate::notify_ratchet::{collect_rs_files_recursive, is_test_only_rel_path};
use crate::workspace_layout::{
    default_workspace_root, lookup_baseline_count, server_source_roots, CrateSourceRoot,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// Rule key tracking whole-table `.items` walks across non-test `crates/eve-server/src/`.
pub const RULE_ITEM_TABLE_WALKS: &str = "item_table_walks";

/// Rule key tracking whole-table `.characters` walks across non-test `crates/eve-server/src/`.
pub const RULE_CHARACTER_TABLE_WALKS: &str = "character_table_walks";

/// Canonical list of rule keys in `crates/eve-testkit/ratchets/full_table_walk_ratchet.json`.
pub const FULL_TABLE_WALK_RATCHET_RULE_KEYS: [&str; 2] =
    [RULE_ITEM_TABLE_WALKS, RULE_CHARACTER_TABLE_WALKS];

const WALK_METHODS: &[&[u8]] = &[
    b"iter",
    b"values",
    b"keys",
    b"iter_mut",
    b"values_mut",
    b"retain",
    b"into_iter",
];

/// Non-snapshot receiver identifiers whose `.items` / `.characters` fields are small domain
/// `Vec`/`BTreeMap` collections (`ChangeSet`, `SavedFittingRecord`, `CrateLootSpec`,
/// `ContractItemsReply`, `ChatChannelAclRecord`, etc.) rather than `WorldStateSnapshot` tables.
const NON_SNAPSHOT_RECEIVERS: &[&[u8]] = &[
    b"changes",
    b"self",
    b"spec",
    b"fit",
    b"fitting",
    b"record",
    b"f",
    b"entry",
];

/// Single per-file walk-count rule entry loaded from `full_table_walk_ratchet.json` (version 1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FullTableWalkRuleSpec {
    pub zero_required: bool,
    pub owning_issue: u64,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total: Option<usize>,
    #[serde(default)]
    pub files: BTreeMap<String, usize>,
}

/// Version-1 shrink-only per-file ratchet for `WorldStateSnapshot::{items, characters}`
/// full-table walks across non-test `crates/eve-server/src/` (`#1543`, `#1538`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FullTableWalkRatchet {
    pub version: u32,
    #[serde(default)]
    pub owning_issue: u64,
    #[serde(default)]
    pub description: String,
    pub rules: BTreeMap<String, FullTableWalkRuleSpec>,
}

/// Summary of observed non-test full-table walks under `crates/eve-server/src/`.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct FullTableWalkScanReport {
    pub files_scanned: usize,
    pub per_rule_files: BTreeMap<String, BTreeMap<String, usize>>,
    pub lines_by_rule_file: BTreeMap<(String, String), Vec<usize>>,
}

impl FullTableWalkScanReport {
    /// Returns total matches observed for `rule` across all scanned files.
    pub fn total_for_rule(&self, rule: &str) -> usize {
        self.per_rule_files
            .get(rule)
            .map(|files| files.values().sum())
            .unwrap_or(0)
    }

    /// Returns offending 1-based line numbers for `(rule, rel_unix)` if any.
    pub fn lines_for(&self, rule: &str, rel_unix: &str) -> &[usize] {
        self.lines_by_rule_file
            .get(&(rule.to_string(), rel_unix.to_string()))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }
}

/// Returns the default repository path to `crates/eve-testkit/ratchets/full_table_walk_ratchet.json`.
pub fn default_ratchet_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("ratchets")
        .join("full_table_walk_ratchet.json")
}

/// Returns the default workspace `crates/eve-server/src` directory path.
pub fn default_server_src_dir() -> PathBuf {
    crate::workspace_layout::default_server_src_dir().unwrap_or_else(|e| panic!("{e}"))
}

impl FullTableWalkRatchet {
    /// Loads and validates `full_table_walk_ratchet.json` from its default workspace location.
    pub fn load_default() -> Result<Self, String> {
        Self::load_from_path(&default_ratchet_path())
    }

    /// Loads and validates a v1 `full_table_walk_ratchet.json` file from `path`.
    pub fn load_from_path(path: &Path) -> Result<Self, String> {
        let raw = std::fs::read_to_string(path).map_err(|err| {
            format!(
                "Failed to read full_table_walk ratchet '{}': {err}",
                path.display()
            )
        })?;
        let ratchet: Self = serde_json::from_str(&raw).map_err(|err| {
            format!(
                "Failed to parse full_table_walk ratchet '{}': {err}",
                path.display()
            )
        })?;
        ratchet.validate_schema()?;
        Ok(ratchet)
    }

    /// Validates schema version, required rule keys, metadata, relative path normalization,
    /// `total` consistency, and `zero_required` / positive-integer baseline invariants.
    pub fn validate_schema(&self) -> Result<(), String> {
        if self.version != 1 {
            return Err(format!(
                "full_table_walk_ratchet.json unsupported version {} (expected 1)",
                self.version
            ));
        }
        if self.owning_issue == 0 {
            return Err(
                "full_table_walk_ratchet.json must declare non-zero owning_issue".to_string(),
            );
        }
        if self.description.trim().is_empty() {
            return Err(
                "full_table_walk_ratchet.json must declare a non-empty description".to_string(),
            );
        }
        for required in FULL_TABLE_WALK_RATCHET_RULE_KEYS {
            if !self.rules.contains_key(required) {
                return Err(format!(
                    "full_table_walk_ratchet.json missing required rule '{required}'"
                ));
            }
        }
        for key in self.rules.keys() {
            if !FULL_TABLE_WALK_RATCHET_RULE_KEYS.contains(&key.as_str()) {
                return Err(format!(
                    "full_table_walk_ratchet.json contains unknown rule key '{key}'"
                ));
            }
        }

        for (rule, spec) in &self.rules {
            if spec.owning_issue == 0 {
                return Err(format!(
                    "full_table_walk_ratchet.{rule} must declare non-zero owning_issue"
                ));
            }
            if spec.description.trim().is_empty() {
                return Err(format!(
                    "full_table_walk_ratchet.{rule} must declare a non-empty description"
                ));
            }
            validate_per_file_baseline(
                &format!("full_table_walk_ratchet.{rule}"),
                spec.zero_required,
                &spec.files,
            )?;
            for rel_file in spec.files.keys() {
                if rel_file.is_empty()
                    || rel_file.starts_with('/')
                    || rel_file.contains('\\')
                    || rel_file.contains("..")
                    || !rel_file.ends_with(".rs")
                    || is_test_only_rel_path(rel_file)
                {
                    return Err(format!(
                        "full_table_walk_ratchet.{rule} invalid baseline file path '{rel_file}'"
                    ));
                }
            }
            let sum: usize = spec.files.values().sum();
            if let Some(total) = spec.total {
                if total != sum {
                    return Err(format!(
                        "full_table_walk_ratchet.{rule} declared total {total} != sum of files ({sum})"
                    ));
                }
                if spec.zero_required && total != 0 {
                    return Err(format!(
                        "full_table_walk_ratchet.{rule} has zero_required=true with total={total}"
                    ));
                }
            }
        }

        Ok(())
    }

    /// Verifies all server-family crate `src/` directories in the live workspace against this baseline.
    pub fn verify_default(&self) -> Result<FullTableWalkScanReport, String> {
        self.verify_workspace(&default_workspace_root())
    }

    /// Verifies all server-family crate `src/` directories under `workspace_root` against this baseline.
    pub fn verify_workspace(&self, workspace_root: &Path) -> Result<FullTableWalkScanReport, String> {
        self.validate_schema()?;
        let report = scan_workspace(workspace_root)?;
        self.assert_ratchet(&report)?;
        Ok(report)
    }

    /// Verifies every rule against non-test Rust files under `server_src_dir`, enforcing
    /// shrink-only bounds (`observed <= baseline`, shrinkage permitted per `#1538`) and failing
    /// with actionable `crates/<crate>/src/<file>:<line>` locations on regressions.
    pub fn verify_dir(&self, server_src_dir: &Path) -> Result<FullTableWalkScanReport, String> {
        self.validate_schema()?;
        let report = scan_server_src_dir(server_src_dir)?;
        self.assert_ratchet(&report)?;
        Ok(report)
    }

    /// Verifies a previously scanned [`FullTableWalkScanReport`] against this ratchet baseline.
    pub fn assert_ratchet(&self, report: &FullTableWalkScanReport) -> Result<(), String> {
        self.validate_schema()?;
        let empty = BTreeMap::new();
        let mut errors = Vec::new();

        for rule_key in FULL_TABLE_WALK_RATCHET_RULE_KEYS {
            let spec = self
                .rules
                .get(rule_key)
                .ok_or_else(|| format!("Missing rule spec '{rule_key}'"))?;
            let observed = report.per_rule_files.get(rule_key).unwrap_or(&empty);
            if let Err(err) = validate_per_file_counts_with_prefix(
                &format!("full_table_walk_ratchet.{rule_key} (#{})", spec.owning_issue),
                spec.zero_required,
                &spec.files,
                observed,
                Some("crates/eve-server/src/"),
            ) {
                let mut detail = err;
                let mut locations = Vec::new();
                for (rel_file, &obs_count) in observed {
                    let allowed = if spec.zero_required {
                        0
                    } else {
                        lookup_baseline_count(&spec.files, rel_file, Some("crates/eve-server/src/"))
                            .unwrap_or(0)
                    };
                    if obs_count > allowed {
                        for &line in report.lines_for(rule_key, rel_file) {
                            let loc_path = if rel_file.starts_with("crates/") {
                                rel_file.clone()
                            } else {
                                format!("crates/eve-server/src/{rel_file}")
                            };
                            locations.push(format!("{loc_path}:{line}"));
                        }
                    }
                }
                if !locations.is_empty() {
                    detail.push_str("\n  offending locations:\n    - ");
                    detail.push_str(&locations.join("\n    - "));
                }
                errors.push(detail);
            }
        }

        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join("\n\n"))
        }
    }
}

/// Loads `full_table_walk_ratchet.json`, verifies all server-family crates in the live workspace
/// against its shrink-only baseline, and returns the scan report (panicking on failure).
pub fn verify_repo_ratchet() -> FullTableWalkScanReport {
    let ratchet = FullTableWalkRatchet::load_default()
        .expect("load full_table_walk_ratchet.json");
    assert_eq!(ratchet.version, 1);
    let report = ratchet
        .verify_default()
        .expect("live server crates must satisfy full_table_walk_ratchet.json");
    assert!(report.files_scanned > 50);
    let item_baseline: usize = ratchet.rules[RULE_ITEM_TABLE_WALKS].files.values().sum();
    let char_baseline: usize = ratchet.rules[RULE_CHARACTER_TABLE_WALKS].files.values().sum();
    assert!(item_baseline > 0);
    assert!(char_baseline > 0);
    assert!(report.total_for_rule(RULE_ITEM_TABLE_WALKS) <= item_baseline);
    assert!(report.total_for_rule(RULE_CHARACTER_TABLE_WALKS) <= char_baseline);
    report
}

/// Loads `full_table_walk_ratchet.json` and panics with diagnostics if any file regresses above
/// its shrink-only baseline.
pub fn assert_ratchet() {
    let _ = verify_repo_ratchet();
}

/// Scans all non-test production `.rs` files under `server_src_dir` for both full-table-walk rules.
pub fn scan_server_src_dir(server_src_dir: &Path) -> Result<FullTableWalkScanReport, String> {
    let single = CrateSourceRoot {
        crate_name: crate::workspace_layout::PRIMARY_SERVER_CRATE.to_string(),
        crate_dir: server_src_dir.parent().unwrap_or(server_src_dir).to_path_buf(),
        src_dir: server_src_dir.to_path_buf(),
    };
    scan_full_table_walk_roots(&[single])
}

/// Scans all non-test production `.rs` files across all server-family crates under `workspace_root`.
pub fn scan_workspace(workspace_root: &Path) -> Result<FullTableWalkScanReport, String> {
    let roots = server_source_roots(workspace_root)?;
    scan_full_table_walk_roots(&roots)
}

fn scan_full_table_walk_roots(roots: &[CrateSourceRoot]) -> Result<FullTableWalkScanReport, String> {
    let mut report = FullTableWalkScanReport::default();
    for key in FULL_TABLE_WALK_RATCHET_RULE_KEYS {
        report.per_rule_files.insert(key.to_string(), BTreeMap::new());
    }

    for root in roots {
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

        for (rel_unix, raw) in &raw_by_rel {
            if is_excluded_rel_path(rel_unix, &cfg_test_targets) {
                continue;
            }
            report.files_scanned += 1;
            let emit_key = root.ratchet_key_for_src_rel(rel_unix);
            let clean = clean_non_test_source(raw);
            let hits = scan_clean_source(&clean);
            for (rule_key, lines) in hits {
                if !lines.is_empty() {
                    if let Some(map) = report.per_rule_files.get_mut(rule_key) {
                        map.insert(emit_key.clone(), lines.len());
                    }
                    report
                        .lines_by_rule_file
                        .insert((rule_key.to_string(), emit_key.clone()), lines);
                }
            }
        }
    }

    Ok(report)
}

/// Scans comment/literal/test-stripped Rust source and returns 1-based line numbers per rule.
pub fn scan_clean_source(clean: &str) -> BTreeMap<&'static str, Vec<usize>> {
    let bytes = clean.as_bytes();
    let line_starts = compute_line_starts(bytes);

    let mut out = BTreeMap::<&'static str, Vec<usize>>::new();
    for key in FULL_TABLE_WALK_RATCHET_RULE_KEYS {
        out.insert(key, Vec::new());
    }

    scan_method_walks(bytes, &line_starts, &mut out);
    scan_for_loop_walks(bytes, &line_starts, &mut out);

    for lines in out.values_mut() {
        lines.sort_unstable();
    }
    out
}

fn compute_line_starts(bytes: &[u8]) -> Vec<usize> {
    let mut starts = vec![0usize];
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'\n' {
            starts.push(idx + 1);
        }
    }
    starts
}

fn line_at(line_starts: &[usize], pos: usize) -> usize {
    match line_starts.binary_search(&pos) {
        Ok(idx) => idx + 1,
        Err(idx) => idx,
    }
}

#[inline]
fn skip_ws(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    i
}

#[inline]
fn rskip_ws(bytes: &[u8], mut end: usize) -> usize {
    while end > 0 && bytes[end - 1].is_ascii_whitespace() {
        end -= 1;
    }
    end
}

#[inline]
fn is_single_dot(bytes: &[u8], pos: usize) -> bool {
    pos < bytes.len()
        && bytes[pos] == b'.'
        && (pos == 0 || bytes[pos - 1] != b'.')
        && bytes.get(pos + 1) != Some(&b'.')
}

#[inline]
fn is_word_at(bytes: &[u8], pos: usize, word: &[u8]) -> bool {
    pos + word.len() <= bytes.len()
        && &bytes[pos..pos + word.len()] == word
        && (pos == 0 || !is_ident_byte(bytes[pos - 1]))
        && (pos + word.len() == bytes.len() || !is_ident_byte(bytes[pos + word.len()]))
}

fn receiver_ident_before_dot(bytes: &[u8], dot_pos: usize) -> Option<&[u8]> {
    let end = rskip_ws(bytes, dot_pos);
    if end == 0 || !is_ident_byte(bytes[end - 1]) {
        return None;
    }
    let mut start = end;
    while start > 0 && is_ident_byte(bytes[start - 1]) {
        start -= 1;
    }
    Some(&bytes[start..end])
}

fn is_excluded_receiver(bytes: &[u8], dot_pos: usize) -> bool {
    receiver_ident_before_dot(bytes, dot_pos)
        .is_some_and(|ident| NON_SNAPSHOT_RECEIVERS.contains(&ident))
}

fn is_parenthesized_ref_expr(bytes: &[u8], dot_pos: usize) -> bool {
    let mut p = dot_pos;
    while p > 0
        && (is_ident_byte(bytes[p - 1])
            || bytes[p - 1] == b'.'
            || bytes[p - 1].is_ascii_whitespace()
            || bytes[p - 1] == b'&')
    {
        p -= 1;
    }
    if p == 0 || bytes[p - 1] != b'(' {
        return false;
    }
    let open_idx = p - 1;
    let before_open = rskip_ws(bytes, open_idx);
    before_open == 0
        || (!is_ident_byte(bytes[before_open - 1])
            && bytes[before_open - 1] != b')'
            && bytes[before_open - 1] != b']')
}

fn scan_method_walks(
    bytes: &[u8],
    line_starts: &[usize],
    out: &mut BTreeMap<&'static str, Vec<usize>>,
) {
    let n = bytes.len();
    let mut i = 0usize;
    while i < n {
        if is_single_dot(bytes, i) {
            let p = skip_ws(bytes, i + 1);
            let (rule_opt, after_tbl) = if is_word_at(bytes, p, b"items") {
                (Some(RULE_ITEM_TABLE_WALKS), p + 5)
            } else if is_word_at(bytes, p, b"characters") {
                (Some(RULE_CHARACTER_TABLE_WALKS), p + 10)
            } else {
                (None, i + 1)
            };

            if let Some(rule) = rule_opt {
                if !is_excluded_receiver(bytes, i) {
                    let d2 = skip_ws(bytes, after_tbl);
                    if is_single_dot(bytes, d2) {
                        let mstart = skip_ws(bytes, d2 + 1);
                        let mut mend = mstart;
                        while mend < n && is_ident_byte(bytes[mend]) {
                            mend += 1;
                        }
                        let meth = &bytes[mstart..mend];
                        if WALK_METHODS.contains(&meth) {
                            let lp = skip_ws(bytes, mend);
                            if lp < n && bytes[lp] == b'(' {
                                if let Some(vec) = out.get_mut(rule) {
                                    vec.push(line_at(line_starts, p));
                                }
                                i = lp + 1;
                                continue;
                            }
                        }
                    } else if d2 < n && bytes[d2] == b')' && is_parenthesized_ref_expr(bytes, i) {
                        let d3 = skip_ws(bytes, d2 + 1);
                        if is_single_dot(bytes, d3) {
                            let mstart = skip_ws(bytes, d3 + 1);
                            if is_word_at(bytes, mstart, b"into_iter") {
                                let lp = skip_ws(bytes, mstart + 9);
                                if lp < n && bytes[lp] == b'(' {
                                    if let Some(vec) = out.get_mut(rule) {
                                        vec.push(line_at(line_starts, p));
                                    }
                                    i = lp + 1;
                                    continue;
                                }
                            }
                        }
                    }
                }
            }
        }
        i += 1;
    }
}

fn scan_for_loop_walks(
    bytes: &[u8],
    line_starts: &[usize],
    out: &mut BTreeMap<&'static str, Vec<usize>>,
) {
    let n = bytes.len();
    let mut i = 0usize;
    while i + 3 <= n {
        if is_word_at(bytes, i, b"for") {
            let mut p = i + 3;
            let mut paren = 0usize;
            let mut bracket = 0usize;
            let mut brace = 0usize;
            let mut in_end: Option<usize> = None;
            let mut body_brace: Option<usize> = None;

            while p < n {
                match bytes[p] {
                    b'(' => paren += 1,
                    b')' => {
                        if paren == 0 {
                            break;
                        }
                        paren -= 1;
                    }
                    b'[' => bracket += 1,
                    b']' => {
                        if bracket == 0 {
                            break;
                        }
                        bracket -= 1;
                    }
                    b'{' => {
                        if paren == 0 && bracket == 0 && brace == 0 {
                            if in_end.is_some() {
                                body_brace = Some(p);
                            }
                            break;
                        }
                        brace += 1;
                    }
                    b'}' => {
                        if brace == 0 {
                            break;
                        }
                        brace -= 1;
                    }
                    b';' if paren == 0 && bracket == 0 && brace == 0 => break,
                    b'i' if in_end.is_none()
                        && paren == 0
                        && bracket == 0
                        && brace == 0
                        && is_word_at(bytes, p, b"in") =>
                    {
                        in_end = Some(p + 2);
                        p += 2;
                        continue;
                    }
                    _ => {}
                }
                p += 1;
            }

            if let (Some(expr_start), Some(expr_end)) = (in_end, body_brace) {
                if let Some((rule, tbl_pos)) =
                    classify_for_loop_iterable(&bytes[expr_start..expr_end], expr_start)
                {
                    if let Some(vec) = out.get_mut(rule) {
                        vec.push(line_at(line_starts, tbl_pos));
                    }
                }
            }
            i += 3;
            continue;
        }
        i += 1;
    }
}

fn trim_ascii_range(bytes: &[u8], mut start: usize, mut end: usize) -> (usize, usize) {
    while start < end && bytes[start].is_ascii_whitespace() {
        start += 1;
    }
    while end > start && bytes[end - 1].is_ascii_whitespace() {
        end -= 1;
    }
    (start, end)
}

fn strip_outer_parens_and_refs(
    bytes: &[u8],
    mut start: usize,
    mut end: usize,
) -> (usize, usize) {
    loop {
        (start, end) = trim_ascii_range(bytes, start, end);
        if end >= start + 2 && bytes[start] == b'(' && bytes[end - 1] == b')' {
            let mut depth = 0usize;
            let mut matches_end = true;
            for (rel_idx, &ch) in bytes[start..end].iter().enumerate() {
                let idx = start + rel_idx;
                match ch {
                    b'(' => depth += 1,
                    b')' => {
                        depth -= 1;
                        if depth == 0 && idx + 1 < end {
                            matches_end = false;
                            break;
                        }
                    }
                    _ => {}
                }
            }
            if matches_end && depth == 0 {
                start += 1;
                end -= 1;
                continue;
            }
        }
        if start < end && bytes[start] == b'&' {
            start += 1;
            (start, end) = trim_ascii_range(bytes, start, end);
            if start + 3 <= end
                && &bytes[start..start + 3] == b"mut"
                && (start + 3 == end || !is_ident_byte(bytes[start + 3]))
            {
                start += 3;
            }
            continue;
        }
        break;
    }
    trim_ascii_range(bytes, start, end)
}

fn classify_for_loop_iterable(slice: &[u8], base_offset: usize) -> Option<(&'static str, usize)> {
    let (start, end) = strip_outer_parens_and_refs(slice, 0, slice.len());
    let (rule, tbl_start_in_slice) = if end >= start + 5
        && &slice[end - 5..end] == b"items"
        && (end - 5 == start || !is_ident_byte(slice[end - 6]))
    {
        (RULE_ITEM_TABLE_WALKS, end - 5)
    } else if end >= start + 10
        && &slice[end - 10..end] == b"characters"
        && (end - 10 == start || !is_ident_byte(slice[end - 11]))
    {
        (RULE_CHARACTER_TABLE_WALKS, end - 10)
    } else {
        return None;
    };

    let dot_pos = rskip_ws(slice, tbl_start_in_slice);
    if dot_pos <= start || slice[dot_pos - 1] != b'.' {
        return None;
    }
    let dot_idx = dot_pos - 1;
    if dot_idx > start && slice[dot_idx - 1] == b'.' {
        return None;
    }
    if is_excluded_receiver(slice, dot_idx) {
        return None;
    }
    Some((rule, base_offset + tbl_start_in_slice))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

    fn temp_dir(label: &str) -> PathBuf {
        let id = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "evomu_full_table_walk_ratchet_{label}_{}_{id}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp test dir");
        dir
    }

    fn make_ratchet(
        items_files: BTreeMap<String, usize>,
        char_files: BTreeMap<String, usize>,
    ) -> FullTableWalkRatchet {
        let mut rules = BTreeMap::new();
        rules.insert(
            RULE_ITEM_TABLE_WALKS.to_string(),
            FullTableWalkRuleSpec {
                zero_required: false,
                owning_issue: 1543,
                description: "item walks".to_string(),
                total: Some(items_files.values().sum()),
                files: items_files,
            },
        );
        rules.insert(
            RULE_CHARACTER_TABLE_WALKS.to_string(),
            FullTableWalkRuleSpec {
                zero_required: false,
                owning_issue: 1543,
                description: "character walks".to_string(),
                total: Some(char_files.values().sum()),
                files: char_files,
            },
        );
        FullTableWalkRatchet {
            version: 1,
            owning_issue: 1543,
            description: "test ratchet".to_string(),
            rules,
        }
    }

    #[test]
    fn schema_validation() {
        let valid = make_ratchet(
            BTreeMap::from([("crates/eve-server/src/services/sample.rs".to_string(), 2)]),
            BTreeMap::from([("crates/eve-server/src/router/sample.rs".to_string(), 1)]),
        );
        valid.validate_schema().expect("valid schema passes");

        let mut bad_ver = valid.clone();
        bad_ver.version = 2;
        assert!(bad_ver.validate_schema().is_err());

        let mut bad_issue = valid.clone();
        bad_issue.owning_issue = 0;
        assert!(bad_issue.validate_schema().is_err());

        let mut bad_desc = valid.clone();
        bad_desc.description = "   ".to_string();
        assert!(bad_desc.validate_schema().is_err());

        let mut missing_rule = valid.clone();
        missing_rule.rules.remove(RULE_CHARACTER_TABLE_WALKS);
        assert!(missing_rule.validate_schema().is_err());

        let mut unknown_rule = valid.clone();
        unknown_rule.rules.insert(
            "unknown_rule".to_string(),
            FullTableWalkRuleSpec {
                zero_required: false,
                owning_issue: 1543,
                description: "extra".to_string(),
                total: None,
                files: BTreeMap::new(),
            },
        );
        assert!(unknown_rule.validate_schema().is_err());

        let mut zero_entry = valid.clone();
        zero_entry
            .rules
            .get_mut(RULE_ITEM_TABLE_WALKS)
            .unwrap()
            .files
            .insert("services/zero.rs".to_string(), 0);
        assert!(zero_entry.validate_schema().is_err());

        let mut bad_total = valid.clone();
        bad_total
            .rules
            .get_mut(RULE_ITEM_TABLE_WALKS)
            .unwrap()
            .total = Some(99);
        assert!(bad_total.validate_schema().is_err());

        let mut zero_req_non_empty = valid.clone();
        let spec = zero_req_non_empty.rules.get_mut(RULE_ITEM_TABLE_WALKS).unwrap();
        spec.zero_required = true;
        assert!(zero_req_non_empty.validate_schema().is_err());

        for bad_path in ["", "/abs.rs", "win\\path.rs", "../escape.rs", "services/foo_tests.rs"] {
            let bad = make_ratchet(
                BTreeMap::from([(bad_path.to_string(), 1)]),
                BTreeMap::new(),
            );
            assert!(
                bad.validate_schema().is_err(),
                "expected validate_schema to reject bad path {bad_path:?}"
            );
        }
    }

    #[test]
    fn scanners_detect_all_walk_forms_and_ignore_indexed_lookups_comments_strings_and_non_snapshot_fields() {
        let src = r#"
pub fn all_walks(snap: &mut WorldStateSnapshot, owned: WorldStateSnapshot) {
    let _ = snap.items.iter().count();
    let _ = snap.items.keys().count();
    let _ = snap.items.values().count();
    let _ = snap.items.iter_mut().count();
    let _ = snap.items.values_mut().count();
    snap.items.retain(|_, _| true);
    for _ in &snap.items { }
    for _ in &mut snap.items { }
    let _ = (&snap.items).into_iter().count();
    let _ = owned.items.into_iter().count();

    let _ = snap.characters.iter().count();
    let _ = snap.characters.keys().count();
    let _ = snap.characters.values().count();
    let _ = snap.characters.iter_mut().count();
    let _ = snap.characters.values_mut().count();
    snap.characters.retain(|_, _| true);
    for _ in &snap.characters { }
    let _ = (&snap.characters).into_iter().count();
    // `for x in snap.items.iter()` must count ONCE, not twice.
    for _ in snap.items.iter() { }
}

pub fn clean_non_walks(
    snap: &WorldStateSnapshot,
    changes: &ChangeSet,
    fit: &SavedFittingRecord,
) {
    // snap.items.values().count();
    let _msg = "snap.items.iter() && snap.characters.values() && for x in &snap.items {}";
    let _ = snap.items.get(&1);
    let _ = snap.items.len();
    let _ = snap.items.is_empty();
    let _ = snap.items.items_in_location(60_003_760).count();
    let _ = snap.items.items_in_location_with_flag(60_003_760, InventoryFlag::Hangar).count();
    let _ = snap.items.items_owned_by(90_001).count();
    let _ = snap.items.descendant_ids(60_003_760);
    let _ = snap.characters.get(&90_001);
    let _ = snap.characters.characters_by_active_ship(100_001).count();
    let _ = snap.characters.characters_by_corporation(98_001).count();
    for _ in 0..snap.items.len() { }
    for _ in &changes.items { }
    for _ in &changes.characters { }
    let _ = changes.items.iter().count();
    let _ = changes.characters.iter().count();
    let _ = fit.items.iter().count();
}

#[cfg(test)]
mod inline_tests {
    fn ignored(snap: &WorldStateSnapshot) {
        let _ = snap.items.values().count();
        let _ = snap.characters.values().count();
        for _ in &snap.items { }
    }
}
"#;
        let clean = clean_non_test_source(src);
        let hits = scan_clean_source(&clean);
        assert_eq!(hits[RULE_ITEM_TABLE_WALKS].len(), 11);
        assert_eq!(hits[RULE_CHARACTER_TABLE_WALKS].len(), 8);
    }

    #[test]
    fn new_full_table_walk_in_tracked_or_new_file_fails() {
        let dir = temp_dir("regressions");
        std::fs::create_dir_all(dir.join("services")).expect("mkdir services");
        std::fs::write(
            dir.join("services/tracked.rs"),
            "pub fn f(snap: &WorldStateSnapshot) -> usize {\n    snap.items.values().count()\n}\n",
        )
        .expect("write tracked.rs");

        // 1. Tracked file exceeds its baseline (observed 2 > max 1).
        let ratchet = make_ratchet(
            BTreeMap::from([("crates/eve-server/src/services/tracked.rs".to_string(), 1)]),
            BTreeMap::new(),
        );
        let pass_report = ratchet.verify_dir(&dir).expect("baseline at 1 passes");
        assert_eq!(
            pass_report.per_rule_files[RULE_ITEM_TABLE_WALKS]
                .get("crates/eve-server/src/services/tracked.rs"),
            Some(&1)
        );

        std::fs::write(
            dir.join("services/tracked.rs"),
            "pub fn f(snap: &WorldStateSnapshot) -> usize {\n    snap.items.values().count() + snap.items.keys().count()\n}\n",
        )
        .expect("regress tracked.rs");
        let err_tracked = ratchet
            .verify_dir(&dir)
            .expect_err("exceeding tracked baseline must fail");
        assert!(
            err_tracked.contains("crates/eve-server/src/services/tracked.rs:2"),
            "must report offending file:line, got:\n{err_tracked}"
        );

        // 2. Unlisted new file with a character walk fails (implicit ceiling 0).
        std::fs::write(
            dir.join("services/tracked.rs"),
            "pub fn f(snap: &WorldStateSnapshot) -> usize {\n    snap.items.values().count()\n}\n",
        )
        .expect("restore tracked.rs");
        std::fs::write(
            dir.join("services/unlisted.rs"),
            "pub fn g(s: &WorldStateSnapshot) {\n    for _ in &s.characters {}\n}\n",
        )
        .expect("write unlisted.rs");
        let err_new = ratchet
            .verify_dir(&dir)
            .expect_err("walk in unlisted file must fail");
        assert!(
            err_new.contains("crates/eve-server/src/services/unlisted.rs:2"),
            "must report offending new file:line, got:\n{err_new}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reduced_full_table_walk_count_passes() {
        let dir = temp_dir("shrink");
        std::fs::create_dir_all(dir.join("services")).expect("mkdir services");
        std::fs::write(
            dir.join("services/a.rs"),
            "pub fn a(snap: &WorldStateSnapshot) -> usize {\n    snap.items.values().count() + snap.items.keys().count()\n}\n",
        )
        .expect("write a.rs");
        std::fs::write(
            dir.join("services/b.rs"),
            "pub fn b(snap: &WorldStateSnapshot) -> usize {\n    snap.characters.values().count()\n}\n",
        )
        .expect("write b.rs");

        let ratchet = make_ratchet(
            BTreeMap::from([("crates/eve-server/src/services/a.rs".to_string(), 2)]),
            BTreeMap::from([("crates/eve-server/src/services/b.rs".to_string(), 1)]),
        );
        ratchet.verify_dir(&dir).expect("exact baseline passes");

        // Shrink a.rs from 2 -> 1 and b.rs from 1 -> 0 (indexed query).
        std::fs::write(
            dir.join("services/a.rs"),
            "pub fn a(snap: &WorldStateSnapshot) -> usize {\n    snap.items.values().count()\n}\n",
        )
        .expect("shrink a.rs");
        std::fs::write(
            dir.join("services/b.rs"),
            "pub fn b(snap: &WorldStateSnapshot) -> usize {\n    snap.characters.characters_by_corporation(98_001).count()\n}\n",
        )
        .expect("eliminate walk in b.rs");

        let report = ratchet
            .verify_dir(&dir)
            .expect("reduced walk counts must pass shrink-only ratchet");
        assert_eq!(report.total_for_rule(RULE_ITEM_TABLE_WALKS), 1);
        assert_eq!(report.total_for_rule(RULE_CHARACTER_TABLE_WALKS), 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn excludes_test_only_paths_and_external_cfg_test_modules() {
        let dir = temp_dir("exclusions");
        std::fs::create_dir_all(dir.join("sub")).expect("mkdir sub");
        std::fs::write(
            dir.join("lib.rs"),
            "#[cfg(test)]\nmod external_test_mod;\n#[cfg(test)]\n#[path = \"sub/custom_shim.rs\"]\nmod custom_shim;\npub mod sub;\n",
        )
        .expect("write lib.rs");
        std::fs::write(
            dir.join("external_test_mod.rs"),
            "pub fn t1(snap: &WorldStateSnapshot) -> usize { snap.items.values().count() }\n",
        )
        .expect("write external_test_mod.rs");
        std::fs::write(
            dir.join("sub/custom_shim.rs"),
            "pub fn t2(snap: &WorldStateSnapshot) -> usize { snap.characters.values().count() }\n",
        )
        .expect("write sub/custom_shim.rs");
        std::fs::write(
            dir.join("sub/helper_tests.rs"),
            "pub fn t3(snap: &WorldStateSnapshot) -> usize { snap.items.iter().count() }\n",
        )
        .expect("write sub/helper_tests.rs");
        std::fs::write(
            dir.join("sub/prod.rs"),
            "pub fn p(snap: &WorldStateSnapshot) -> usize { snap.items.items_in_location(60_003_760).count() }\n",
        )
        .expect("write sub/prod.rs");

        let report = scan_server_src_dir(&dir).expect("scan dir");
        assert_eq!(report.files_scanned, 2);
        assert_eq!(report.total_for_rule(RULE_ITEM_TABLE_WALKS), 0);
        assert_eq!(report.total_for_rule(RULE_CHARACTER_TABLE_WALKS), 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn repo_full_table_walk_ratchet_matches_live_eve_server_src() {
        let _report = verify_repo_ratchet();
    }
}
