//! Shrink-only per-file classification & literal-ID ratchet across production `eve-server` (`#1544`).
//!
//! Guards non-test Rust sources under `crates/eve-server/src/` against reintroducing ad-hoc
//! literal `group_id` / `category_id` / `type_id` comparisons, raw fitted-slot ranges, hardcoded
//! solar-system class bounds, station/structure/corporation ID range thresholds, or `matches!`
//! patterns matching numeric group/category literals instead of `eve_sde::classification`.

#![forbid(unsafe_code)]

use crate::arch_debt_ratchet::{
    validate_per_file_baseline, validate_per_file_counts_with_prefix,
};
use crate::client_harness::{is_ident_byte, strip_rust_comments_and_literals};
use crate::notify_ratchet::{
    collect_rs_files_recursive, find_cfg_test_attr_end, is_test_only_rel_path,
};
use crate::process_global_ratchet::cfg_test_item_ranges;
use crate::workspace_layout::{
    default_workspace_root, lookup_baseline_count, server_source_roots, CrateSourceRoot,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

pub const RULE_GROUP_OR_CATEGORY_LITERAL_CMP: &str = "group_or_category_literal_cmp";
pub const RULE_TYPE_ID_LITERAL_CMP: &str = "type_id_literal_cmp";
pub const RULE_MATCHES_GROUP_LITERALS: &str = "matches_group_literals";
pub const RULE_SYSTEM_ID_LITERAL_RANGE: &str = "system_id_literal_range";
pub const RULE_FITTED_SLOT_LITERAL_RANGE: &str = "fitted_slot_literal_range";
pub const RULE_STRUCTURE_ID_THRESHOLD: &str = "structure_id_threshold";
pub const RULE_PLAYER_CORP_ID_THRESHOLD: &str = "player_corp_id_threshold";
pub const RULE_STATION_ID_LITERAL_RANGE: &str = "station_id_literal_range";
pub const RULE_NPC_CORP_ID_LITERAL_RANGE: &str = "npc_corp_id_literal_range";

pub const CLASSIFICATION_RATCHET_RULE_KEYS: [&str; 9] = [
    RULE_GROUP_OR_CATEGORY_LITERAL_CMP,
    RULE_TYPE_ID_LITERAL_CMP,
    RULE_MATCHES_GROUP_LITERALS,
    RULE_SYSTEM_ID_LITERAL_RANGE,
    RULE_FITTED_SLOT_LITERAL_RANGE,
    RULE_STRUCTURE_ID_THRESHOLD,
    RULE_PLAYER_CORP_ID_THRESHOLD,
    RULE_STATION_ID_LITERAL_RANGE,
    RULE_NPC_CORP_ID_LITERAL_RANGE,
];

/// Single rule entry loaded from `crates/eve-testkit/ratchets/classification_ratchet.json` (v2).
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ClassificationRuleSpec {
    pub zero_required: bool,
    pub owning_issue: u64,
    pub description: String,
    #[serde(default)]
    pub files: BTreeMap<String, usize>,
}

/// Version-2 per-file ratchet document for literal SDE/classification checks (`#1544`).
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ClassificationRatchet {
    pub version: u32,
    #[serde(default)]
    pub description: String,
    pub rules: BTreeMap<String, ClassificationRuleSpec>,
}

/// Summary of observed non-test classification literal hits under `crates/eve-server/src/`.
#[derive(Debug, Default, Clone)]
pub struct ClassificationScanReport {
    pub files_scanned: usize,
    pub per_rule_files: BTreeMap<String, BTreeMap<String, usize>>,
    pub lines_by_rule_file: BTreeMap<(String, String), Vec<usize>>,
}

impl ClassificationScanReport {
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

/// Returns the default repository path to `crates/eve-testkit/ratchets/classification_ratchet.json`.
pub fn default_ratchet_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("ratchets")
        .join("classification_ratchet.json")
}

/// Returns the default workspace `crates/eve-server/src` directory path.
pub fn default_server_src_dir() -> PathBuf {
    crate::workspace_layout::default_server_src_dir().unwrap_or_else(|e| panic!("{e}"))
}

impl ClassificationRatchet {
    /// Loads and validates `classification_ratchet.json` from its default workspace location.
    pub fn load_default() -> Result<Self, String> {
        Self::load_from_path(&default_ratchet_path())
    }

    /// Loads and validates a v2 `classification_ratchet.json` file from `path`.
    pub fn load_from_path(path: &Path) -> Result<Self, String> {
        let raw = std::fs::read_to_string(path).map_err(|err| {
            format!(
                "Failed to read classification ratchet '{}': {err}",
                path.display()
            )
        })?;
        let ratchet: Self = serde_json::from_str(&raw).map_err(|err| {
            format!(
                "Failed to parse classification ratchet '{}': {err}",
                path.display()
            )
        })?;
        ratchet.validate_schema()?;
        Ok(ratchet)
    }

    /// Validates schema version, required rule keys, sorted/valid baseline entries, and
    /// `zero_required` invariants.
    pub fn validate_schema(&self) -> Result<(), String> {
        if self.version != 2 {
            return Err(format!(
                "classification_ratchet.json unsupported version {} (expected 2)",
                self.version
            ));
        }

        for required in CLASSIFICATION_RATCHET_RULE_KEYS {
            if !self.rules.contains_key(required) {
                return Err(format!(
                    "classification_ratchet.json missing required rule '{required}'"
                ));
            }
        }

        for key in self.rules.keys() {
            if !CLASSIFICATION_RATCHET_RULE_KEYS.contains(&key.as_str()) {
                return Err(format!(
                    "classification_ratchet.json contains unknown rule key '{key}'"
                ));
            }
        }

        for (rule, spec) in &self.rules {
            validate_per_file_baseline(
                &format!("classification_ratchet.{rule}"),
                spec.zero_required,
                &spec.files,
            )?;
        }

        Ok(())
    }

    /// Verifies all server-family crate `src/` trees in the live workspace against the ratchet baseline.
    pub fn verify_default(&self) -> Result<ClassificationScanReport, String> {
        self.verify_workspace(&default_workspace_root())
    }

    /// Verifies all server-family crate `src/` directories under `workspace_root` against the ratchet baseline.
    pub fn verify_workspace(&self, workspace_root: &Path) -> Result<ClassificationScanReport, String> {
        self.validate_schema()?;
        let report = scan_workspace(workspace_root)?;
        self.assert_report(&report)?;
        Ok(report)
    }

    /// Verifies every rule against non-test Rust files under `server_src_dir`, enforcing
    /// shrink-only bounds (`observed <= baseline`, shrinkage permitted per `#1538`) and failing
    /// with actionable `crates/<crate>/src/<file>:<line>` locations on regressions.
    pub fn verify_dir(&self, server_src_dir: &Path) -> Result<ClassificationScanReport, String> {
        self.validate_schema()?;
        let report = scan_server_src_dir(server_src_dir)?;
        self.assert_report(&report)?;
        Ok(report)
    }

    fn assert_report(&self, report: &ClassificationScanReport) -> Result<(), String> {
        let empty = BTreeMap::new();
        let mut errors = Vec::new();

        for rule_key in CLASSIFICATION_RATCHET_RULE_KEYS {
            let spec = self
                .rules
                .get(rule_key)
                .ok_or_else(|| format!("Missing rule spec '{rule_key}'"))?;
            let observed = report.per_rule_files.get(rule_key).unwrap_or(&empty);
            if let Err(err) = validate_per_file_counts_with_prefix(
                &format!("classification_ratchet.{rule_key} (#{})", spec.owning_issue),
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

/// Loads `classification_ratchet.json`, verifies all server-family crates in the live workspace
/// against its shrink-only baseline, and returns the scan report (panicking on failure).
pub fn verify_repo_ratchet() -> ClassificationScanReport {
    let ratchet =
        ClassificationRatchet::load_default().expect("load classification_ratchet.json");
    assert_eq!(ratchet.version, 2);
    let report = ratchet
        .verify_default()
        .expect("live server crates must match classification_ratchet.json");
    assert!(report.files_scanned > 50);
    report
}

/// Loads `classification_ratchet.json` and panics with diagnostics if any rule regresses above
/// its shrink-only baseline.
pub fn assert_ratchet() {
    let _ = verify_repo_ratchet();
}

/// Scans all non-test production `.rs` files under `server_src_dir` for all 9 classification rules.
pub fn scan_server_src_dir(server_src_dir: &Path) -> Result<ClassificationScanReport, String> {
    let single = CrateSourceRoot {
        crate_name: crate::workspace_layout::PRIMARY_SERVER_CRATE.to_string(),
        crate_dir: server_src_dir.parent().unwrap_or(server_src_dir).to_path_buf(),
        src_dir: server_src_dir.to_path_buf(),
    };
    scan_classification_roots(&[single])
}

/// Scans all non-test production `.rs` files across all server-family crates under `workspace_root`.
pub fn scan_workspace(workspace_root: &Path) -> Result<ClassificationScanReport, String> {
    let roots = server_source_roots(workspace_root)?;
    scan_classification_roots(&roots)
}

fn scan_classification_roots(roots: &[CrateSourceRoot]) -> Result<ClassificationScanReport, String> {
    let mut report = ClassificationScanReport::default();
    for key in CLASSIFICATION_RATCHET_RULE_KEYS {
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

pub(crate) fn is_excluded_rel_path(rel_unix: &str, cfg_test_targets: &BTreeSet<String>) -> bool {
    is_test_only_rel_path(rel_unix) || cfg_test_targets.contains(rel_unix)
}

/// Strips comments, string/char literals, and `#[cfg(test)]` items while preserving 1-based lines.
pub fn clean_non_test_source(raw: &str) -> String {
    let stripped = strip_rust_comments_and_literals(raw);
    let mut bytes = stripped.into_bytes();
    let ranges = {
        let s = std::str::from_utf8(&bytes).expect("stripped source must be valid UTF-8");
        cfg_test_item_ranges(s)
    };
    for (start, item_end) in ranges {
        for b in &mut bytes[start..item_end] {
            if *b != b'\n' {
                *b = b' ';
            }
        }
    }
    String::from_utf8(bytes).expect("ASCII cfg(test) masking preserves UTF-8")
}

/// Scans comment/literal/test-stripped Rust source and returns 1-based line numbers per rule.
pub fn scan_clean_source(clean: &str) -> BTreeMap<&'static str, Vec<usize>> {
    let bytes = clean.as_bytes();
    let line_starts = compute_line_starts(bytes);
    let int_lits = collect_decimal_int_literals(bytes);

    let mut out = BTreeMap::<&'static str, Vec<usize>>::new();
    for key in CLASSIFICATION_RATCHET_RULE_KEYS {
        out.insert(key, Vec::new());
    }

    scan_literal_cmps(bytes, &line_starts, &mut out);
    scan_matches_group_literals(bytes, &line_starts, &int_lits, &mut out);
    scan_range_rules(bytes, &line_starts, &int_lits, &mut out);
    scan_threshold_rules(bytes, &line_starts, &int_lits, &mut out);

    for lines in out.values_mut() {
        lines.sort_unstable();
    }
    out
}

#[derive(Debug, Clone, Copy)]
struct IntLit {
    value: u128,
    start: usize,
    end: usize,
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

fn parse_decimal_int_lit_at(bytes: &[u8], pos: usize) -> Option<(u128, usize)> {
    let n = bytes.len();
    if pos >= n || !bytes[pos].is_ascii_digit() {
        return None;
    }
    if pos > 0
        && (is_ident_byte(bytes[pos - 1])
            || (bytes[pos - 1] == b'.' && (pos < 2 || bytes[pos - 2] != b'.')))
    {
        return None;
    }
    if bytes[pos] == b'0'
        && bytes
            .get(pos + 1)
            .is_some_and(|b| matches!(b, b'x' | b'X' | b'b' | b'B' | b'o' | b'O'))
    {
        return None;
    }

    let mut i = pos;
    let mut value: Option<u128> = Some(0);
    while i < n && (bytes[i].is_ascii_digit() || bytes[i] == b'_') {
        if bytes[i].is_ascii_digit() {
            let digit = u128::from(bytes[i] - b'0');
            value = value.and_then(|acc| acc.checked_mul(10)?.checked_add(digit));
        }
        i += 1;
    }

    // Reject floating-point literals such as `60_000_000.0` or `60_000_000.5`
    // (but allow `..` / `..=` range operators right after the integer).
    if bytes.get(i) == Some(&b'.') && bytes.get(i + 1) != Some(&b'.') {
        return None;
    }

    let mut end = i;
    if i < n && is_ident_byte(bytes[i]) {
        let suf_start = i;
        while i < n && is_ident_byte(bytes[i]) {
            i += 1;
        }
        let raw_suf = std::str::from_utf8(&bytes[suf_start..i]).unwrap_or("");
        let stripped_suf = raw_suf.trim_start_matches('_');
        if matches!(
            stripped_suf,
            "i8" | "i16"
                | "i32"
                | "i64"
                | "i128"
                | "isize"
                | "u8"
                | "u16"
                | "u32"
                | "u64"
                | "u128"
                | "usize"
        ) {
            end = i;
        } else {
            return None;
        }
    }

    value.map(|v| (v, end))
}

fn collect_decimal_int_literals(bytes: &[u8]) -> Vec<IntLit> {
    let n = bytes.len();
    let mut lits = Vec::new();
    let mut i = 0usize;

    while i < n {
        if bytes[i].is_ascii_digit() {
            if let Some((value, end)) = parse_decimal_int_lit_at(bytes, i) {
                lits.push(IntLit {
                    value,
                    start: i,
                    end,
                });
                i = end;
                continue;
            }
            // Advance past rejected numeric/ident sequence (e.g. hex `0x...` or float `1.5f64`).
            i += 1;
            while i < n
                && (is_ident_byte(bytes[i])
                    || (bytes[i] == b'.' && bytes.get(i + 1) != Some(&b'.')))
            {
                i += 1;
            }
            continue;
        }
        i += 1;
    }

    lits
}

fn find_int_lit_ending_at(int_lits: &[IntLit], end_pos: usize) -> Option<&IntLit> {
    int_lits
        .binary_search_by_key(&end_pos, |lit| lit.end)
        .ok()
        .map(|idx| &int_lits[idx])
}

fn find_int_lit_starting_at(int_lits: &[IntLit], start_pos: usize) -> Option<&IntLit> {
    int_lits
        .binary_search_by_key(&start_pos, |lit| lit.start)
        .ok()
        .map(|idx| &int_lits[idx])
}

fn rskip_ws(bytes: &[u8], mut end: usize) -> usize {
    while end > 0 && bytes[end - 1].is_ascii_whitespace() {
        end -= 1;
    }
    end
}

fn skip_ws(bytes: &[u8], mut start: usize) -> usize {
    while start < bytes.len() && bytes[start].is_ascii_whitespace() {
        start += 1;
    }
    start
}

fn ident_ending_at(bytes: &[u8], end: usize) -> Option<(usize, &str)> {
    if end == 0 || !is_ident_byte(bytes[end - 1]) {
        return None;
    }
    let mut start = end;
    while start > 0 && is_ident_byte(bytes[start - 1]) {
        start -= 1;
    }
    if bytes[start].is_ascii_digit() {
        return None;
    }
    let s = std::str::from_utf8(&bytes[start..end]).ok()?;
    Some((start, s))
}

fn parse_lhs_target_ident(bytes: &[u8], op_start: usize) -> Option<&'static str> {
    let mut end = rskip_ws(bytes, op_start);
    // Strip optional trailing `()` for getter calls like `item.group_id()`.
    if end > 0 && bytes[end - 1] == b')' {
        let open_end = rskip_ws(bytes, end - 1);
        if open_end > 0 && bytes[open_end - 1] == b'(' {
            end = rskip_ws(bytes, open_end - 1);
        }
    }
    let (_, ident) = ident_ending_at(bytes, end)?;
    classify_target_ident(ident)
}

fn classify_target_ident(ident: &str) -> Option<&'static str> {
    match ident {
        "group_id" | "category_id" => Some(RULE_GROUP_OR_CATEGORY_LITERAL_CMP),
        "type_id" => Some(RULE_TYPE_ID_LITERAL_CMP),
        _ => None,
    }
}

fn parse_rhs_int_or_some_int(bytes: &[u8], op_end: usize) -> bool {
    let p = skip_ws(bytes, op_end);
    if starts_with_int_lit_at(bytes, p) {
        return true;
    }
    // Check `Some(<int_lit>)`.
    if bytes.get(p..p + 4) == Some(b"Some") && !bytes.get(p + 4).is_some_and(|&b| is_ident_byte(b)) {
        let lp = skip_ws(bytes, p + 4);
        if bytes.get(lp) == Some(&b'(') {
            let inner = skip_ws(bytes, lp + 1);
            if let Some(lit_end) = int_lit_end_at(bytes, inner) {
                let rp = skip_ws(bytes, lit_end);
                return bytes.get(rp) == Some(&b')');
            }
        }
    }
    false
}

fn parse_lhs_int_or_some_int(bytes: &[u8], op_start: usize) -> bool {
    let end = rskip_ws(bytes, op_start);
    if end == 0 {
        return false;
    }
    if bytes[end - 1] == b')' {
        // Check `Some(<int_lit>)`.
        let inner_end = rskip_ws(bytes, end - 1);
        let mut lit_end = inner_end;
        // Walk backwards across optional integer suffix and digits.
        while lit_end > 0 && (is_ident_byte(bytes[lit_end - 1])) {
            lit_end -= 1;
        }
        if int_lit_end_at(bytes, lit_end) == Some(inner_end) {
            let before_lit = rskip_ws(bytes, lit_end);
            if before_lit > 0 && bytes[before_lit - 1] == b'(' {
                let before_lp = rskip_ws(bytes, before_lit - 1);
                if before_lp >= 4
                    && &bytes[before_lp - 4..before_lp] == b"Some"
                    && (before_lp == 4 || !is_ident_byte(bytes[before_lp - 5]))
                {
                    return true;
                }
            }
        }
        return false;
    }

    // Plain trailing integer literal immediately before `op_start`.
    let mut tok_start = end;
    while tok_start > 0 && is_ident_byte(bytes[tok_start - 1]) {
        tok_start -= 1;
    }
    int_lit_end_at(bytes, tok_start) == Some(end)
}

fn starts_with_int_lit_at(bytes: &[u8], pos: usize) -> bool {
    int_lit_end_at(bytes, pos).is_some()
}

fn int_lit_end_at(bytes: &[u8], pos: usize) -> Option<usize> {
    parse_decimal_int_lit_at(bytes, pos).map(|(_, end)| end)
}

fn parse_rhs_simple_path_target_ident(bytes: &[u8], op_end: usize) -> Option<&'static str> {
    let n = bytes.len();
    let mut p = skip_ws(bytes, op_end);
    while p < n && matches!(bytes[p], b'&' | b'*') {
        p = skip_ws(bytes, p + 1);
    }
    let mut last_ident: Option<&str> = None;

    loop {
        p = skip_ws(bytes, p);
        if p >= n || !is_ident_byte(bytes[p]) || bytes[p].is_ascii_digit() {
            break;
        }
        let start = p;
        while p < n && is_ident_byte(bytes[p]) {
            p += 1;
        }
        last_ident = std::str::from_utf8(&bytes[start..p]).ok();
        let after_ident = skip_ws(bytes, p);
        if bytes.get(after_ident) == Some(&b'(') {
            let after_lp = skip_ws(bytes, after_ident + 1);
            if bytes.get(after_lp) == Some(&b')') {
                p = after_lp + 1;
                let after_call = skip_ws(bytes, p);
                if bytes.get(after_call) == Some(&b'.')
                    && bytes.get(after_call + 1) != Some(&b'.')
                {
                    p = after_call + 1;
                    continue;
                }
            }
            break;
        }
        if bytes.get(after_ident) == Some(&b'.') && bytes.get(after_ident + 1) != Some(&b'.') {
            p = after_ident + 1;
            continue;
        }
        if bytes.get(after_ident..after_ident + 2) == Some(b"::") {
            p = after_ident + 2;
            continue;
        }
        break;
    }

    last_ident.and_then(classify_target_ident)
}

fn scan_literal_cmps(
    bytes: &[u8],
    line_starts: &[usize],
    out: &mut BTreeMap<&'static str, Vec<usize>>,
) {
    let n = bytes.len();
    let mut i = 0usize;
    while i + 1 < n {
        let is_cmp = (bytes[i] == b'=' && bytes[i + 1] == b'=' && (i == 0 || bytes[i - 1] != b'='))
            || (bytes[i] == b'!' && bytes[i + 1] == b'=');
        if !is_cmp {
            i += 1;
            continue;
        }
        let op_start = i;
        let op_end = i + 2;
        if let Some(rule) = parse_lhs_target_ident(bytes, op_start) {
            if parse_rhs_int_or_some_int(bytes, op_end) {
                if let Some(vec) = out.get_mut(rule) {
                    vec.push(line_at(line_starts, op_start));
                }
                i = op_end;
                continue;
            }
        }
        if parse_lhs_int_or_some_int(bytes, op_start) {
            if let Some(rule) = parse_rhs_simple_path_target_ident(bytes, op_end) {
                if let Some(vec) = out.get_mut(rule) {
                    vec.push(line_at(line_starts, op_start));
                }
            }
        }
        i = op_end;
    }
}

fn scan_matches_group_literals(
    bytes: &[u8],
    line_starts: &[usize],
    int_lits: &[IntLit],
    out: &mut BTreeMap<&'static str, Vec<usize>>,
) {
    let n = bytes.len();
    let needle = b"matches";
    let mut i = 0usize;
    while i + needle.len() < n {
        if &bytes[i..i + needle.len()] == needle
            && (i == 0 || !is_ident_byte(bytes[i - 1]))
            && !is_ident_byte(bytes[i + needle.len()])
        {
            let p_bang = skip_ws(bytes, i + needle.len());
            if bytes.get(p_bang) != Some(&b'!') {
                i += needle.len();
                continue;
            }
            let p_open = skip_ws(bytes, p_bang + 1);
            let close_ch = match bytes.get(p_open) {
                Some(&b'(') => b')',
                Some(&b'[') => b']',
                Some(&b'{') => b'}',
                _ => {
                    i += needle.len();
                    continue;
                }
            };
            if let Some(close_pos) = find_matching_delim(bytes, p_open, close_ch) {
                let inner_start = p_open + 1;
                let inner_end = close_pos;
                if let Some(comma_pos) = find_top_level_comma(bytes, inner_start, inner_end) {
                    let scrutinee = &bytes[inner_start..comma_pos];
                    let pat_end = find_top_level_if(bytes, comma_pos + 1, inner_end).unwrap_or(inner_end);
                    let pat_start = comma_pos + 1;
                    let has_group_or_cat = contains_whole_word(scrutinee, b"group_id")
                        || contains_whole_word(scrutinee, b"category_id");
                    let pat_has_int = int_lits
                        .iter()
                        .any(|lit| lit.start >= pat_start && lit.end <= pat_end);
                    if has_group_or_cat && pat_has_int {
                        if let Some(vec) = out.get_mut(RULE_MATCHES_GROUP_LITERALS) {
                            vec.push(line_at(line_starts, i));
                        }
                    }
                }
                i = p_open + 1;
                continue;
            }
        }
        i += 1;
    }
}

fn find_matching_delim(bytes: &[u8], open_pos: usize, close_ch: u8) -> Option<usize> {
    let mut paren = 0usize;
    let mut bracket = 0usize;
    let mut brace = 0usize;
    let mut i = open_pos;
    while i < bytes.len() {
        match bytes[i] {
            b'(' => paren += 1,
            b')' => {
                if paren == 0 {
                    return None;
                }
                paren -= 1;
                if paren == 0 && bracket == 0 && brace == 0 && close_ch == b')' {
                    return Some(i);
                }
            }
            b'[' => bracket += 1,
            b']' => {
                if bracket == 0 {
                    return None;
                }
                bracket -= 1;
                if paren == 0 && bracket == 0 && brace == 0 && close_ch == b']' {
                    return Some(i);
                }
            }
            b'{' => brace += 1,
            b'}' => {
                if brace == 0 {
                    return None;
                }
                brace -= 1;
                if paren == 0 && bracket == 0 && brace == 0 && close_ch == b'}' {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn find_top_level_comma(bytes: &[u8], start: usize, end: usize) -> Option<usize> {
    let mut paren = 0usize;
    let mut bracket = 0usize;
    let mut brace = 0usize;
    let mut i = start;
    while i < end {
        match bytes[i] {
            b'(' => paren += 1,
            b')' => paren = paren.saturating_sub(1),
            b'[' => bracket += 1,
            b']' => bracket = bracket.saturating_sub(1),
            b'{' => brace += 1,
            b'}' => brace = brace.saturating_sub(1),
            b',' if paren == 0 && bracket == 0 && brace == 0 => return Some(i),
            _ => {}
        }
        i += 1;
    }
    None
}

fn find_top_level_if(bytes: &[u8], start: usize, end: usize) -> Option<usize> {
    let mut paren = 0usize;
    let mut bracket = 0usize;
    let mut brace = 0usize;
    let mut i = start;
    while i + 2 <= end {
        match bytes[i] {
            b'(' => paren += 1,
            b')' => paren = paren.saturating_sub(1),
            b'[' => bracket += 1,
            b']' => bracket = bracket.saturating_sub(1),
            b'{' => brace += 1,
            b'}' => brace = brace.saturating_sub(1),
            b'i' if paren == 0
                && bracket == 0
                && brace == 0
                && i + 2 <= end
                && bytes[i + 1] == b'f'
                && (i == start || !is_ident_byte(bytes[i - 1]))
                && (i + 2 == end || !is_ident_byte(bytes[i + 2])) =>
            {
                return Some(i);
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn contains_whole_word(haystack: &[u8], word: &[u8]) -> bool {
    if word.is_empty() || haystack.len() < word.len() {
        return false;
    }
    let mut i = 0usize;
    while i + word.len() <= haystack.len() {
        if &haystack[i..i + word.len()] == word
            && (i == 0 || !is_ident_byte(haystack[i - 1]))
            && (i + word.len() == haystack.len() || !is_ident_byte(haystack[i + word.len()]))
        {
            return true;
        }
        i += 1;
    }
    false
}

fn is_fitted_slot_range_tuple(start: u128, inclusive: bool, end: u128) -> bool {
    matches!(
        (start, inclusive, end),
        (11, true, 34)
            | (11, false, 35)
            | (11, true, 18)
            | (11, false, 19)
            | (19, true, 26)
            | (19, false, 27)
            | (27, true, 34)
            | (27, false, 35)
            | (92, true, 94)
            | (92, false, 95)
            | (92, true, 99)
            | (92, false, 100)
            | (125, true, 129)
            | (125, false, 130)
            | (125, true, 132)
            | (125, false, 133)
            | (159, true, 163)
            | (159, false, 164)
            | (164, true, 171)
            | (164, false, 172)
    )
}

fn is_npc_corp_range_tuple(start: u128, inclusive: bool, end: u128) -> bool {
    matches!(
        (start, inclusive, end),
        (1_000_000, true, 1_999_999) | (1_000_000, false, 2_000_000)
    )
}

fn scan_range_rules(
    bytes: &[u8],
    line_starts: &[usize],
    int_lits: &[IntLit],
    out: &mut BTreeMap<&'static str, Vec<usize>>,
) {
    for lhs in int_lits {
        let op_pos = skip_ws(bytes, lhs.end);
        if bytes.get(op_pos..op_pos + 2) != Some(b"..") {
            continue;
        }
        let (inclusive, rhs_search_start) = if bytes.get(op_pos + 2) == Some(&b'=') {
            (true, skip_ws(bytes, op_pos + 3))
        } else {
            (false, skip_ws(bytes, op_pos + 2))
        };
        let Some(rhs) = find_int_lit_starting_at(int_lits, rhs_search_start) else {
            continue;
        };
        if is_fitted_slot_range_tuple(lhs.value, inclusive, rhs.value) {
            if let Some(vec) = out.get_mut(RULE_FITTED_SLOT_LITERAL_RANGE) {
                vec.push(line_at(line_starts, lhs.start));
            }
        }
        if is_npc_corp_range_tuple(lhs.value, inclusive, rhs.value) {
            if let Some(vec) = out.get_mut(RULE_NPC_CORP_ID_LITERAL_RANGE) {
                vec.push(line_at(line_starts, lhs.start));
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AdjOp {
    Cmp,
    Range,
    MatchArm,
}

fn left_adjacent_op(bytes: &[u8], int_lits: &[IntLit], lit_start: usize) -> Option<(AdjOp, Option<u128>)> {
    let end = rskip_ws(bytes, lit_start);
    if end == 0 {
        return None;
    }
    if end >= 3 && &bytes[end - 3..end] == b"..=" {
        let prev_end = rskip_ws(bytes, end - 3);
        let prev_val = find_int_lit_ending_at(int_lits, prev_end).map(|l| l.value);
        return Some((AdjOp::Range, prev_val));
    }
    if end >= 2 && &bytes[end - 2..end] == b".." {
        let prev_end = rskip_ws(bytes, end - 2);
        let prev_val = find_int_lit_ending_at(int_lits, prev_end).map(|l| l.value);
        return Some((AdjOp::Range, prev_val));
    }
    if end >= 2 && matches!(&bytes[end - 2..end], b"==" | b"!=" | b"<=" | b">=") {
        return Some((AdjOp::Cmp, None));
    }
    if bytes[end - 1] == b'<' && (end < 2 || bytes[end - 2] != b'<') {
        return Some((AdjOp::Cmp, None));
    }
    if bytes[end - 1] == b'>' && (end < 2 || !matches!(bytes[end - 2], b'-' | b'=' | b'>')) {
        return Some((AdjOp::Cmp, None));
    }
    None
}

fn right_adjacent_op(bytes: &[u8], lit_end: usize) -> Option<AdjOp> {
    let p = skip_ws(bytes, lit_end);
    if p >= bytes.len() {
        return None;
    }
    if bytes.get(p..p + 2) == Some(b"..") {
        return Some(AdjOp::Range);
    }
    if bytes.get(p..p + 2) == Some(b"=>") {
        return Some(AdjOp::MatchArm);
    }
    if let Some(slice) = bytes.get(p..p + 2) {
        if matches!(slice, b"==" | b"!=" | b"<=" | b">=") {
            return Some(AdjOp::Cmp);
        }
    }
    if bytes[p] == b'<' && bytes.get(p + 1) != Some(&b'<') {
        return Some(AdjOp::Cmp);
    }
    if bytes[p] == b'>' && bytes.get(p + 1) != Some(&b'>') {
        return Some(AdjOp::Cmp);
    }
    None
}

fn is_system_threshold_val(val: u128) -> bool {
    matches!(val, 30_000_000 | 31_000_000 | 32_000_000 | 34_000_000)
}

fn scan_threshold_rules(
    bytes: &[u8],
    line_starts: &[usize],
    int_lits: &[IntLit],
    out: &mut BTreeMap<&'static str, Vec<usize>>,
) {
    for lit in int_lits {
        let left = left_adjacent_op(bytes, int_lits, lit.start);
        let right = right_adjacent_op(bytes, lit.end);
        let has_any = left.is_some() || right.is_some();
        if !has_any {
            continue;
        }
        let line = line_at(line_starts, lit.start);

        if is_system_threshold_val(lit.value) {
            // Avoid double-counting when a range pairs two target literals (e.g. `30_000_000..=34_000_000`).
            let paired_range_end = matches!(
                left,
                Some((AdjOp::Range, Some(prev))) if is_system_threshold_val(prev)
            );
            if !paired_range_end {
                if let Some(vec) = out.get_mut(RULE_SYSTEM_ID_LITERAL_RANGE) {
                    vec.push(line);
                }
            }
        }

        if lit.value == 1_000_000_000_000 {
            if let Some(vec) = out.get_mut(RULE_STRUCTURE_ID_THRESHOLD) {
                vec.push(line);
            }
        }

        if lit.value == 98_000_000 {
            if let Some(vec) = out.get_mut(RULE_PLAYER_CORP_ID_THRESHOLD) {
                vec.push(line);
            }
        } else if lit.value == 2_000_000 {
            // `1_000_000..2_000_000` belongs exclusively to `npc_corp_id_literal_range`;
            // any other adjacent cmp/range/match-arm on `2_000_000` is a corp threshold check.
            let is_npc_range_end = matches!(left, Some((AdjOp::Range, Some(1_000_000))));
            if !is_npc_range_end {
                if let Some(vec) = out.get_mut(RULE_PLAYER_CORP_ID_THRESHOLD) {
                    vec.push(line);
                }
            }
        }

        if lit.value == 60_000_000 {
            if let Some(vec) = out.get_mut(RULE_STATION_ID_LITERAL_RANGE) {
                vec.push(line);
            }
        } else if lit.value == 64_000_000 {
            let paired_with_60m = matches!(left, Some((AdjOp::Range, Some(60_000_000))));
            if !paired_with_60m {
                if let Some(vec) = out.get_mut(RULE_STATION_ID_LITERAL_RANGE) {
                    vec.push(line);
                }
            }
        }
    }
}

pub(crate) fn collect_cfg_test_module_targets(
    rel_unix: &str,
    raw: &str,
    targets: &mut BTreeSet<String>,
) {
    if !raw.contains("cfg") || !raw.contains("test") || !raw.contains("mod") {
        return;
    }
    let stripped = strip_rust_comments_and_literals(raw);
    let raw_bytes = raw.as_bytes();
    let bytes = stripped.as_bytes();
    let mod_base = external_module_base_dir(rel_unix);
    let file_dir = Path::new(rel_unix)
        .parent()
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .unwrap_or_default();

    let mut i = 0usize;
    while i + 1 < bytes.len() {
        if bytes[i] == b'#' && bytes[i + 1] == b'[' {
            let (has_cfg_test, path_override, after_attrs) =
                collect_contiguous_outer_attrs(bytes, raw_bytes, i);
            if has_cfg_test {
                if let Some((mod_name, end_pos)) = parse_external_mod_item(bytes, after_attrs) {
                    if let Some(explicit_path) = path_override {
                        // Under Rust's `#[path]` rules on an external `mod` item, `#[path = "..."]`
                        // resolves relative to the directory containing the declaring file (even
                        // for non-`mod.rs` files such as `services/station_structure.rs`).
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

fn collect_contiguous_outer_attrs(
    clean_bytes: &[u8],
    raw_bytes: &[u8],
    mut pos: usize,
) -> (bool, Option<String>, usize) {
    let mut has_cfg_test = false;
    let mut path_override: Option<String> = None;

    loop {
        pos = skip_ws(clean_bytes, pos);
        if pos + 1 < clean_bytes.len() && clean_bytes[pos] == b'#' && clean_bytes[pos + 1] == b'[' {
            let attr_start = pos;
            if find_cfg_test_attr_end(clean_bytes, attr_start).is_some() {
                has_cfg_test = true;
            }
            let attr_end = find_bracket_attr_end(clean_bytes, attr_start + 2);
            let slice_start = (attr_start + 2).min(raw_bytes.len());
            let slice_end = attr_end
                .saturating_sub(1)
                .min(raw_bytes.len())
                .max(slice_start);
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

fn find_bracket_attr_end(bytes: &[u8], mut pos: usize) -> usize {
    let mut depth = 1usize;
    while pos < bytes.len() && depth > 0 {
        if bytes[pos] == b'[' {
            depth += 1;
        } else if bytes[pos] == b']' {
            depth -= 1;
        }
        pos += 1;
    }
    pos
}

fn starts_with_word(bytes: &[u8], idx: usize, word: &[u8]) -> bool {
    if idx + word.len() > bytes.len() || &bytes[idx..idx + word.len()] != word {
        return false;
    }
    let left_ok = idx == 0 || !is_ident_byte(bytes[idx - 1]);
    let right_ok = idx + word.len() == bytes.len() || !is_ident_byte(bytes[idx + word.len()]);
    left_ok && right_ok
}

fn skip_visibility_prefix(bytes: &[u8], mut pos: usize) -> usize {
    pos = skip_ws(bytes, pos);
    if !starts_with_word(bytes, pos, b"pub") {
        return pos;
    }
    pos = skip_ws(bytes, pos + 3);
    if bytes.get(pos) == Some(&b'(') {
        let mut depth = 1usize;
        pos += 1;
        while pos < bytes.len() && depth > 0 {
            if bytes[pos] == b'(' {
                depth += 1;
            } else if bytes[pos] == b')' {
                depth -= 1;
            }
            pos += 1;
        }
    }
    pos
}

fn parse_external_mod_item(clean_bytes: &[u8], mut pos: usize) -> Option<(String, usize)> {
    pos = skip_visibility_prefix(clean_bytes, pos);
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
    if clean_bytes.get(semi) != Some(&b';') {
        return None;
    }
    Some((mod_name.to_string(), semi + 1))
}

fn extract_path_attr_value(raw_attr: &str) -> Option<String> {
    let compact = raw_attr.trim();
    let rest = compact.strip_prefix("path")?;
    if !rest
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_whitespace() || c == '=')
    {
        return None;
    }
    let after_key = rest.trim_start();
    let after_eq = after_key.strip_prefix('=')?;
    let rhs = after_eq.trim();
    rhs.strip_prefix("r\"")
        .and_then(|s| s.strip_suffix('"'))
        .or_else(|| rhs.strip_prefix('"').and_then(|s| s.strip_suffix('"')))
        .map(str::to_string)
}

fn external_module_base_dir(rel_unix: &str) -> String {
    let path = Path::new(rel_unix);
    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(rel_unix);
    let parent = path
        .parent()
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .unwrap_or_default();
    if matches!(file_name, "mod.rs" | "lib.rs" | "main.rs") {
        parent
    } else {
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        if parent.is_empty() {
            stem.to_string()
        } else {
            format!("{parent}/{stem}")
        }
    }
}

fn join_rel_unix(base: &str, sub: &str) -> String {
    let combined = if base.is_empty() {
        PathBuf::from(sub)
    } else {
        PathBuf::from(base).join(sub)
    };
    let mut parts: Vec<String> = Vec::new();
    for comp in combined.components() {
        match comp {
            Component::Normal(seg) => parts.push(seg.to_string_lossy().to_string()),
            Component::ParentDir => {
                parts.pop();
            }
            Component::CurDir | Component::RootDir | Component::Prefix(_) => {}
        }
    }
    parts.join("/")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

    fn temp_dir(label: &str) -> PathBuf {
        let id = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "evomu_classification_ratchet_{label}_{}_{id}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp test dir");
        dir
    }

    #[test]
    fn repo_classification_ratchet_matches_live_eve_server_src() {
        let _report = verify_repo_ratchet();
    }

    #[test]
    fn scanners_detect_all_nine_patterns_cleanly() {
        let src = r#"
pub fn bad_examples(
    group_id: u32,
    category_id: u32,
    type_id: u32,
    sys_id: u32,
    flag_id: u16,
    loc_id: i64,
    corp_id: i64,
) -> bool {
    struct ModHolder {
        group_id: Option<u32>,
    }
    let holder = ModHolder { group_id: Some(303) };
    let a = group_id == 53 || 55 != category_id || holder.group_id == Some(303);
    let b = type_id == 587 || 621 != type_id;
    let c = matches!(category_id, 6 | 65);
    let d = (31_000_000..32_000_000).contains(&sys_id) || sys_id >= 34_000_000;
    let e = (11..=34).contains(&flag_id) || matches!(flag_id, 125..=129);
    let f = loc_id >= 1_000_000_000_000;
    let g = corp_id >= 98_000_000 || corp_id < 2_000_000;
    let h = (60_000_000..64_000_000).contains(&loc_id) || loc_id >= 64_000_000;
    let i = (1_000_000..2_000_000).contains(&corp_id);
    a && b && c && d && e && f && g && h && i
}
"#;
        let clean = clean_non_test_source(src);
        let hits = scan_clean_source(&clean);

        assert_eq!(hits[RULE_GROUP_OR_CATEGORY_LITERAL_CMP].len(), 3);
        assert_eq!(hits[RULE_TYPE_ID_LITERAL_CMP].len(), 2);
        assert_eq!(hits[RULE_MATCHES_GROUP_LITERALS].len(), 1);
        assert_eq!(hits[RULE_SYSTEM_ID_LITERAL_RANGE].len(), 2);
        assert_eq!(hits[RULE_FITTED_SLOT_LITERAL_RANGE].len(), 2);
        assert_eq!(hits[RULE_STRUCTURE_ID_THRESHOLD].len(), 1);
        assert_eq!(hits[RULE_PLAYER_CORP_ID_THRESHOLD].len(), 2);
        assert_eq!(hits[RULE_STATION_ID_LITERAL_RANGE].len(), 2);
        assert_eq!(hits[RULE_NPC_CORP_ID_LITERAL_RANGE].len(), 1);
    }

    #[test]
    fn scanners_ignore_comments_strings_floats_non_id_consts_and_cfg_test_items() {
        let src = r#"
pub const BASE_ISK_CAP: i64 = 30_000_000;
pub const MAX_ISK_CAP: f64 = 1_000_000_000_000.0;
pub const DELAY_MS: f64 = 60_000_000.0;
pub const SAT_ADD_SEED: i64 = 1_000_000_000_000 + 42;

pub fn clean_examples(
    group_id: u32,
    spawn_group_id: u32,
    agent_type_id: u32,
    sys_id: u32,
    sde: &eve_sde::SdeRegistry,
) -> bool {
    // group_id == 53 && type_id == 587 && corp_id >= 98_000_000
    let _msg = "if group_id == 330 || sys_id >= 31_000_000 || loc >= 1_000_000_000_000";
    let ok = eve_sde::classification::is_weapon_group(sde, group_id)
        && spawn_group_id != 0
        && agent_type_id == 2
        && sys_id != BASE_ISK_CAP as u32
        && matches!(group_id, g if g > 0);
    ok
}

pub struct Live {
    #[cfg(test)]
    pub test_flag_range_ignored: bool,
    pub real: u32,
}

#[cfg(test)]
mod unit_tests {
    pub fn test_helper(group_id: u32, loc_id: i64) -> bool {
        group_id == 53 && loc_id >= 1_000_000_000_000 && (11..=34).contains(&11)
    }
}
"#;
        let clean = clean_non_test_source(src);
        let hits = scan_clean_source(&clean);
        for (rule, lines) in hits {
            assert!(
                lines.is_empty(),
                "rule {rule} falsely matched clean/comment/string/test source on lines {lines:?}"
            );
        }
    }

    #[test]
    fn ratchet_forbids_regressions_with_file_and_line_and_allows_shrinkage() {
        let dir = temp_dir("regressions");
        let target = dir.join("sample.rs");
        std::fs::write(
            &target,
            "pub fn f(group_id: u32, loc: i64) -> bool {\n    group_id == 53 && loc >= 1_000_000_000_000\n}\n",
        )
        .expect("write sample.rs");

        // Build zeroed ratchet to test exact `crates/eve-server/src/<file>:<line>` diagnostic.
        let mut rules = BTreeMap::new();
        for &key in &CLASSIFICATION_RATCHET_RULE_KEYS {
            rules.insert(
                key.to_string(),
                ClassificationRuleSpec {
                    zero_required: false,
                    owning_issue: 1544,
                    description: key.to_string(),
                    files: BTreeMap::new(),
                },
            );
        }
        let ratchet = ClassificationRatchet {
            version: 2,
            description: "test".to_string(),
            rules,
        };

        let err = ratchet
            .verify_dir(&dir)
            .expect_err("unratcheted literal IDs must fail verification");
        assert!(
            err.contains("crates/eve-server/src/sample.rs:2"),
            "failure must cite crates/eve-server/src/sample.rs:2, got:\n{err}"
        );

        // Now match baseline at 1 for those two rules, verify passing, then shrink source to 0 and
        // verify shrinkage is allowed (while `zero_required: true` forbids non-zero entries).
        let mut ratcheted = ratchet.clone();
        ratcheted
            .rules
            .get_mut(RULE_GROUP_OR_CATEGORY_LITERAL_CMP)
            .unwrap()
            .files
            .insert("crates/eve-server/src/sample.rs".to_string(), 1);
        ratcheted
            .rules
            .get_mut(RULE_STRUCTURE_ID_THRESHOLD)
            .unwrap()
            .files
            .insert("crates/eve-server/src/sample.rs".to_string(), 1);
        let pass_report = ratcheted
            .verify_dir(&dir)
            .expect("exact baseline must pass");
        assert_eq!(
            pass_report.per_rule_files[RULE_GROUP_OR_CATEGORY_LITERAL_CMP]
                .get("crates/eve-server/src/sample.rs"),
            Some(&1)
        );
        assert_eq!(
            pass_report.per_rule_files[RULE_STRUCTURE_ID_THRESHOLD]
                .get("crates/eve-server/src/sample.rs"),
            Some(&1)
        );

        std::fs::write(&target, "pub fn f() -> bool { true }\n").expect("shrink sample.rs");
        let shrunk_report = ratcheted
            .verify_dir(&dir)
            .expect("shrunk file must pass shrink-only verification");
        assert_eq!(shrunk_report.total_for_rule(RULE_GROUP_OR_CATEGORY_LITERAL_CMP), 0);
        assert_eq!(shrunk_report.total_for_rule(RULE_STRUCTURE_ID_THRESHOLD), 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scans_classification_rs_in_eve_server_and_resolves_cfg_test_path_attrs() {
        let dir = temp_dir("exclusions");
        std::fs::create_dir_all(dir.join("sub/host")).expect("mkdir sub/host");
        std::fs::write(
            dir.join("lib.rs"),
            "#[cfg(test)]\nmod external_test_mod;\npub mod sub;\n",
        )
        .expect("write lib.rs");
        std::fs::write(
            dir.join("external_test_mod.rs"),
            "pub fn test_only(group_id: u32) -> bool { group_id == 53 }\n",
        )
        .expect("write external_test_mod.rs");
        std::fs::write(
            dir.join("sub/host.rs"),
            concat!(
                "#[cfg(test)]\nmod sibling_shim;\n",
                "#[cfg(test)]\n#[path = \"non_test_suffix_after.rs\"]\nmod after_mod;\n",
                "#[path = \"../top_non_test_before.rs\"]\n#[cfg(test)]\nmod before_mod;\n",
            ),
        )
        .expect("write sub/host.rs");
        std::fs::write(
            dir.join("sub/host/sibling_shim.rs"),
            "pub fn shim(type_id: u32) -> bool { type_id == 587 }\n",
        )
        .expect("write sub/host/sibling_shim.rs");
        std::fs::write(
            dir.join("sub/non_test_suffix_after.rs"),
            "pub fn test_after(group_id: u32) -> bool { group_id == 53 }\n",
        )
        .expect("write sub/non_test_suffix_after.rs");
        std::fs::write(
            dir.join("top_non_test_before.rs"),
            "pub fn test_before(loc_id: i64) -> bool { loc_id >= 1_000_000_000_000 }\n",
        )
        .expect("write top_non_test_before.rs");
        // Files named `classification.rs` under `eve-server/src` must NOT be exempted.
        std::fs::write(
            dir.join("classification.rs"),
            "pub fn leaked1(group_id: u32) -> bool { group_id == 53 }\n",
        )
        .expect("write classification.rs");
        std::fs::write(
            dir.join("sub/classification.rs"),
            "pub fn leaked2(type_id: u32) -> bool { type_id == 587 }\n",
        )
        .expect("write sub/classification.rs");

        let report = scan_server_src_dir(&dir).expect("scan dir");
        assert_eq!(report.files_scanned, 4);
        assert_eq!(report.total_for_rule(RULE_GROUP_OR_CATEGORY_LITERAL_CMP), 1);
        assert_eq!(report.total_for_rule(RULE_TYPE_ID_LITERAL_CMP), 1);
        assert_eq!(report.total_for_rule(RULE_STRUCTURE_ID_THRESHOLD), 0);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
