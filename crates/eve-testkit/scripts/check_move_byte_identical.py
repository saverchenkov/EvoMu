#!/usr/bin/env python3
"""Byte-identical file-move gate for EvoMu crate splits (#1679).

Verifies that every moved/renamed file in a git commit range or move manifest
has byte-identical contents (exact SHA-256 match) modulo explicitly flagged
mechanical path or module-header rewrites (`path_attr`, `crate_prefix`,
`module_header`). Fails loudly (exit 1) on any unrequested semantic diff or
missing move endpoint.
"""

from __future__ import annotations

import argparse
import difflib
import fnmatch
import hashlib
import json
import re
import subprocess
import sys
from collections import Counter
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

from apply_move_manifest import load_manifest, normalize_repo_rel_path, validate_no_cycles

VALID_MECHANICAL_RULES = frozenset({"path_attr", "crate_prefix", "module_header"})

_PATH_ATTR_RE = re.compile(r'(#\s*\[\s*path\s*=\s*)"[^"]*"(\s*\])')
_NON_HEADER_START_RE = re.compile(
    r"^\s*(?:"
    r"#\s*\["
    r"|(?:pub(?:\s*\([^)]*\))?\s+)?(?:async\s+)?(?:unsafe\s+)?(?:extern\s+(?:\"[^\"]*\"\s+)?)?"
    r"(?:fn|struct|enum|union|trait|impl|const|static|type)\b"
    r"|(?:pub(?:\s*\([^)]*\))?\s+)?macro_rules\s*!"
    r"|(?:pub(?:\s*\([^)]*\))?\s+)?mod\s+(?:r#)?[A-Za-z_][A-Za-z0-9_]*\s*\{"
    r"|extern\s+(?:\"[^\"]*\"\s*)?\{"
    r"|(?:::)?(?:(?:r#)?[A-Za-z_][A-Za-z0-9_]*::)*(?:r#)?[A-Za-z_][A-Za-z0-9_]*\s*!\s*[\(\[\{]"
    r")"
)
_IDENT_RE = r"(?:r#)?[A-Za-z_][A-Za-z0-9_]*"
_USE_ITEM_RE = rf"{_IDENT_RE}(?:\s+as\s+{_IDENT_RE})?"
_USE_PUNCT_RE = r"(?:::|[{}*,])"
_HEADER_LINE_RE = re.compile(
    rf"^\s*(?:"
    rf"$"
    rf"|//.*"
    rf"|(?:pub(?:\s*\([^)]*\))?\s+)?mod\s+{_IDENT_RE}\s*;\s*(?://.*)?$"
    rf"|(?:pub(?:\s*\([^)]*\))?\s+)?use\s+(?:{_USE_PUNCT_RE}\s*)*{_USE_ITEM_RE}"
    rf"(?:(?:\s*{_USE_PUNCT_RE})+\s*{_USE_ITEM_RE})*(?:\s*{_USE_PUNCT_RE})*\s*(?:;\s*)?(?://.*)?$"
    rf"|(?:pub(?:\s*\([^)]*\))?\s+)?extern\s+crate\s+{_IDENT_RE}(?:\s+as\s+{_IDENT_RE})?\s*;\s*(?://.*)?$"
    rf")"
)
_USE_CONTINUATION_RE = re.compile(
    rf"^\s*(?:"
    rf"(?:{_USE_PUNCT_RE}\s*)*{_USE_ITEM_RE}(?:(?:\s*{_USE_PUNCT_RE})+\s*{_USE_ITEM_RE})*(?:\s*{_USE_PUNCT_RE})*"
    rf"|{_USE_PUNCT_RE}(?:\s*{_USE_PUNCT_RE})*"
    rf")?\s*(?:;\s*)?(?://.*)?$"
)


@dataclass(frozen=True)
class MoveSpec:
    old_path: str
    new_path: str
    allow_mechanical: bool = False
    mechanical_rules: tuple[str, ...] = ()
    source: str = "git"


@dataclass
class FileCheckResult:
    old_path: str
    new_path: str
    status: str  # byte_identical | mechanical_rewrite_ok | semantic_diff | missing_source | missing_dest | source_still_exists
    old_sha256: str | None = None
    new_sha256: str | None = None
    rules_used: list[str] = field(default_factory=list)
    detail: str = ""
    diff_preview: str = ""


def _run_git(repo: Path, args: list[str], *, check: bool = True) -> subprocess.CompletedProcess[bytes]:
    proc = subprocess.run(
        ["git", "-C", str(repo), *args],
        capture_output=True,
        check=False,
    )
    if check and proc.returncode != 0:
        stderr = proc.stderr.decode("utf-8", errors="replace").strip()
        raise RuntimeError(f"git {' '.join(args)} failed: {stderr}")
    return proc


def _git_blob_exists(repo: Path, ref: str, rel_path: str) -> bool:
    proc = _run_git(repo, ["cat-file", "-e", f"{ref}:{rel_path}"], check=False)
    return proc.returncode == 0


def _read_git_blob(repo: Path, ref: str, rel_path: str) -> bytes | None:
    if not _git_blob_exists(repo, ref, rel_path):
        return None
    proc = _run_git(repo, ["cat-file", "blob", f"{ref}:{rel_path}"])
    return proc.stdout


def _read_dest_bytes(repo: Path, head: str | None, rel_path: str, worktree: bool) -> bytes | None:
    if worktree:
        target = repo / rel_path
        return target.read_bytes() if target.is_file() else None
    assert head is not None
    return _read_git_blob(repo, head, rel_path)


def _dest_exists(repo: Path, head: str | None, rel_path: str, worktree: bool) -> bool:
    if worktree:
        return (repo / rel_path).is_file()
    assert head is not None
    return _git_blob_exists(repo, head, rel_path)


def load_move_specs(
    manifest_path: Path,
    fmt: str = "auto",
    *,
    allow_empty: bool = False,
) -> list[MoveSpec]:
    """Load move entries from JSON/TSV, preserving optional per-entry mechanical flags."""
    raw = manifest_path.read_text(encoding="utf-8")
    resolved_fmt = fmt
    if resolved_fmt == "auto":
        if manifest_path.suffix.lower() == ".json":
            resolved_fmt = "json"
        elif manifest_path.suffix.lower() in (".tsv", ".txt"):
            resolved_fmt = "tsv"
        else:
            resolved_fmt = "json" if raw.lstrip().startswith(("{", "[")) else "tsv"

    if resolved_fmt == "json":
        payload = json.loads(raw)
        if isinstance(payload, dict) and isinstance(payload.get("moves"), (list, dict)):
            payload = payload["moves"]
        if isinstance(payload, list) and all(isinstance(x, dict) for x in payload):
            specs: list[MoveSpec] = []
            seen_old: dict[str, str] = {}
            seen_new: dict[str, str] = {}
            for idx, item in enumerate(payload):
                raw_old = item.get("old_path") or item.get("old") or item.get("from") or item.get("src")
                raw_new = item.get("new_path") or item.get("new") or item.get("to") or item.get("dst")
                if not isinstance(raw_old, str) or not isinstance(raw_new, str):
                    raise ValueError(f"manifest row {idx} missing old_path/new_path")
                old_p = normalize_repo_rel_path(raw_old)
                new_p = normalize_repo_rel_path(raw_new)
                if old_p == new_p:
                    raise ValueError(f"manifest entry has identical old_path and new_path: {old_p}")
                if old_p in seen_old:
                    raise ValueError(f"duplicate manifest source path: {old_p}")
                if new_p in seen_new:
                    raise ValueError(f"duplicate manifest destination path: {new_p}")
                seen_old[old_p] = new_p
                seen_new[new_p] = old_p

                allow_mech = bool(item.get("allow_mechanical", False))
                raw_rules = item.get("mechanical_rules", ())
                if isinstance(raw_rules, str):
                    rules = tuple(r.strip() for r in raw_rules.split(",") if r.strip())
                elif isinstance(raw_rules, list):
                    rules = tuple(str(r).strip() for r in raw_rules if str(r).strip())
                else:
                    rules = ()
                unknown = set(rules) - VALID_MECHANICAL_RULES
                if unknown:
                    raise ValueError(f"manifest row {idx} has unknown mechanical_rules: {sorted(unknown)}")
                if rules:
                    allow_mech = True
                specs.append(
                    MoveSpec(
                        old_path=old_p,
                        new_path=new_p,
                        allow_mechanical=allow_mech,
                        mechanical_rules=rules,
                        source="manifest",
                    )
                )
            if not specs and not allow_empty:
                raise ValueError(f"manifest {manifest_path} contains zero move entries")
            validate_no_cycles(seen_old, context=f"manifest {manifest_path}")
            return sorted(specs, key=lambda s: s.old_path)

    mapping = load_manifest(manifest_path, fmt=resolved_fmt, allow_empty=allow_empty)
    return [MoveSpec(old_path=k, new_path=v, source="manifest") for k, v in mapping.items()]


def discover_git_moves(
    repo: Path,
    base: str,
    head: str | None,
    *,
    worktree: bool = False,
    pair_crate_subpaths: bool = True,
) -> list[MoveSpec]:
    """Discover moved/renamed files across a git diff (R* renames + unique crate subpath D/A pairs)."""
    cmd = ["diff", "-M20%", "--name-status", "-z", base]
    if not worktree:
        assert head is not None
        cmd.append(head)
    proc = _run_git(repo, cmd)
    tokens = [t.decode("utf-8", errors="surrogateescape") for t in proc.stdout.split(b"\x00") if t]

    moves: dict[str, MoveSpec] = {}
    deleted: list[str] = []
    added: list[str] = []

    i = 0
    while i < len(tokens):
        status = tokens[i]
        i += 1
        if status.startswith(("R", "C")):
            if i + 1 >= len(tokens):
                raise RuntimeError(f"malformed git diff -z output near {status!r}")
            old_p = normalize_repo_rel_path(tokens[i])
            new_p = normalize_repo_rel_path(tokens[i + 1])
            i += 2
            if status.startswith("R"):
                moves[old_p] = MoveSpec(old_path=old_p, new_path=new_p, source=f"git:{status}")
        else:
            if i >= len(tokens):
                raise RuntimeError(f"malformed git diff -z output near {status!r}")
            path_p = normalize_repo_rel_path(tokens[i])
            i += 1
            if status == "D":
                deleted.append(path_p)
            elif status == "A":
                added.append(path_p)

    if pair_crate_subpaths and deleted and added:
        # Pair low-similarity cross-crate moves (`crates/<c1>/src/<subpath>` D + `crates/<c2>/src/<subpath>` A)
        # when the subpath match is unique across deleted and added files.
        del_by_sub: dict[str, list[str]] = {}
        add_by_sub: dict[str, list[str]] = {}
        for d in deleted:
            m = re.match(r"^crates/[^/]+/(src/.+|tests/.+)$", d)
            if m:
                del_by_sub.setdefault(m.group(1), []).append(d)
        for a in added:
            m = re.match(r"^crates/[^/]+/(src/.+|tests/.+)$", a)
            if m:
                add_by_sub.setdefault(m.group(1), []).append(a)
        for sub, d_list in del_by_sub.items():
            a_list = add_by_sub.get(sub, [])
            if len(d_list) == 1 and len(a_list) == 1:
                old_p, new_p = d_list[0], a_list[0]
                if old_p not in moves:
                    moves[old_p] = MoveSpec(old_path=old_p, new_path=new_p, source="git:subpath_pair")

    return [moves[k] for k in sorted(moves)]


def _normalize_path_attr(line: str) -> str:
    return _PATH_ATTR_RE.sub(r'\1"<PATH>"\2', line)


def _apply_prefix_rewrites(line: str, prefix_rewrites: list[tuple[str, str]]) -> str:
    if not prefix_rewrites:
        return line
    ordered = sorted(prefix_rewrites, key=lambda kv: len(kv[0]), reverse=True)
    replacement_map = {old_pref: new_pref for old_pref, new_pref in ordered}
    parts = []
    for old_pref, _ in ordered:
        left = r"(?<![A-Za-z0-9_])" if (old_pref[0].isalnum() or old_pref[0] == "_") else ""
        right = r"(?![A-Za-z0-9_])" if (old_pref[-1].isalnum() or old_pref[-1] == "_") else ""
        parts.append(f"{left}{re.escape(old_pref)}{right}")
    pat = re.compile("|".join(parts))
    return pat.sub(lambda m: replacement_map[m.group(0)], line)


def _split_lines_keepends(text: str) -> list[str]:
    if not text:
        return []
    return re.findall(r"[^\r\n]*(?:\r\n|\r|\n)|[^\r\n]+", text)


def _line_eol(line: str) -> str:
    if line.endswith("\r\n"):
        return "\r\n"
    if line.endswith("\n"):
        return "\n"
    if line.endswith("\r"):
        return "\r"
    return ""


def _scan_string_or_char_literal(text: str, i: int) -> int | None:
    """If `text[i:]` begins a Rust string/raw-string/char/lifetime literal, return end index or -1 if unclosed."""
    n = len(text)
    prev_ident = i > 0 and (text[i - 1].isalnum() or text[i - 1] == "_")

    # Raw string literals: r#*"..."#*, br#*"..."#*, cr#*"..."#*
    if not prev_ident and (text[i] == "r" or text.startswith(("br", "cr"), i)):
        raw_start = i + (2 if text[i] in ("b", "c") else 1)
        j = raw_start
        while j < n and text[j] == "#":
            j += 1
        if j < n and text[j] == '"':
            close_seq = '"' + "#" * (j - raw_start)
            close_idx = text.find(close_seq, j + 1)
            return close_idx + len(close_seq) if close_idx >= 0 else -1

    # Standard / byte / C double-quoted strings: "...", b"...", c"..."
    if text[i] == '"' or (not prev_ident and text.startswith(('b"', 'c"'), i)):
        j = i + (2 if text[i] in ("b", "c") else 1)
        while j < n:
            c = text[j]
            if c == "\\":
                if j + 1 >= n:
                    return -1
                j += 2
            elif c == '"':
                return j + 1
            else:
                j += 1
        return -1

    # Char / byte literals ('...', b'...') or Rust lifetimes ('ident)
    if text[i] == "'" or (not prev_ident and text.startswith("b'", i)):
        q = i + (1 if text[i] == "b" else 0)
        if q + 1 < n and text[q + 1] == "\\":
            j = q + 2
            if j >= n:
                return -1
            j += 1
            while j < n and text[j] != "'":
                j += 1
            return j + 1 if j < n else -1
        if q + 2 < n and text[q + 1] != "'" and text[q + 2] == "'":
            return q + 3
        if text[i] == "'":
            m_lt = re.match(r"^'(?:r#)?[A-Za-z_][A-Za-z0-9_]*", text[i:])
            if m_lt:
                return i + len(m_lt.group(0))
        return -1

    return None


def _normalize_inner_attr(line: str) -> str | None:
    """Parse and normalize a single-line Rust `#![...]` inner attribute, stripping block comments."""
    m = re.match(r"^\s*#!\s*\[", line)
    if not m:
        return None
    i = m.end() - 1
    n = len(line)
    depth = 0
    comment_depth = 0
    end_bracket = -1
    out_chars: list[str] = []

    while i < n:
        ch = line[i]
        if comment_depth > 0:
            if line.startswith("/*", i):
                comment_depth += 1
                i += 2
            elif line.startswith("*/", i):
                comment_depth -= 1
                if comment_depth == 0 and end_bracket < 0:
                    out_chars.append(" ")
                i += 2
            else:
                i += 1
            continue

        if line.startswith("//", i):
            break
        if line.startswith("/*", i):
            comment_depth = 1
            i += 2
            continue

        if end_bracket >= 0:
            if ch.isspace():
                i += 1
                continue
            return None

        lit_end = _scan_string_or_char_literal(line, i)
        if lit_end is not None:
            if lit_end < 0:
                return None
            out_chars.append(line[i:lit_end])
            i = lit_end
            continue

        if ch == "[":
            depth += 1
            if depth > 1:
                out_chars.append(ch)
        elif ch == "]":
            depth -= 1
            if depth < 0:
                return None
            if depth == 0:
                end_bracket = i
            else:
                out_chars.append(ch)
        else:
            out_chars.append(ch)
        i += 1

    if end_bracket < 0 or comment_depth != 0:
        return None
    body = "".join(out_chars).strip()
    if not body:
        return None
    body = re.sub(r"\s+", " ", body)
    body = re.sub(r"\s*([(),:\[\]=])\s*", r"\1", body)
    return body


def _split_top_level_args(args_str: str) -> list[str]:
    items: list[str] = []
    cur: list[str] = []
    paren_depth = 0
    bracket_depth = 0
    i = 0
    n = len(args_str)
    while i < n:
        lit_end = _scan_string_or_char_literal(args_str, i)
        if lit_end is not None:
            if lit_end < 0:
                cur.append(args_str[i:])
                break
            cur.append(args_str[i:lit_end])
            i = lit_end
            continue
        ch = args_str[i]
        if ch == "(":
            paren_depth += 1
            cur.append(ch)
        elif ch == ")":
            paren_depth -= 1
            cur.append(ch)
        elif ch == "[":
            bracket_depth += 1
            cur.append(ch)
        elif ch == "]":
            bracket_depth -= 1
            cur.append(ch)
        elif ch == "," and paren_depth == 0 and bracket_depth == 0:
            item = "".join(cur).strip()
            if item:
                items.append(item)
            cur = []
        else:
            cur.append(ch)
        i += 1
    tail = "".join(cur).strip()
    if tail:
        items.append(tail)
    return items


def _strip_raw_ident_segments(ident_path: str) -> str:
    return "::".join(part.removeprefix("r#") for part in ident_path.split("::"))


def _collect_header_lint_state(
    header_lines: list[str],
) -> tuple[dict[str, Counter[str]], Counter[str]]:
    by_level: dict[str, Counter[str]] = {
        "forbid": Counter(),
        "deny": Counter(),
        "allow": Counter(),
        "warn": Counter(),
        "expect": Counter(),
    }
    cfg_attrs: Counter[str] = Counter()
    for ln in header_lines:
        attr = _normalize_inner_attr(ln.rstrip("\r\n"))
        if attr is None:
            continue
        attr = attr.removeprefix("r#")
        if attr.startswith(("cfg(", "cfg_attr(")):
            cfg_attrs[attr] += 1
            continue
        m = re.match(r"^(?:r#)?([A-Za-z_][A-Za-z0-9_]*)\((.*)\)$", attr)
        if not m:
            continue
        level, inner = m.group(1), m.group(2)
        if level not in by_level:
            continue
        for arg in _split_top_level_args(inner):
            norm_arg = _strip_raw_ident_segments(arg)
            if norm_arg.startswith("reason="):
                continue
            by_level[level][norm_arg] += 1
    return by_level, cfg_attrs


def _check_header_attr_invariants(old_header_lines: list[str], new_header_lines: list[str]) -> str | None:
    old_levels, old_cfg = _collect_header_lint_state(old_header_lines)
    new_levels, new_cfg = _collect_header_lint_state(new_header_lines)

    for lint, old_cnt in sorted(old_levels["forbid"].items()):
        if new_levels["forbid"].get(lint, 0) < old_cnt:
            return f"module_header cannot remove #![forbid({lint})]"
    for lint in ("unsafe_code", "warnings"):
        if new_levels["deny"].get(lint, 0) < old_levels["deny"].get(lint, 0):
            return f"module_header cannot remove #![deny({lint})]"

    for level in ("allow", "warn", "expect"):
        for lint in ("unsafe_code", "warnings"):
            if new_levels[level].get(lint, 0) > old_levels[level].get(lint, 0):
                return f"module_header cannot add #![{level}({lint})]"
    for attr, count in sorted(new_cfg.items()):
        if count > old_cfg.get(attr, 0):
            return f"module_header cannot add #![{attr}]"
    for attr, count in sorted(old_cfg.items()):
        if new_cfg.get(attr, 0) < count:
            return f"module_header cannot remove #![{attr}]"
    return None


def _module_header_end_index(lines: list[str]) -> int:
    """Return the exclusive line index of the complete, syntactically valid module header prefix."""
    last_complete = 0
    in_multiline_use = False
    use_brace_depth = 0
    for idx, raw_line in enumerate(lines):
        line = raw_line.rstrip("\r\n")
        stripped = line.strip()
        if in_multiline_use:
            if not stripped or stripped.startswith("//"):
                continue
            if _NON_HEADER_START_RE.match(line) or not _USE_CONTINUATION_RE.match(line):
                return last_complete
            code = re.sub(r"//.*", "", line).strip()
            for ch in code:
                if ch == "{":
                    use_brace_depth += 1
                elif ch == "}":
                    use_brace_depth -= 1
                    if use_brace_depth < 0:
                        return last_complete
            if ";" in code:
                if use_brace_depth != 0:
                    return last_complete
                in_multiline_use = False
                last_complete = idx + 1
            continue

        if re.match(r"^\s*#!\s*\[", line):
            if _normalize_inner_attr(line) is None:
                return last_complete
            last_complete = idx + 1
            continue

        if _NON_HEADER_START_RE.match(line) or not _HEADER_LINE_RE.match(line):
            return last_complete
        if not stripped or stripped.startswith("//"):
            last_complete = idx + 1
            continue
        if re.match(r"^\s*(?:pub(?:\s*\([^)]*\))?\s+)?use\b", line):
            code = re.sub(r"//.*", "", line).strip()
            for ch in code:
                if ch == "{":
                    use_brace_depth += 1
                elif ch == "}":
                    use_brace_depth -= 1
                    if use_brace_depth < 0:
                        return last_complete
            if ";" in code:
                if use_brace_depth != 0:
                    return last_complete
                last_complete = idx + 1
            else:
                if use_brace_depth == 0 and not code.endswith("::"):
                    return last_complete
                in_multiline_use = True
            continue
        last_complete = idx + 1
    return last_complete


def _check_mechanical_diff(
    old_bytes: bytes,
    new_bytes: bytes,
    rules: tuple[str, ...],
    prefix_rewrites: list[tuple[str, str]],
) -> tuple[bool, list[str], str]:
    """Return `(ok, rules_matched, reason_or_diff)` checking whether every hunk matches enabled rules."""
    try:
        old_text = old_bytes.decode("utf-8")
        new_text = new_bytes.decode("utf-8")
    except UnicodeDecodeError as exc:
        return False, [], f"non-UTF-8 file diff cannot be verified as mechanical Rust rewrite ({exc})"

    old_lines = _split_lines_keepends(old_text)
    new_lines = _split_lines_keepends(new_text)
    old_header_end = _module_header_end_index(old_lines)
    new_header_end = _module_header_end_index(new_lines)

    old_has_crlf = "\r\n" in old_text
    old_has_lf = "\n" in old_text.replace("\r\n", "")

    sm = difflib.SequenceMatcher(None, old_lines, new_lines, autojunk=False)
    matched_rules: list[str] = []
    disallowed_hunks: list[str] = []

    for tag, i1, i2, j1, j2 in sm.get_opcodes():
        if tag == "equal":
            continue
        old_hunk = old_lines[i1:i2]
        new_hunk = new_lines[j1:j2]

        hunk_ok = False
        if tag == "replace" and len(old_hunk) == len(new_hunk):
            # Try line-aligned path_attr and/or crate_prefix transforms.
            pair_ok = True
            used_for_hunk: set[str] = set()
            for o_ln, n_ln in zip(old_hunk, new_hunk):
                if o_ln == n_ln:
                    continue
                cand_o, cand_n = o_ln, n_ln
                line_rules: set[str] = set()
                if "path_attr" in rules:
                    norm_o = _normalize_path_attr(cand_o)
                    norm_n = _normalize_path_attr(cand_n)
                    if norm_o != cand_o or norm_n != cand_n:
                        cand_o, cand_n = norm_o, norm_n
                        line_rules.add("path_attr")
                        if cand_o == cand_n:
                            used_for_hunk.update(line_rules)
                            continue
                if "crate_prefix" in rules and prefix_rewrites:
                    rewritten = _apply_prefix_rewrites(cand_o, prefix_rewrites)
                    if rewritten != cand_o:
                        cand_o = rewritten
                        line_rules.add("crate_prefix")
                        if cand_o == cand_n:
                            used_for_hunk.update(line_rules)
                            continue
                pair_ok = False
                break
            if pair_ok:
                hunk_ok = True
                for r in sorted(used_for_hunk):
                    if r not in matched_rules:
                        matched_rules.append(r)

        if not hunk_ok and "module_header" in rules:
            only_eol_diff = (
                len(old_hunk) == len(new_hunk)
                and [ln.rstrip("\r\n") for ln in old_hunk] == [ln.rstrip("\r\n") for ln in new_hunk]
            )
            eol_mismatch = any(
                (ln.endswith("\r\n") and not old_has_crlf and old_has_lf)
                or (ln.endswith("\n") and not ln.endswith("\r\n") and not old_has_lf and old_has_crlf)
                for ln in new_hunk
            )
            if (
                not only_eol_diff
                and not eol_mismatch
                and i2 <= old_header_end
                and j2 <= new_header_end
            ):
                hunk_ok = True
                if "module_header" not in matched_rules:
                    matched_rules.append("module_header")

        if not hunk_ok:
            disallowed_hunks.append(
                f"disallowed {tag} at old:{i1 + 1}-{i2} / new:{j1 + 1}-{j2}"
            )

    if "module_header" in matched_rules:
        attr_err = _check_header_attr_invariants(old_lines[:old_header_end], new_lines[:new_header_end])
        if attr_err is not None:
            disallowed_hunks.append(attr_err)

    old_eof_eol = _line_eol(old_text)
    new_eof_eol = _line_eol(new_text)
    if not disallowed_hunks and old_eof_eol != new_eof_eol:
        disallowed_hunks.append("trailing newline changed")

    diff_preview = "\n".join(
        list(
            difflib.unified_diff(
                [ln.rstrip("\r\n") for ln in old_lines],
                [ln.rstrip("\r\n") for ln in new_lines],
                fromfile="old",
                tofile="new",
                lineterm="",
                n=2,
            )
        )[:40]
    )
    if disallowed_hunks:
        return False, matched_rules, "; ".join(disallowed_hunks) + ("\n" + diff_preview if diff_preview else "")
    return True, matched_rules, "all changed hunks match mechanical rewrite rules"


def verify_moves(
    repo: Path,
    base: str,
    head: str | None,
    *,
    worktree: bool = False,
    manifest_specs: list[MoveSpec] | None = None,
    strict_manifest: bool = False,
    require_pure_move: bool = False,
    allow_copy: bool = False,
    allow_mechanical_globs: list[str] | None = None,
    default_mechanical_rules: tuple[str, ...] = ("path_attr", "crate_prefix", "module_header"),
    prefix_rewrites: list[tuple[str, str]] | None = None,
) -> tuple[list[FileCheckResult], list[str]]:
    """Verify byte-identity (SHA-256) of moved files and return `(file_results, track_errors)`."""
    repo = repo.resolve()
    allow_globs = allow_mechanical_globs or []
    rewrites = prefix_rewrites or []
    track_errors: list[str] = []

    git_moves = discover_git_moves(repo, base, head, worktree=worktree)
    if manifest_specs is not None:
        specs = list(manifest_specs)
        if strict_manifest:
            manifest_pairs = {(s.old_path, s.new_path) for s in specs}
            extra = [
                f"{gm.old_path} -> {gm.new_path} ({gm.source})"
                for gm in git_moves
                if (gm.old_path, gm.new_path) not in manifest_pairs
            ]
            if extra:
                track_errors.append(
                    "git diff contains moved/renamed files outside --manifest: " + ", ".join(extra)
                )
    else:
        specs = git_moves

    if require_pure_move:
        cmd = ["diff", "--name-only", "-z", base]
        if not worktree:
            assert head is not None
            cmd.append(head)
        proc = _run_git(repo, cmd)
        touched = {
            normalize_repo_rel_path(t.decode("utf-8", errors="surrogateescape"))
            for t in proc.stdout.split(b"\x00")
            if t
        }
        allowed_touched = {s.old_path for s in specs} | {s.new_path for s in specs}
        unlisted = sorted(touched - allowed_touched)
        if unlisted:
            track_errors.append(
                f"--require-pure-move failed: non-move files modified ({len(unlisted)}): "
                + ", ".join(unlisted[:10])
            )

    dest_paths = {s.new_path for s in specs}
    results: list[FileCheckResult] = []
    for spec in specs:
        old_bytes = _read_git_blob(repo, base, spec.old_path)
        if old_bytes is None:
            results.append(
                FileCheckResult(
                    old_path=spec.old_path,
                    new_path=spec.new_path,
                    status="missing_source",
                    detail=f"source path {spec.old_path} not found at base {base}",
                )
            )
            continue

        new_bytes = _read_dest_bytes(repo, head, spec.new_path, worktree)
        if new_bytes is None:
            results.append(
                FileCheckResult(
                    old_path=spec.old_path,
                    new_path=spec.new_path,
                    status="missing_dest",
                    old_sha256=hashlib.sha256(old_bytes).hexdigest(),
                    detail=f"destination path {spec.new_path} not found at {'worktree' if worktree else head}",
                )
            )
            continue

        if not allow_copy and spec.old_path not in dest_paths and _dest_exists(repo, head, spec.old_path, worktree):
            results.append(
                FileCheckResult(
                    old_path=spec.old_path,
                    new_path=spec.new_path,
                    status="source_still_exists",
                    old_sha256=hashlib.sha256(old_bytes).hexdigest(),
                    new_sha256=hashlib.sha256(new_bytes).hexdigest(),
                    detail=f"source path {spec.old_path} still exists at destination (copy instead of move)",
                )
            )
            continue

        old_sha = hashlib.sha256(old_bytes).hexdigest()
        new_sha = hashlib.sha256(new_bytes).hexdigest()
        if old_sha == new_sha:
            results.append(
                FileCheckResult(
                    old_path=spec.old_path,
                    new_path=spec.new_path,
                    status="byte_identical",
                    old_sha256=old_sha,
                    new_sha256=new_sha,
                )
            )
            continue

        flagged = spec.allow_mechanical or any(
            fnmatch.fnmatch(spec.old_path, pat) or fnmatch.fnmatch(spec.new_path, pat)
            for pat in allow_globs
        )
        if not flagged:
            old_lines = old_bytes.decode("utf-8", errors="replace").splitlines()
            new_lines = new_bytes.decode("utf-8", errors="replace").splitlines()
            preview = "\n".join(
                list(difflib.unified_diff(old_lines, new_lines, fromfile=spec.old_path, tofile=spec.new_path, lineterm="", n=2))[:40]
            )
            results.append(
                FileCheckResult(
                    old_path=spec.old_path,
                    new_path=spec.new_path,
                    status="semantic_diff",
                    old_sha256=old_sha,
                    new_sha256=new_sha,
                    detail="SHA-256 mismatch on moved file without mechanical rewrite opt-in",
                    diff_preview=preview,
                )
            )
            continue

        rules = spec.mechanical_rules or default_mechanical_rules
        mech_ok, rules_used, detail = _check_mechanical_diff(old_bytes, new_bytes, rules, rewrites)
        if mech_ok:
            results.append(
                FileCheckResult(
                    old_path=spec.old_path,
                    new_path=spec.new_path,
                    status="mechanical_rewrite_ok",
                    old_sha256=old_sha,
                    new_sha256=new_sha,
                    rules_used=rules_used,
                    detail=detail,
                )
            )
        else:
            results.append(
                FileCheckResult(
                    old_path=spec.old_path,
                    new_path=spec.new_path,
                    status="semantic_diff",
                    old_sha256=old_sha,
                    new_sha256=new_sha,
                    rules_used=rules_used,
                    detail=detail,
                )
            )

    return results, track_errors


def _parse_range(commit_range: str, repo: Path | None = None) -> tuple[str, str]:
    if "..." in commit_range:
        parts = commit_range.split("...", 1)
        if not parts[0] or not parts[1] or ".." in parts[0] or ".." in parts[1]:
            raise ValueError(f"invalid --range: {commit_range!r}")
        if repo is None:
            raise ValueError(f"git repository path is required to resolve three-dot range {commit_range!r}")
        proc = _run_git(repo, ["merge-base", parts[0], parts[1]])
        merge_base = proc.stdout.decode("utf-8", errors="replace").strip().splitlines()
        if not merge_base or not merge_base[0].strip():
            raise RuntimeError(f"git merge-base {parts[0]} {parts[1]} returned empty output")
        return merge_base[0].strip(), parts[1]
    elif ".." in commit_range:
        parts = commit_range.split("..", 1)
    else:
        raise ValueError(f"--range must be formatted as <base>..<head> or <base>...<head>, got {commit_range!r}")
    if not parts[0] or not parts[1] or ".." in parts[1]:
        raise ValueError(f"invalid --range: {commit_range!r}")
    return parts[0], parts[1]


def _parse_prefix_rewrite(spec: str) -> tuple[str, str]:
    if "=" not in spec:
        raise ValueError(f"--rewrite-prefix must be OLD=NEW, got {spec!r}")
    old_p, new_p = spec.split("=", 1)
    if not old_p or not new_p or old_p == new_p:
        raise ValueError(f"invalid --rewrite-prefix: {spec!r}")
    return old_p, new_p


def build_arg_parser() -> argparse.ArgumentParser:
    ap = argparse.ArgumentParser(
        description="Verify that every moved/renamed file in a git range or move manifest is SHA-256 byte-identical."
    )
    ap.add_argument("--repo", type=Path, default=Path("."), help="Git repository root (default: .)")
    ap.add_argument("--base", default=None, help="Base git ref/SHA (required unless --range is used)")
    ap.add_argument("--head", default="HEAD", help="Head git ref/SHA (default: HEAD)")
    ap.add_argument("--range", dest="commit_range", default=None, help="Git commit range <base>..<head> or <base>...<head>")
    ap.add_argument("--worktree", action="store_true", help="Compare --base against current working tree on disk")
    ap.add_argument("--manifest", type=Path, default=None, help="Optional JSON or TSV move manifest")
    ap.add_argument("--format", choices=("auto", "json", "tsv"), default="auto", help="Manifest format (default: auto)")
    ap.add_argument("--strict-manifest", action="store_true", help="Fail if git diff contains moves absent from --manifest")
    ap.add_argument("--require-pure-move", action="store_true", help="Fail if any non-move file was touched in the diff")
    ap.add_argument("--require-moves", action="store_true", help="Fail if zero moved files were found")
    ap.add_argument("--allow-copy", action="store_true", help="Allow source file to remain present at destination")
    ap.add_argument(
        "--allow-mechanical",
        action="append",
        default=[],
        help="Path or fnmatch glob explicitly allowed to have mechanical path/header rewrites",
    )
    ap.add_argument(
        "--mechanical-rules",
        default="path_attr,crate_prefix,module_header",
        help="Comma-separated mechanical rules allowed when flagged (path_attr,crate_prefix,module_header)",
    )
    ap.add_argument(
        "--rewrite-prefix",
        action="append",
        default=[],
        help="Allowed Rust path prefix rewrite OLD=NEW when crate_prefix rule is active",
    )
    ap.add_argument("--json", action="store_true", help="Emit JSON report to stdout")
    return ap


def main(argv: list[str] | None = None) -> int:
    args = build_arg_parser().parse_args(argv)
    try:
        if args.commit_range and args.base:
            raise ValueError("pass either --range or --base, not both")
        if args.commit_range:
            if args.worktree:
                raise ValueError("--worktree cannot be combined with --range")
            base, head = _parse_range(args.commit_range, repo=args.repo)
        else:
            if not args.base:
                raise ValueError("must specify --base <ref> or --range <base>..<head> or <base>...<head>")
            base, head = args.base, None if args.worktree else args.head

        raw_rules = tuple(r.strip() for r in args.mechanical_rules.split(",") if r.strip())
        unknown = set(raw_rules) - VALID_MECHANICAL_RULES
        if unknown:
            raise ValueError(f"unknown mechanical rules: {sorted(unknown)}")
        rewrites = [_parse_prefix_rewrite(item) for item in args.rewrite_prefix]
        manifest_specs = load_move_specs(args.manifest, fmt=args.format) if args.manifest else None

        results, track_errors = verify_moves(
            args.repo,
            base,
            head,
            worktree=args.worktree,
            manifest_specs=manifest_specs,
            strict_manifest=args.strict_manifest,
            require_pure_move=args.require_pure_move,
            allow_copy=args.allow_copy,
            allow_mechanical_globs=args.allow_mechanical,
            default_mechanical_rules=raw_rules,
            prefix_rewrites=rewrites,
        )
        if args.require_moves and not results:
            track_errors.append("--require-moves failed: zero moved files found")
    except (OSError, ValueError, RuntimeError, json.JSONDecodeError) as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 2

    failures = [r for r in results if r.status not in ("byte_identical", "mechanical_rewrite_ok")]
    passed = len(results) - len(failures)
    ok = not failures and not track_errors

    if args.json:
        payload = {
            "ok": ok,
            "total_moves": len(results),
            "passed": passed,
            "failed": len(failures),
            "track_errors": track_errors,
            "files": [
                {
                    "old_path": r.old_path,
                    "new_path": r.new_path,
                    "status": r.status,
                    "old_sha256": r.old_sha256,
                    "new_sha256": r.new_sha256,
                    "rules_used": r.rules_used,
                    "detail": r.detail,
                }
                for r in results
            ],
        }
        print(json.dumps(payload, indent=2))
    else:
        print(
            f"byte-identical-move-gate: {passed}/{len(results)} moves OK, "
            f"{len(failures)} failed, {len(track_errors)} track errors"
        )
        for err in track_errors:
            print(f"  TRACK ERROR: {err}")
        for r in results:
            if r.status == "byte_identical":
                print(f"  OK   {r.old_path} -> {r.new_path} (sha256={r.new_sha256[:12]})")
            elif r.status == "mechanical_rewrite_ok":
                print(
                    f"  MECH {r.old_path} -> {r.new_path} (rules={','.join(r.rules_used) or 'none'})"
                )
            else:
                print(f"  FAIL {r.old_path} -> {r.new_path} [{r.status}]: {r.detail}")
                if r.diff_preview:
                    print(r.diff_preview)

    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
