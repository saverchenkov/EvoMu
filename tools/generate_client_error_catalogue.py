#!/usr/bin/env python3
"""Generates `crates/eve-proto/data/v24_client_error_catalogue.json` from V24 SharedCache.

Reads `res:/staticdata/dialogs.static`, `res:/staticdata/dialogs.schema`, and
`res:/localizationfsd/localization_fsd_en-us.pickle` from the local EVE Online
SharedCache directory (read-only), extracts every dialog's `dialog_id`, `dialog_type`,
optional `body_id` / `title_id`, and deduplicated `{param}` placeholder specs, and writes
deterministic compact JSON.

Usage:
    python3 -B tools/generate_client_error_catalogue.py [--write | --check]
        [--shared-cache <dir>] [--output <path>]
"""

from __future__ import annotations

import argparse
import json
import os
import pickle
import re
import struct
import sys
from pathlib import Path
from typing import Any

REPO_ROOT = Path(__file__).resolve().parents[1]
DEFAULT_OUTPUT = REPO_ROOT / "crates" / "eve-proto" / "data" / "v24_client_error_catalogue.json"
CATALOGUE_VERSION = 1
CATALOGUE_SOURCE = "res:/staticdata/dialogs.static + res:/localizationfsd/localization_fsd_en-us.pickle"

DIALOGS_RES_PATH = "res:/staticdata/dialogs.static"
DIALOGS_SCHEMA_RES_PATH = "res:/staticdata/dialogs.schema"
EN_US_LOC_RES_PATH = "res:/localizationfsd/localization_fsd_en-us.pickle"

EXPECTED_OPTIONAL_BITS: dict[str, int] = {
    "bodyID": 1,
    "suppressable": 2,
    "closable": 4,
    "titleID": 8,
    "urlAudio": 16,
    "urlIcon": 32,
}

BIT_BODY_ID = 1
BIT_SUPPRESSABLE = 2
BIT_CLOSABLE = 4
BIT_TITLE_ID = 8
BIT_URL_AUDIO = 16
BIT_URL_ICON = 32
ORDERED_OPTIONAL_BITS = (
    BIT_BODY_ID,
    BIT_SUPPRESSABLE,
    BIT_CLOSABLE,
    BIT_TITLE_ID,
    BIT_URL_AUDIO,
    BIT_URL_ICON,
)

PARAM_IDENT_RE = re.compile(r"^[A-Za-z_][A-Za-z0-9_]*$")
SCHEMA_OPTIONAL_BLOCK_RE = re.compile(r"optionalValueLookups:\s*\{([^}]+)\}", re.S)
SCHEMA_KV_RE = re.compile(r"([A-Za-z0-9_]+)\s*:\s*(\d+)")


def default_shared_cache_dir() -> Path:
    """Returns the SharedCache directory from `$EVE_SHARED_CACHE` or the macOS default."""
    env_override = os.environ.get("EVE_SHARED_CACHE") or os.environ.get("EVOMU_SHARED_CACHE")
    if env_override:
        return Path(os.path.expanduser(env_override))
    return Path.home() / "Library" / "Application Support" / "EVE Online" / "SharedCache"


def resolve_resfileindex_path(shared_cache: Path) -> Path:
    """Locates `resfileindex.txt` across Windows and macOS SharedCache layouts."""
    candidates = (
        shared_cache / "tq" / "resfileindex.txt",
        shared_cache / "tq" / "EVE.app" / "Contents" / "Resources" / "build" / "resfileindex.txt",
    )
    for cand in candidates:
        if cand.is_file():
            return cand
    raise FileNotFoundError(
        f"Missing EVE client resfileindex.txt under SharedCache {shared_cache}"
    )


def parse_resfileindex(rfi_path: Path) -> dict[str, str]:
    """Parses `resfileindex.txt` into a lowercase `res:/...` -> CDN relative path map."""
    mapping: dict[str, str] = {}
    for line in rfi_path.read_text(encoding="utf-8", errors="ignore").splitlines():
        parts = line.strip().split(",")
        if len(parts) >= 2 and parts[0]:
            mapping[parts[0].lower()] = parts[1]
    return mapping


def resolve_shared_cache_resfiles(shared_cache: Path) -> tuple[Path, Path, Path]:
    """Resolves `dialogs.static`, `dialogs.schema`, and `localization_fsd_en-us.pickle` paths."""
    rfi_path = resolve_resfileindex_path(shared_cache)
    index_map = parse_resfileindex(rfi_path)
    res_dir = shared_cache / "ResFiles"

    resolved: list[Path] = []
    for res_path in (DIALOGS_RES_PATH, DIALOGS_SCHEMA_RES_PATH, EN_US_LOC_RES_PATH):
        rel = index_map.get(res_path.lower())
        if not rel:
            raise FileNotFoundError(f"Resource {res_path!r} missing from {rfi_path}")
        full = res_dir / rel
        if not full.is_file():
            raise FileNotFoundError(f"Resource {res_path!r} CDN file missing at {full}")
        resolved.append(full)
    return resolved[0], resolved[1], resolved[2]


def validate_dialogs_schema(schema_text: str) -> None:
    """Verifies that `dialogs.schema` matches the expected FSD optional-bitfield layout."""
    match = SCHEMA_OPTIONAL_BLOCK_RE.search(schema_text)
    if not match:
        raise ValueError("dialogs.schema missing optionalValueLookups block")
    found: dict[str, int] = {
        k: int(v) for k, v in SCHEMA_KV_RE.findall(match.group(1))
    }
    if found != EXPECTED_OPTIONAL_BITS:
        raise ValueError(
            f"Unexpected dialogs.schema optionalValueLookups: got {found!r}, expected {EXPECTED_OPTIONAL_BITS!r}"
        )


def decode_dialogs_static(raw: bytes) -> dict[str, dict[str, Any]]:
    """Decodes all FSD dialog records from `res:/staticdata/dialogs.static`."""
    if len(raw) < 8:
        raise ValueError(f"dialogs.static truncated ({len(raw)} bytes)")

    end = len(raw)
    footer_size = struct.unpack_from("<I", raw, end - 4)[0]
    if footer_size < 4 or footer_size > end - 4:
        raise ValueError(f"Invalid dialogs.static footer_size={footer_size} for len={end}")

    footer = end - 4 - footer_size
    cnt = struct.unpack_from("<I", raw, footer)[0]
    if footer + 4 + cnt * 4 > end - 4:
        raise ValueError(f"Invalid dialogs.static count={cnt} inside footer_size={footer_size}")

    dialogs: dict[str, dict[str, Any]] = {}
    for idx in range(cnt):
        item_rel_off = struct.unpack_from("<I", raw, footer + 4 + idx * 4)[0]
        item_pos = footer + item_rel_off
        if item_pos + 20 > end - 4:
            raise ValueError(f"Dialog footer item {idx} out of bounds at {item_pos}")

        val_off = struct.unpack_from("<I", raw, item_pos)[0]
        key_len = struct.unpack_from("<I", raw, item_pos + 16)[0]
        key_start = item_pos + 20
        key_end = key_start + key_len
        if key_end > end - 4:
            raise ValueError(f"Dialog key {idx} out of bounds ({key_start}..{key_end})")
        key = raw[key_start:key_end].decode("utf-8")

        vpos = 4 + val_off
        if vpos + 13 > footer:
            raise ValueError(f"Dialog value {key!r} header out of bounds at {vpos}")
        dialog_id, dialog_type, opt_bits = struct.unpack_from("<IBQ", raw, vpos)
        if opt_bits & ~0x3F:
            raise ValueError(f"Dialog {key!r} has unknown optional bits 0x{opt_bits:x}")

        set_bits = [bit for bit in ORDERED_OPTIONAL_BITS if opt_bits & bit]
        off_table_start = vpos + 13
        payload_start = off_table_start + 4 * len(set_bits)
        if payload_start > footer:
            raise ValueError(f"Dialog {key!r} offset table exceeds footer")

        rel_offs = struct.unpack_from(f"<{len(set_bits)}I", raw, off_table_start) if set_bits else ()
        body_id: int | None = None
        title_id: int | None = None
        for bit, rel_off in zip(set_bits, rel_offs):
            fpos = payload_start + rel_off
            if bit == BIT_BODY_ID:
                if fpos + 4 > footer:
                    raise ValueError(f"Dialog {key!r} bodyID out of bounds")
                body_id = struct.unpack_from("<I", raw, fpos)[0]
            elif bit == BIT_TITLE_ID:
                if fpos + 4 > footer:
                    raise ValueError(f"Dialog {key!r} titleID out of bounds")
                title_id = struct.unpack_from("<I", raw, fpos)[0]
            elif bit in (BIT_SUPPRESSABLE, BIT_CLOSABLE):
                if fpos + 1 > footer:
                    raise ValueError(f"Dialog {key!r} byte field 0x{bit:x} out of bounds")
            elif bit in (BIT_URL_AUDIO, BIT_URL_ICON):
                if fpos + 4 > footer:
                    raise ValueError(f"Dialog {key!r} string length out of bounds")
                slen = struct.unpack_from("<I", raw, fpos)[0]
                if fpos + 4 + slen > footer:
                    raise ValueError(f"Dialog {key!r} string payload out of bounds")

        if key in dialogs:
            raise ValueError(f"Duplicate dialog key {key!r} in dialogs.static")

        dialogs[key] = {
            "dialog_id": int(dialog_id),
            "dialog_type": int(dialog_type),
            "body_id": int(body_id) if body_id is not None else None,
            "title_id": int(title_id) if title_id is not None else None,
        }

    return dialogs


def load_en_us_messages(pickle_path: Path) -> dict[int, str]:
    """Loads `{message_id: raw_template_text}` from `localization_fsd_en-us.pickle`."""
    with pickle_path.open("rb") as fh:
        payload = pickle.load(fh, encoding="latin1")
    if not isinstance(payload, tuple) or len(payload) < 2 or not isinstance(payload[1], dict):
        raise ValueError(f"Unexpected pickle structure in {pickle_path}")
    messages: dict[int, str] = {}
    for msg_id, entry in payload[1].items():
        if isinstance(entry, (tuple, list)) and entry and isinstance(entry[0], str):
            messages[int(msg_id)] = entry[0]
        elif isinstance(entry, str):
            messages[int(msg_id)] = entry
    return messages


def extract_brace_expressions(template: str) -> list[str]:
    """Extracts top-level `{...}` placeholder expressions, handling nested braces and ignoring `{{`/`}}`."""
    expressions: list[str] = []
    i = 0
    n = len(template)
    while i < n:
        ch = template[i]
        if ch == "{":
            if i + 1 < n and template[i + 1] == "{":
                i += 2
                continue
            depth = 0
            start = i
            while i < n:
                c = template[i]
                if c == "{":
                    depth += 1
                elif c == "}":
                    depth -= 1
                    if depth == 0:
                        expressions.append(template[start + 1 : i])
                        break
                i += 1
            else:
                raise ValueError(f"Unclosed '{{' placeholder in template: {template!r}")
        elif ch == "}" and i + 1 < n and template[i + 1] == "}":
            i += 2
            continue
        i += 1
    return expressions


def _parse_selector(expr: str) -> tuple[str, str, str]:
    """Parses `[kind]` and LHS variable name from a single `{...}` expression, returning `(param_name, kind, rhs)`."""
    stripped = expr.strip()
    kind = "plain"
    if stripped.startswith("["):
        end_bracket = stripped.find("]")
        if end_bracket <= 1:
            raise ValueError(f"Malformed tag in placeholder {{{expr}}}")
        kind = stripped[1:end_bracket].strip()
        stripped = stripped[end_bracket + 1 :].strip()

    if "->" in stripped:
        head, rhs = stripped.split("->", 1)
        head = head.strip()
    else:
        head, rhs = stripped, ""

    # Strip formatting modifiers / kwargs (`, decimalPlaces=2`, `, useGrouping`, `, linkify`, etc.).
    var_part = head.split(",", 1)[0].strip()
    # Strip leading dots from known FSD typos like `{[numeric].expectedCost}`.
    var_part = var_part.lstrip(".")
    param_name = var_part.split(".", 1)[0].strip()

    if not param_name or not PARAM_IDENT_RE.match(param_name):
        raise ValueError(f"Invalid placeholder parameter name {param_name!r} in {{{expr}}}")

    return param_name, kind, rhs


def parse_placeholder_expr(expr: str) -> tuple[str, str] | None:
    """Parses the LHS selector of a `{...}` expression into `(param_name, kind)`."""
    if not expr.strip():
        return None
    param_name, kind, _ = _parse_selector(expr)
    return param_name, kind


def parse_placeholder_exprs(expr: str) -> list[tuple[str, str]]:
    """Parses a `{...}` expression and recursively extracts nested placeholders inside `->` branches."""
    if not expr.strip():
        return []
    param_name, kind, rhs = _parse_selector(expr)
    results: list[tuple[str, str]] = [(param_name, kind)]
    if rhs:
        for nested_expr in extract_brace_expressions(rhs):
            results.extend(parse_placeholder_exprs(nested_expr))
    return results


def parse_template_params(*templates: str | None) -> list[dict[str, str]]:
    """Extracts deduplicated `[{"name": ..., "kind": ...}]` specs across title and body templates."""
    ordered: list[str] = []
    kinds: dict[str, str] = {}

    for tmpl in templates:
        if not tmpl:
            continue
        for expr in extract_brace_expressions(tmpl):
            for name, kind in parse_placeholder_exprs(expr):
                if name not in kinds:
                    ordered.append(name)
                    kinds[name] = kind
                elif kinds[name] == "plain" and kind != "plain":
                    # Prefer an explicit typed tag if another occurrence in title/body specifies one.
                    kinds[name] = kind

    return [{"name": name, "kind": kinds[name]} for name in ordered]


def build_catalogue_from_data(
    dialogs_raw: bytes,
    schema_text: str,
    messages: dict[int, str],
) -> dict[str, Any]:
    """Builds the deterministic V24 client error parameter catalogue dict."""
    validate_dialogs_schema(schema_text)
    decoded = decode_dialogs_static(dialogs_raw)

    sorted_dialogs: dict[str, dict[str, Any]] = {}
    for key in sorted(decoded.keys()):
        rec = decoded[key]
        title_tmpl = messages.get(rec["title_id"]) if rec["title_id"] is not None else None
        body_tmpl = messages.get(rec["body_id"]) if rec["body_id"] is not None else None
        params = parse_template_params(title_tmpl, body_tmpl)
        sorted_dialogs[key] = {
            "dialog_id": rec["dialog_id"],
            "dialog_type": rec["dialog_type"],
            "body_id": rec["body_id"],
            "title_id": rec["title_id"],
            "params": params,
        }

    return {
        "version": CATALOGUE_VERSION,
        "source": CATALOGUE_SOURCE,
        "dialog_count": len(sorted_dialogs),
        "dialogs": sorted_dialogs,
    }


def serialize_catalogue(catalogue: dict[str, Any]) -> str:
    """Serializes the catalogue to deterministic compact JSON with trailing newline."""
    return json.dumps(catalogue, ensure_ascii=False, separators=(",", ":")) + "\n"


def generate_catalogue_json(shared_cache: Path) -> str:
    """Loads SharedCache files read-only and returns deterministic compact JSON text."""
    dialogs_path, schema_path, en_us_path = resolve_shared_cache_resfiles(shared_cache)
    dialogs_raw = dialogs_path.read_bytes()
    schema_text = schema_path.read_text(encoding="utf-8")
    messages = load_en_us_messages(en_us_path)
    catalogue = build_catalogue_from_data(dialogs_raw, schema_text, messages)
    return serialize_catalogue(catalogue)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Generate or verify V24 client error parameter catalogue JSON from SharedCache."
    )
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument(
        "--write",
        action="store_true",
        help="Write the generated JSON to --output (default).",
    )
    mode.add_argument(
        "--check",
        action="store_true",
        help="Verify that --output exists and matches freshly generated SharedCache JSON byte-for-byte.",
    )
    parser.add_argument(
        "--shared-cache",
        type=Path,
        default=default_shared_cache_dir(),
        help="Path to EVE Online SharedCache directory (or set $EVE_SHARED_CACHE).",
    )
    parser.add_argument(
        "--output",
        type=Path,
        default=DEFAULT_OUTPUT,
        help="Target catalogue JSON path.",
    )
    args = parser.parse_args(argv)

    generated = generate_catalogue_json(args.shared_cache)
    out_path: Path = args.output

    if args.check:
        if not out_path.is_file():
            print(f"Missing catalogue file: {out_path}", file=sys.stderr)
            return 1
        existing = out_path.read_text(encoding="utf-8")
        if existing != generated:
            print(
                f"Catalogue mismatch at {out_path} (expected {len(generated)} chars, found {len(existing)} chars). "
                "Re-run `python3 -B tools/generate_client_error_catalogue.py`.",
                file=sys.stderr,
            )
            return 1
        parsed = json.loads(existing)
        print(
            f"OK: {out_path} matches SharedCache byte-for-byte "
            f"({parsed['dialog_count']} dialogs, {len(existing.encode('utf-8'))} bytes)"
        )
        return 0

    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text(generated, encoding="utf-8")
    parsed = json.loads(generated)
    print(f"Wrote {out_path} ({parsed['dialog_count']} dialogs, {len(generated.encode('utf-8'))} bytes)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
