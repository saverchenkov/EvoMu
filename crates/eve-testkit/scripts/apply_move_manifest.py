#!/usr/bin/env python3
"""Deterministic move-manifest path rewriter for EvoMu crate splits (#1679).

Reads a JSON or TSV move manifest (`old_path -> new_path`) and rewrites
repo-relative file paths across ratchet JSONs, lock-rank ratchets, catalogues,
audit rows, and documentation deterministically.

By default, modifies nothing under `.agents/` unless `--include-agents` or
explicit `--targets` paths are provided. Supports `--check` (exits 1 if any
pending rewrites exist without modifying disk) and `--dry-run` (exits 0 while
previewing planned changes without modifying disk).
"""

from __future__ import annotations

import argparse
import json
import re
import sys
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

# Left boundary allows start-of-string, whitespace, punctuation, `./`, or `../` prefixes
# without matching nested subpaths like `other/crates/...`.
_LEFT_BOUNDARY = r"""(?:(?<=^)|(?<=[\s"'`(\[<,;=:])|(?<=\./)|(?<=\.\./))"""
_RIGHT_BOUNDARY = r"""(?=$|[\s"'`)\]>#,;:]|::|\.(?:$|\s|["')\]`]))"""

_SERVER_SRC_REL_RATCHETS = frozenset(
    {
        "arch_debt_ratchet.json",
        "classification_ratchet.json",
        "full_table_walk_ratchet.json",
        "system_lifecycle_ratchet.json",
        "untyped_user_error_ratchet.json",
    }
)
_SERVER_SERVICES_REL_RATCHETS = frozenset({"quantity_cast_ratchet.json"})
_CLIENT_COMPAT_RATCHETS = frozenset({"client_compat_ratchet.json"})
_PROCESS_GLOBAL_RATCHETS = frozenset({"process_global_ratchet.json"})
_SERVER_IT_PREFIXES = (
    "crates/eve-server/tests/it/",
    "crates/eve-server-it/tests/it/",
)


@dataclass
class RewriteResult:
    path: str
    changed: bool
    replacements: int
    details: list[str] = field(default_factory=list)


def normalize_repo_rel_path(raw: str) -> str:
    """Normalize and validate a repo-relative POSIX path."""
    cleaned = raw.strip().replace("\\", "/")
    while cleaned.startswith("./"):
        cleaned = cleaned[2:]
    if not cleaned:
        raise ValueError("move manifest path must not be empty")
    if cleaned.startswith("/") or re.match(r"^[A-Za-z]:/", cleaned):
        raise ValueError(f"move manifest path must be repo-relative, got {raw!r}")
    if cleaned.endswith("/"):
        raise ValueError(f"move manifest expects file paths, not directory {raw!r}")
    parts = cleaned.split("/")
    if any(part in ("", ".", "..") for part in parts):
        raise ValueError(f"move manifest path contains invalid segments: {raw!r}")
    return "/".join(parts)


def validate_no_cycles(mapping: dict[str, str], context: str = "manifest") -> None:
    """Reject directed cycles (`A -> B -> ... -> A`) in a move mapping."""
    state: dict[str, int] = {}  # 1 = visiting, 2 = done
    for start in mapping:
        if state.get(start) == 2:
            continue
        path: list[str] = []
        pos: dict[str, int] = {}
        cur: str | None = start
        while cur is not None and cur in mapping:
            st = state.get(cur)
            if st == 2:
                break
            if st == 1:
                cycle_start = pos[cur]
                cycle_str = " -> ".join(path[cycle_start:] + [cur])
                raise ValueError(f"{context} contains move cycle: {cycle_str}")
            state[cur] = 1
            pos[cur] = len(path)
            path.append(cur)
            cur = mapping[cur]
        for node in path:
            state[node] = 2


def load_manifest(manifest_path: Path, fmt: str = "auto", allow_empty: bool = False) -> dict[str, str]:
    """Load and validate an `old_path -> new_path` mapping from JSON or TSV."""
    raw = manifest_path.read_text(encoding="utf-8")
    resolved_fmt = fmt
    if resolved_fmt == "auto":
        suffix = manifest_path.suffix.lower()
        if suffix == ".json":
            resolved_fmt = "json"
        elif suffix in (".tsv", ".txt"):
            resolved_fmt = "tsv"
        else:
            stripped = raw.lstrip()
            resolved_fmt = "json" if stripped.startswith(("{", "[")) else "tsv"

    pairs: list[tuple[str, str]] = []
    if resolved_fmt == "json":
        payload = json.loads(raw)
        if isinstance(payload, dict) and isinstance(payload.get("moves"), (list, dict)):
            payload = payload["moves"]
        if isinstance(payload, dict):
            for k, v in payload.items():
                if not isinstance(k, str) or not isinstance(v, str):
                    raise ValueError(f"JSON object manifest must map string->string, got {k!r}: {v!r}")
                pairs.append((k, v))
        elif isinstance(payload, list):
            for idx, item in enumerate(payload):
                if isinstance(item, (list, tuple)) and len(item) >= 2:
                    if not isinstance(item[0], str) or not isinstance(item[1], str):
                        raise ValueError(f"manifest row {idx} must contain strings")
                    pairs.append((item[0], item[1]))
                elif isinstance(item, dict):
                    old_val = (
                        item.get("old_path")
                        or item.get("old")
                        or item.get("from")
                        or item.get("src")
                    )
                    new_val = (
                        item.get("new_path")
                        or item.get("new")
                        or item.get("to")
                        or item.get("dst")
                    )
                    if not isinstance(old_val, str) or not isinstance(new_val, str):
                        raise ValueError(f"manifest row {idx} missing old_path/new_path strings: {item!r}")
                    pairs.append((old_val, new_val))
                else:
                    raise ValueError(f"unsupported manifest list entry at index {idx}: {item!r}")
        else:
            raise ValueError(f"unsupported JSON manifest root type: {type(payload).__name__}")
    elif resolved_fmt == "tsv":
        for lineno, line in enumerate(raw.splitlines(), start=1):
            stripped = line.strip()
            if not stripped or stripped.startswith("#"):
                continue
            cols = line.split("\t")
            if len(cols) < 2:
                raise ValueError(f"{manifest_path}:{lineno}: expected at least 2 tab-separated columns")
            pairs.append((cols[0], cols[1]))
    else:
        raise ValueError(f"unsupported manifest format {fmt!r}")

    mapping: dict[str, str] = {}
    reverse: dict[str, str] = {}
    for raw_old, raw_new in pairs:
        old_p = normalize_repo_rel_path(raw_old)
        new_p = normalize_repo_rel_path(raw_new)
        if old_p == new_p:
            raise ValueError(f"manifest entry has identical old_path and new_path: {old_p}")
        if old_p in mapping and mapping[old_p] != new_p:
            raise ValueError(
                f"conflicting manifest mappings for {old_p}: {mapping[old_p]!r} vs {new_p!r}"
            )
        if new_p in reverse and reverse[new_p] != old_p:
            raise ValueError(
                f"duplicate destination path {new_p} mapped from both {reverse[new_p]!r} and {old_p!r}"
            )
        mapping[old_p] = new_p
        reverse[new_p] = old_p

    if not mapping and not allow_empty:
        raise ValueError(f"manifest {manifest_path} contains zero move entries")
    validate_no_cycles(mapping, context=f"manifest {manifest_path}")
    return dict(sorted(mapping.items()))


def compile_path_regex(mapping: dict[str, str]) -> re.Pattern[str] | None:
    """Compile a single-pass alternation regex matching longest old_paths first."""
    if not mapping:
        return None
    alts = "|".join(re.escape(k) for k in sorted(mapping, key=len, reverse=True))
    return re.compile(f"{_LEFT_BOUNDARY}({alts}){_RIGHT_BOUNDARY}")


def rewrite_text_paths(text: str, mapping: dict[str, str], pattern: re.Pattern[str] | None) -> tuple[str, int]:
    """Single-pass simultaneous replacement of repo-relative paths on path boundaries."""
    if pattern is None:
        return text, 0
    count = 0

    def _sub(match: re.Match[str]) -> str:
        nonlocal count
        old_p = match.group(1)
        count += 1
        return mapping[old_p]

    new_text = pattern.sub(_sub, text)
    return new_text, count


def _resolve_ratchet_key(
    key: str,
    mapping: dict[str, str],
    mode: str,
    force_repo_relative: bool,
) -> tuple[str, bool]:
    """Resolve a ratchet file key (`repo_rel`, `server_src_rel`, `services_rel`, or `it_rel`)."""
    if key in mapping:
        return mapping[key], True

    if mode == "server_src_rel" and not key.startswith("crates/"):
        full_old = f"crates/eve-server/src/{key}"
        if full_old in mapping:
            full_new = mapping[full_old]
            if not force_repo_relative and full_new.startswith("crates/eve-server/src/"):
                return full_new[len("crates/eve-server/src/") :], True
            return full_new, True
    elif mode == "services_rel" and not key.startswith("crates/"):
        full_old = f"crates/eve-server/src/services/{key}"
        if full_old in mapping:
            full_new = mapping[full_old]
            if not force_repo_relative and full_new.startswith("crates/eve-server/src/services/"):
                return full_new[len("crates/eve-server/src/services/") :], True
            return full_new, True
    elif mode == "it_rel" and not key.startswith("crates/"):
        for old_prefix in _SERVER_IT_PREFIXES:
            full_old = f"{old_prefix}{key}"
            if full_old in mapping:
                full_new = mapping[full_old]
                if not force_repo_relative:
                    for new_prefix in _SERVER_IT_PREFIXES:
                        if full_new.startswith(new_prefix):
                            stripped = full_new[len(new_prefix) :]
                            return stripped, stripped != key
                return full_new, full_new != key

    return key, False


def _rewrite_files_dict(
    files_dict: dict[str, Any],
    mapping: dict[str, str],
    mode: str,
    force_repo_relative: bool,
    context_label: str,
) -> tuple[dict[str, Any], int]:
    """Rewrite all keys of a ratchet `files` mapping deterministically, rejecting collisions."""
    rewritten: dict[str, Any] = {}
    changes = 0
    for key, val in files_dict.items():
        new_key, changed = _resolve_ratchet_key(key, mapping, mode, force_repo_relative)
        if changed:
            changes += 1
        if new_key in rewritten:
            raise ValueError(
                f"{context_label}: key collision rewriting {key!r} -> {new_key!r}"
            )
        rewritten[new_key] = val
    if changes > 0:
        return {k: rewritten[k] for k in sorted(rewritten)}, changes
    return files_dict, 0


def _rewrite_json_generic(
    node: Any,
    mapping: dict[str, str],
    pattern: re.Pattern[str] | None,
    context_label: str,
) -> tuple[Any, int]:
    """Recursively rewrite JSON dict keys (exact path) and string values (path-boundary regex)."""
    if isinstance(node, str):
        return rewrite_text_paths(node, mapping, pattern)
    if isinstance(node, list):
        total = 0
        out: list[Any] = []
        for item in node:
            new_item, c = _rewrite_json_generic(item, mapping, pattern, context_label)
            total += c
            out.append(new_item)
        return (out, total) if total > 0 else (node, 0)
    if isinstance(node, dict):
        total = 0
        key_changes = 0
        out_dict: dict[str, Any] = {}
        for k, v in node.items():
            new_k = mapping.get(k, k)
            if new_k != k:
                key_changes += 1
                total += 1
            if new_k in out_dict:
                raise ValueError(f"{context_label}: JSON dict key collision on {new_k!r}")
            new_v, vc = _rewrite_json_generic(v, mapping, pattern, f"{context_label}.{new_k}")
            total += vc
            out_dict[new_k] = new_v
        if total == 0:
            return node, 0
        if key_changes > 0 and all(k in mapping.values() or k.startswith("crates/") for k in out_dict):
            out_dict = {k: out_dict[k] for k in sorted(out_dict)}
        return out_dict, total
    return node, 0


def _rewrite_dict_excluding(
    obj: dict[str, Any],
    excluded_keys: set[str],
    mapping: dict[str, str],
    pattern: re.Pattern[str] | None,
    context_label: str,
) -> tuple[dict[str, Any], int]:
    """Run `_rewrite_json_generic` over keys of `obj` not in `excluded_keys`, preserving key order."""
    total = 0
    out: dict[str, Any] = {}
    for k, v in obj.items():
        if k in excluded_keys:
            out[k] = v
            continue
        new_k = mapping.get(k, k)
        if new_k != k:
            total += 1
        if new_k in out:
            raise ValueError(f"{context_label}: JSON dict key collision on {new_k!r}")
        new_v, vc = _rewrite_json_generic(v, mapping, pattern, f"{context_label}.{new_k}")
        total += vc
        out[new_k] = new_v
    return (out, total) if total > 0 else (obj, 0)


def rewrite_json_document(
    rel_path: str,
    raw_text: str,
    mapping: dict[str, str],
    pattern: re.Pattern[str] | None,
    force_repo_relative: bool = False,
) -> tuple[str, int, list[str]]:
    """Rewrite a ratchet, catalogue, or audit-row JSON document deterministically."""
    data = json.loads(raw_text)
    filename = Path(rel_path).name
    details: list[str] = []
    changes = 0

    if isinstance(data, dict) and filename in _PROCESS_GLOBAL_RATCHETS and isinstance(data.get("declarations"), list):
        new_decls = []
        for idx, decl in enumerate(data["declarations"]):
            if isinstance(decl, dict) and "crate_name" in decl and "rel_file" in decl:
                crate_name = decl["crate_name"]
                rel_file = decl["rel_file"]
                full_old = f"crates/{crate_name}/src/{rel_file}"
                if full_old in mapping:
                    full_new = mapping[full_old]
                    m = re.match(r"^crates/([^/]+)/src/(.+)$", full_new)
                    if not m:
                        raise ValueError(
                            f"{rel_path}: declaration[{idx}] destination {full_new!r} "
                            f"is not under crates/<crate>/src/"
                        )
                    updated = dict(decl)
                    updated["crate_name"] = m.group(1)
                    updated["rel_file"] = m.group(2)
                    new_decls.append(updated)
                    changes += 1
                    details.append(f"declaration {full_old} -> {full_new}")
                    continue
            new_decls.append(decl)
        if changes > 0:
            seen_decl_keys: set[tuple[str, str, str]] = set()
            for decl in new_decls:
                if isinstance(decl, dict):
                    decl_key = (
                        str(decl.get("crate_name", "")),
                        str(decl.get("rel_file", "")),
                        str(decl.get("symbol", "")),
                    )
                    if decl_key in seen_decl_keys:
                        raise ValueError(
                            f"{rel_path}: duplicate declaration key after rewrite: {decl_key!r}"
                        )
                    seen_decl_keys.add(decl_key)
            new_decls.sort(
                key=lambda decl: (
                    str(decl.get("crate_name", "")),
                    str(decl.get("rel_file", "")),
                    str(decl.get("symbol", "")),
                )
                if isinstance(decl, dict)
                else ("", "", "")
            )
            data = dict(data)
            data["declarations"] = new_decls
        data, extra = _rewrite_dict_excluding(data, {"declarations"}, mapping, pattern, rel_path)
        changes += extra
    elif isinstance(data, dict) and filename in _CLIENT_COMPAT_RATCHETS:
        data = dict(data)
        field_modes = (
            ("allowed_it_dispatch_rpc_files", "it_rel"),
            ("allowed_service_caller_trace_files", "server_src_rel"),
        )
        for list_field, field_mode in field_modes:
            entries = data.get(list_field)
            if isinstance(entries, list):
                new_entries: list[str] = []
                list_changed = 0
                for item in entries:
                    if isinstance(item, str):
                        new_item, item_changed = _resolve_ratchet_key(
                            item, mapping, field_mode, force_repo_relative
                        )
                        if item_changed:
                            list_changed += 1
                            details.append(f"{list_field}: {item} -> {new_item}")
                        if new_item in new_entries:
                            raise ValueError(
                                f"{rel_path}.{list_field}: duplicate entry after rewrite: {new_item!r}"
                            )
                        new_entries.append(new_item)
                    else:
                        new_entries.append(item)
                if list_changed > 0:
                    data[list_field] = sorted(new_entries)
                    changes += list_changed
        data, extra = _rewrite_dict_excluding(
            data,
            {"allowed_it_dispatch_rpc_files", "allowed_service_caller_trace_files"},
            mapping,
            pattern,
            rel_path,
        )
        changes += extra
    elif isinstance(data, dict) and (
        filename in _SERVER_SRC_REL_RATCHETS or filename in _SERVER_SERVICES_REL_RATCHETS
    ):
        mode = "server_src_rel" if filename in _SERVER_SRC_REL_RATCHETS else "services_rel"
        data = dict(data)
        excluded_top: set[str] = set()
        for container_key in ("patterns", "rules"):
            container = data.get(container_key)
            if isinstance(container, dict):
                excluded_top.add(container_key)
                new_container = dict(container)
                for bucket_name, bucket_val in container.items():
                    if isinstance(bucket_val, dict):
                        updated_bucket = dict(bucket_val)
                        bucket_excluded: set[str] = set()
                        if isinstance(bucket_val.get("files"), dict):
                            bucket_excluded.add("files")
                            new_files, c = _rewrite_files_dict(
                                bucket_val["files"],
                                mapping,
                                mode,
                                force_repo_relative,
                                f"{rel_path}.{container_key}.{bucket_name}.files",
                            )
                            if c > 0:
                                updated_bucket["files"] = new_files
                                changes += c
                                details.append(f"{container_key}.{bucket_name}.files ({c})")
                        updated_bucket, extra_bucket = _rewrite_dict_excluding(
                            updated_bucket,
                            bucket_excluded,
                            mapping,
                            pattern,
                            f"{rel_path}.{container_key}.{bucket_name}",
                        )
                        changes += extra_bucket
                        new_container[bucket_name] = updated_bucket
                data[container_key] = new_container
        if isinstance(data.get("files"), dict):
            excluded_top.add("files")
            new_files, c = _rewrite_files_dict(
                data["files"], mapping, mode, force_repo_relative, f"{rel_path}.files"
            )
            if c > 0:
                data["files"] = new_files
                changes += c
                details.append(f"files ({c})")
        data, extra = _rewrite_dict_excluding(data, excluded_top, mapping, pattern, rel_path)
        changes += extra
    else:
        data, changes = _rewrite_json_generic(data, mapping, pattern, rel_path)
        if changes > 0:
            details.append(f"json_paths ({changes})")

    if changes == 0:
        return raw_text, 0, []
    return json.dumps(data, indent=2, ensure_ascii=False) + "\n", changes, details


def _lock_rank_sort_key(line: str) -> tuple[int, int, str]:
    cols = line.split("\t")
    if len(cols) >= 3:
        try:
            return int(cols[0]), int(cols[1]), "\t".join(cols[2:])
        except ValueError:
            pass
    return 0, 0, line


def rewrite_lock_rank_ratchet(
    raw_text: str,
    mapping: dict[str, str],
    pattern: re.Pattern[str] | None,
) -> tuple[str, int, list[str]]:
    """Rewrite repo-relative paths in `lock_rank_ratchet.txt`, reject duplicates, and sort numerically."""
    if pattern is None:
        return raw_text, 0, []
    header_lines: list[str] = []
    data_lines: list[str] = []
    seen_lines: set[str] = set()
    changes = 0
    in_header = True
    for line in raw_text.splitlines():
        if in_header and (not line or line.startswith("#")):
            header_lines.append(line)
            continue
        in_header = False
        if not line:
            continue
        new_line, c = rewrite_text_paths(line, mapping, pattern)
        changes += c
        if new_line in seen_lines:
            raise ValueError(f"lock_rank_ratchet.txt: duplicate entry after rewrite: {new_line!r}")
        seen_lines.add(new_line)
        data_lines.append(new_line)
    if changes == 0:
        return raw_text, 0, []
    data_lines.sort(key=_lock_rank_sort_key)
    trailing = "\n" if raw_text.endswith("\n") or not raw_text else ""
    return "\n".join(header_lines + data_lines) + trailing, changes, [f"lock_rank_lines ({changes})"]


def discover_default_targets(root: Path, include_agents: bool = False) -> list[Path]:
    """Discover default ratchet, catalogue, audit-row, and documentation targets under `root`."""
    candidates: list[Path] = []
    crates_dir = root / "crates"
    if crates_dir.is_dir():
        candidates.extend(sorted(crates_dir.glob("*/ratchets/*.json")))
    lock_rank = crates_dir / "eve-db" / "lock_rank_ratchet.txt"
    if lock_rank.is_file():
        candidates.append(lock_rank)

    for top_md in ("PLAN.md", "README.md"):
        p = root / top_md
        if p.is_file():
            candidates.append(p)

    docs_dir = root / "docs"
    if docs_dir.is_dir():
        for p in sorted(docs_dir.rglob("*")):
            if not p.is_file():
                continue
            rel = p.relative_to(root).as_posix()
            if rel == "docs/ACTION_PLAN_STATUS.md":
                continue
            if p.suffix.lower() in (".json", ".md", ".txt"):
                candidates.append(p)

    if include_agents:
        auditor_rows = (
            root / ".agents" / "skills" / "evomu-adversarial-review" / "references" / "parity" / "auditor_rows.json"
        )
        if auditor_rows.is_file():
            candidates.append(auditor_rows)

    seen: set[Path] = set()
    unique: list[Path] = []
    for p in candidates:
        resolved = p.resolve()
        if resolved not in seen:
            seen.add(resolved)
            unique.append(p)
    return unique


def apply_move_manifest(
    root: Path,
    mapping: dict[str, str],
    targets: list[Path] | None = None,
    *,
    write: bool = True,
    include_agents: bool = False,
    force_repo_relative: bool = False,
) -> list[RewriteResult]:
    """Apply `mapping` across `targets` (or auto-discovered repo targets)."""
    root = root.resolve()
    target_paths = targets if targets is not None else discover_default_targets(root, include_agents=include_agents)
    pattern = compile_path_regex(mapping)
    results: list[RewriteResult] = []

    for path in target_paths:
        resolved = path if path.is_absolute() else (root / path)
        if not resolved.is_file():
            raise FileNotFoundError(f"target file not found: {resolved}")
        try:
            rel_path = resolved.resolve().relative_to(root).as_posix()
        except ValueError:
            rel_path = resolved.as_posix()

        raw_text = resolved.read_text(encoding="utf-8")
        suffix = resolved.suffix.lower()
        if suffix == ".json":
            new_text, count, details = rewrite_json_document(
                rel_path,
                raw_text,
                mapping,
                pattern,
                force_repo_relative=force_repo_relative,
            )
        elif resolved.name == "lock_rank_ratchet.txt":
            new_text, count, details = rewrite_lock_rank_ratchet(raw_text, mapping, pattern)
        else:
            new_text, count = rewrite_text_paths(raw_text, mapping, pattern)
            details = [f"text_paths ({count})"] if count > 0 else []

        changed = count > 0 and new_text != raw_text
        if changed and write:
            resolved.write_text(new_text, encoding="utf-8")
        results.append(RewriteResult(path=rel_path, changed=changed, replacements=count, details=details))

    return results


def build_arg_parser() -> argparse.ArgumentParser:
    ap = argparse.ArgumentParser(description="Rewrite repo-relative paths across ratchets, catalogues, audit rows, and docs from a move manifest.")
    ap.add_argument("--manifest", required=True, type=Path, help="Path to JSON or TSV move manifest (old_path -> new_path)")
    ap.add_argument("--format", choices=("auto", "json", "tsv"), default="auto", help="Manifest file format (default: auto)")
    ap.add_argument("--root", type=Path, default=Path("."), help="Repository root directory (default: .)")
    ap.add_argument("--targets", nargs="*", type=Path, default=None, help="Optional explicit files to rewrite instead of auto-discovered repo targets")
    ap.add_argument("--include-agents", action="store_true", help="Include .agents/.../auditor_rows.json in auto-discovered targets")
    ap.add_argument("--repo-relative", action="store_true", help="Convert rewritten legacy crate-relative ratchet keys to repo-relative `crates/...` paths")
    ap.add_argument("--allow-empty", action="store_true", help="Allow empty move manifests without failing")
    mode = ap.add_mutually_exclusive_group()
    mode.add_argument("--check", action="store_true", help="Dry-run check: exit 1 if any target still has pending rewrites, 0 if clean")
    mode.add_argument("--dry-run", action="store_true", help="Dry-run preview: print planned rewrites without modifying disk and exit 0")
    ap.add_argument("--json", action="store_true", help="Emit JSON summary to stdout")
    return ap


def main(argv: list[str] | None = None) -> int:
    args = build_arg_parser().parse_args(argv)
    try:
        mapping = load_manifest(args.manifest, fmt=args.format, allow_empty=args.allow_empty)
        results = apply_move_manifest(
            args.root,
            mapping,
            targets=args.targets,
            write=not (args.check or args.dry_run),
            include_agents=args.include_agents,
            force_repo_relative=args.repo_relative,
        )
    except (OSError, ValueError, json.JSONDecodeError) as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 2

    changed_results = [r for r in results if r.changed]
    total_replacements = sum(r.replacements for r in changed_results)

    if args.json:
        payload = {
            "mode": "check" if args.check else ("dry_run" if args.dry_run else "write"),
            "manifest_entries": len(mapping),
            "targets_scanned": len(results),
            "files_changed": len(changed_results),
            "total_replacements": total_replacements,
            "changes": [
                {"path": r.path, "replacements": r.replacements, "details": r.details}
                for r in changed_results
            ],
        }
        print(json.dumps(payload, indent=2))
    else:
        verb = "would update" if (args.check or args.dry_run) else "updated"
        print(
            f"move-manifest: {len(mapping)} moves, scanned {len(results)} targets, "
            f"{verb} {len(changed_results)} files ({total_replacements} rewrites)"
        )
        for r in changed_results:
            print(f"  {r.path}: {r.replacements} ({', '.join(r.details)})")

    if args.check and changed_results:
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
