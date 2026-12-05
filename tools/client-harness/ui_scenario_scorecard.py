#!/usr/bin/env python3
"""Canonical UI scenario catalog and dual-layer (RPC + UI) scorecard manager.

Promotes all 6 existing scripted UI scenarios (358 clickable UI steps) under
`tools/client-harness/scenarios/` into the official `supervisor_journeys.json`
scorecard alongside the `run_journeys` RPC driver:

  - `launch_login`    -> `launch_login.json`            (3 steps)
  - `station_ui`      -> `station_ui.json`              (34 steps)
  - `undock_navigate` -> `undock_navigate.json`         (18 steps)
  - `missions`        -> `agent_missions_lp_store.json` (61 steps)
  - `pve_combat`      -> `combat_aftermath.json`        (108 steps)
  - `window_sweep`    -> `window_sweep.json`            (134 steps, standalone UI sweep)

Design guarantees:
  1. Strict Python 3.9+ compatibility (`from __future__ import annotations`, no
     runtime `X | Y` unions or `match`/`case`).
  2. Non-clobbering dual-layer merges: RPC updates preserve existing `ui_*` fields
     and standalone UI scenarios (`window_sweep`), while UI updates preserve
     existing `rpc_*` fields and all non-UI journeys.
  3. Fail-closed combined status semantics:
     - Neither layer run: `passed=False`, `status="not_run"`, `ui_scenario=False`
     - Only RPC ran: `passed=bool(rpc_passed and not log_errors)`,
       `status="rpc_only_pass" | "rpc_fail"`, `ui_scenario=False`
       (preserves `interim_smoke` backwards compatibility while keeping `full_z6`
       strictly gated on real UI scenarios)
     - Only UI ran: `passed=bool(ui_passed and not log_errors)`,
       `status="ui_only_pass" | "ui_fail"`, `ui_scenario=bool(passed)`
     - Both RPC and UI ran: `passed=bool(rpc_passed and ui_passed and not log_errors)`
       — if EITHER layer fails (or has log errors), top-level `passed` is `False`!
  4. Atomic JSON writes (`NamedTemporaryFile` in target directory + `os.fsync` +
     `os.replace`), and fail-closed loading on corrupt scorecard JSON.
"""

from __future__ import annotations

import argparse
from dataclasses import dataclass
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from typing import Any, Dict, Iterable, List, Mapping, Optional, Sequence, Tuple


HARNESS_DIR = Path(__file__).resolve().parent
REPO_ROOT = HARNESS_DIR.parent.parent
SCENARIOS_DIR = HARNESS_DIR / "scenarios"
DEFAULT_CLIENT_JOURNEYS_PATH = (
    REPO_ROOT
    / ".agents"
    / "skills"
    / "evomu-adversarial-review"
    / "references"
    / "parity"
    / "client_journeys.json"
)

CANONICAL_JOURNEY_IDS: Tuple[str, ...] = (
    "launch_login",
    "create_character",
    "station_ui",
    "fit_ship",
    "undock_navigate",
    "local_chat",
    "multiplayer_presence",
    "skills_training",
    "market_trade",
    "contracts",
    "mining_loop",
    "pve_combat",
    "missions",
    "exploration",
    "wormholes_filaments",
    "ship_loss",
    "clones",
    "industry",
    "planetary",
    "corporation",
    "fleet",
    "structures",
    "sovereignty_fw",
    "daily_goals_events",
    "cosmetics_store",
    "mail_notifications",
    "esi_external",
    "downtime_persistence",
    "gm_tools",
)

SMOKE_REQUIRED_JOURNEY_IDS: Tuple[str, ...] = (
    "launch_login",
    "station_ui",
    "undock_navigate",
    "market_trade",
    "mining_loop",
    "pve_combat",
    "skills_training",
)


class ScorecardError(ValueError):
    """Raised when a scorecard file is unreadable, corrupt, or invalid."""


@dataclass(frozen=True)
class UIScenarioSpec:
    """Canonical descriptor linking a scripted UI scenario JSON to the scorecard."""

    key: str
    scenario_id: str
    filename: str
    journey_id: Optional[str]
    is_canonical_journey: bool
    expected_steps: int
    title: str
    aliases: Tuple[str, ...] = ()

    def resolve_path(self, scenarios_dir: Optional[Path] = None) -> Path:
        base = Path(scenarios_dir) if scenarios_dir is not None else SCENARIOS_DIR
        return base / self.filename


UI_SCENARIO_CATALOG: Tuple[UIScenarioSpec, ...] = (
    UIScenarioSpec(
        key="launch_login",
        scenario_id="launch_login",
        filename="launch_login.json",
        journey_id="launch_login",
        is_canonical_journey=True,
        expected_steps=3,
        title="Launch Client, Defer CharSel, Inspect Multi-Char List, Select Character & Load Hangar",
        aliases=("launch_login",),
    ),
    UIScenarioSpec(
        key="station_ui",
        scenario_id="station_ui",
        filename="station_ui.json",
        journey_id="station_ui",
        is_canonical_journey=True,
        expected_steps=34,
        title="Open, Verify Populated Content, Record RPCs, and Close Station UI Windows (16 Journey Panels + Inventory)",
        aliases=("station_ui",),
    ),
    UIScenarioSpec(
        key="undock_navigate",
        scenario_id="undock_navigate",
        filename="undock_navigate.json",
        journey_id="undock_navigate",
        is_canonical_journey=True,
        expected_steps=18,
        title="Undock, Overview Maneuvers, Align, Warp Planet, Bookmark, Warp Away/Back, 3-Jump Autopilot & Dock",
        aliases=("undock_navigate",),
    ),
    UIScenarioSpec(
        key="missions",
        scenario_id="agent_missions_lp_store",
        filename="agent_missions_lp_store.json",
        journey_id="missions",
        is_canonical_journey=True,
        expected_steps=61,
        title="Security & Distribution Agent Missions (Combat + Cargo Delivery) + Caldari Navy LP Store",
        aliases=("missions", "agent_missions_lp_store"),
    ),
    UIScenarioSpec(
        key="pve_combat",
        scenario_id="combat_aftermath",
        filename="combat_aftermath.json",
        journey_id="pve_combat",
        is_canonical_journey=True,
        expected_steps=108,
        title="Combat Aftermath: Kill NPC, LootAll, Salvager, Platinum Insurance, Self-Destruct, Combat Log, Wallet/Mail, Safe Logoff",
        aliases=("pve_combat", "combat_aftermath"),
    ),
    UIScenarioSpec(
        key="window_sweep",
        scenario_id="window_and_showinfo_sweep",
        filename="window_sweep.json",
        journey_id=None,
        is_canonical_journey=False,
        expected_steps=134,
        title="Sweep All Valid Neocom/Utility Windows (Docked & Space) + 10 Show Info Categories",
        aliases=("window_sweep", "window_and_showinfo_sweep"),
    ),
)

UI_SCENARIO_BY_KEY: Dict[str, UIScenarioSpec] = {
    spec.key: spec for spec in UI_SCENARIO_CATALOG
}

JOURNEY_UI_SCENARIO_MAP: Dict[str, str] = {
    spec.key: spec.filename for spec in UI_SCENARIO_CATALOG
}

CANONICAL_JOURNEY_UI_SCENARIO_MAP: Dict[str, str] = {
    spec.journey_id: spec.filename
    for spec in UI_SCENARIO_CATALOG
    if spec.is_canonical_journey and spec.journey_id
}


def _build_selector_index() -> Dict[str, str]:
    idx: Dict[str, str] = {}
    for spec in UI_SCENARIO_CATALOG:
        candidates = (
            spec.key,
            spec.scenario_id,
            spec.filename,
            Path(spec.filename).stem,
            spec.journey_id or "",
        ) + spec.aliases
        for cand in candidates:
            norm = str(cand or "").strip().lower()
            if norm:
                idx[norm] = spec.key
    return idx


SCENARIO_SELECTOR_TO_KEY: Dict[str, str] = _build_selector_index()


def utc_now_iso() -> str:
    return datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def detect_git_head(repo_dir: Optional[Path] = None) -> Optional[str]:
    target = Path(repo_dir) if repo_dir is not None else REPO_ROOT
    try:
        proc = subprocess.run(
            ["git", "-C", str(target), "rev-parse", "HEAD"],
            capture_output=True,
            text=True,
            timeout=5,
            check=False,
        )
        if proc.returncode == 0 and proc.stdout.strip():
            return proc.stdout.strip()
    except Exception:
        pass
    return None


def load_canonical_journey_ids(
    client_journeys_path: Optional[Path] = None,
) -> Tuple[Tuple[str, ...], Tuple[str, ...]]:
    """Return `(all_journey_ids, smoke_required_ids)` from `client_journeys.json` or built-in defaults."""
    path = Path(client_journeys_path) if client_journeys_path is not None else DEFAULT_CLIENT_JOURNEYS_PATH
    if path.is_file():
        try:
            spec = json.loads(path.read_text(encoding="utf-8"))
            if isinstance(spec, dict):
                raw_j = spec.get("journeys")
                all_ids = tuple(
                    str(item["id"]).strip()
                    for item in (raw_j or [])
                    if isinstance(item, dict) and str(item.get("id") or "").strip()
                )
                raw_smoke = spec.get("smoke_scenarios")
                smoke_ids = tuple(
                    str(s).strip()
                    for s in (raw_smoke or [])
                    if str(s or "").strip()
                )
                if all_ids:
                    return all_ids, (smoke_ids or SMOKE_REQUIRED_JOURNEY_IDS)
        except Exception:
            pass
    return CANONICAL_JOURNEY_IDS, SMOKE_REQUIRED_JOURNEY_IDS


def resolve_catalog_key(raw_selector: Any) -> Optional[str]:
    """Map a journey key, scenario ID, filename, or stem to its canonical catalog key."""
    if raw_selector is None:
        return None
    s = str(raw_selector).strip()
    if not s:
        return None
    norm = s.lower()
    if norm in SCENARIO_SELECTOR_TO_KEY:
        return SCENARIO_SELECTOR_TO_KEY[norm]
    base = Path(s).name.lower()
    if base in SCENARIO_SELECTOR_TO_KEY:
        return SCENARIO_SELECTOR_TO_KEY[base]
    stem = Path(s).stem.lower()
    if stem in SCENARIO_SELECTOR_TO_KEY:
        return SCENARIO_SELECTOR_TO_KEY[stem]
    return None


def parse_selector_tokens(selectors: Optional[Sequence[str]]) -> List[str]:
    """Flatten repeated/comma-separated CLI filter values while preserving order."""
    out: List[str] = []
    seen = set()
    for raw in (selectors or ()):
        for part in str(raw or "").split(","):
            tok = part.strip()
            if tok and tok not in seen:
                seen.add(tok)
                out.append(tok)
    return out


def resolve_ui_scenario_specs(
    only: Optional[Sequence[str]] = None,
    scenarios_dir: Optional[Path] = None,
) -> List[Tuple[UIScenarioSpec, Path]]:
    """Resolve canonical UI scenarios (all 6 by default, or filtered subset).

    Raises `ValueError` if any selector in `only` does not match a known catalog entry.
    """
    tokens = parse_selector_tokens(only)
    if not tokens:
        return [(spec, spec.resolve_path(scenarios_dir)) for spec in UI_SCENARIO_CATALOG]

    selected_keys: List[str] = []
    unknown: List[str] = []
    for tok in tokens:
        key = resolve_catalog_key(tok)
        if key is None:
            unknown.append(tok)
        elif key not in selected_keys:
            selected_keys.append(key)
    if unknown:
        valid = ", ".join(spec.key for spec in UI_SCENARIO_CATALOG)
        raise ValueError(
            "Unknown UI scenario selector(s): %s (valid keys: %s)"
            % (", ".join(unknown), valid)
        )
    ordered_keys = [spec.key for spec in UI_SCENARIO_CATALOG if spec.key in selected_keys]
    return [
        (UI_SCENARIO_BY_KEY[k], UI_SCENARIO_BY_KEY[k].resolve_path(scenarios_dir))
        for k in ordered_keys
    ]


def _coerce_optional_int_build(val: Any) -> Optional[int]:
    if isinstance(val, bool) or val is None:
        return None
    if isinstance(val, int):
        return val if val > 0 else None
    s = str(val).strip()
    if s.isdigit():
        iv = int(s)
        return iv if iv > 0 else None
    return None


def _coerce_optional_bool(val: Any) -> Optional[bool]:
    if val is None:
        return None
    if isinstance(val, bool):
        return val
    return None


def _coerce_nonneg_int(val: Any, default: int = 0) -> int:
    if isinstance(val, bool) or val is None:
        return default
    try:
        iv = int(val)
        return iv if iv >= 0 else default
    except Exception:
        return default


def _dedup_str_list(items: Iterable[Any]) -> List[str]:
    out: List[str] = []
    seen = set()
    for item in items:
        if item is None:
            continue
        s = str(item).strip()
        if s and s not in seen:
            seen.add(s)
            out.append(s)
    return out


def compute_combined_status(
    rpc_passed: Optional[bool],
    ui_passed: Optional[bool],
    rpc_log_errors: Optional[Sequence[str]] = None,
    ui_log_errors: Optional[Sequence[str]] = None,
) -> Tuple[bool, str, bool]:
    """Compute `(passed, status, ui_scenario_flag)` using fail-closed dual-layer rules.

    Semantics:
      - `rpc_passed=None, ui_passed=None`:
          `(False, "not_run", False)`
      - Only RPC ran (`ui_passed is None`):
          `passed = (rpc_passed is True) and not rpc_errs`
          `status = "rpc_only_pass" if passed else "rpc_fail"`
          `ui_scenario = False`  (compatible with `interim_smoke`; rejected by `full_z6`)
      - Only UI ran (`rpc_passed is None`):
          `passed = (ui_passed is True) and not ui_errs`
          `status = "ui_only_pass" if passed else "ui_fail"`
          `ui_scenario = passed`
      - Both RPC and UI ran:
          - `rpc_ok = (rpc_passed is True) and not rpc_errs`
          - `ui_ok = (ui_passed is True) and not ui_errs`
          - Both OK: `(True, "passed", True)`
          - Neither OK: `(False, "failed", False)`
          - RPC OK, UI failed: `(False, "ui_fail", False)` (FAIL-CLOSED)
          - RPC failed, UI OK: `(False, "rpc_fail", True)` (FAIL-CLOSED)
    """
    rpc_errs = bool(rpc_log_errors)
    ui_errs = bool(ui_log_errors)

    if rpc_passed is None and ui_passed is None:
        if rpc_errs or ui_errs:
            return False, "failed", False
        return False, "not_run", False

    if ui_passed is None:
        rpc_ok = (rpc_passed is True) and not rpc_errs and not ui_errs
        return rpc_ok, ("rpc_only_pass" if rpc_ok else "rpc_fail"), False

    if rpc_passed is None:
        ui_ok = (ui_passed is True) and not ui_errs and not rpc_errs
        return ui_ok, ("ui_only_pass" if ui_ok else "ui_fail"), ui_ok

    rpc_ok = (rpc_passed is True) and not rpc_errs
    ui_ok = (ui_passed is True) and not ui_errs
    if rpc_ok and ui_ok:
        return True, "passed", True
    if not rpc_ok and not ui_ok:
        return False, "failed", False
    if not ui_ok:
        return False, "ui_fail", False
    return False, "rpc_fail", True


def _compose_combined_evidence(entry: Mapping[str, Any]) -> str:
    parts: List[str] = []
    rpc_ev = str(entry.get("rpc_evidence") or "").strip()
    ui_ev = str(entry.get("ui_evidence") or "").strip()
    if rpc_ev:
        parts.append("rpc: %s" % rpc_ev if ui_ev else rpc_ev)
    if ui_ev:
        parts.append("ui: %s" % ui_ev if rpc_ev else ui_ev)
    if parts:
        return " | ".join(parts)
    return str(entry.get("evidence") or "")


def _normalize_entry(
    key: str,
    raw_entry: Optional[Mapping[str, Any]],
    doc_defaults: Mapping[str, Any],
) -> Dict[str, Any]:
    """Normalize a legacy or dual-layer entry into the canonical scorecard entry schema."""
    entry: Dict[str, Any] = dict(raw_entry or {})
    spec = UI_SCENARIO_BY_KEY.get(key)

    has_dual = ("rpc_passed" in entry) or ("ui_passed" in entry)
    legacy_log_errors = _dedup_str_list(entry.get("log_errors") or ())

    if not has_dual and ("passed" in entry):
        legacy_passed = entry.get("passed") is True
        legacy_is_ui = entry.get("ui_scenario") is True
        legacy_sha = entry.get("git_sha") or doc_defaults.get("git_sha")
        legacy_ts = entry.get("recorded_at") or doc_defaults.get("recorded_at")
        legacy_rdir = entry.get("result_dir") or doc_defaults.get("result_dir")
        legacy_ev = entry.get("evidence")
        if legacy_is_ui:
            entry["rpc_passed"] = None
            entry["ui_passed"] = bool(legacy_passed and not legacy_log_errors)
            entry["rpc_log_errors"] = []
            entry["ui_log_errors"] = list(legacy_log_errors)
            entry.setdefault("ui_commit", legacy_sha)
            entry.setdefault("ui_last_run_at", legacy_ts)
            entry.setdefault("ui_result_dir", legacy_rdir)
            entry.setdefault("ui_evidence", legacy_ev)
            entry.setdefault("rpc_commit", None)
            entry.setdefault("rpc_last_run_at", None)
            entry.setdefault("rpc_result_dir", None)
            entry.setdefault("rpc_evidence", None)
        else:
            entry["rpc_passed"] = bool(legacy_passed and not legacy_log_errors)
            entry["ui_passed"] = None
            entry["rpc_log_errors"] = list(legacy_log_errors)
            entry["ui_log_errors"] = []
            entry.setdefault("rpc_commit", legacy_sha)
            entry.setdefault("rpc_last_run_at", legacy_ts)
            entry.setdefault("rpc_result_dir", legacy_rdir)
            entry.setdefault("rpc_evidence", legacy_ev)
            entry.setdefault("ui_commit", None)
            entry.setdefault("ui_last_run_at", None)
            entry.setdefault("ui_result_dir", None)
            entry.setdefault("ui_evidence", None)
    else:
        entry["rpc_passed"] = _coerce_optional_bool(entry.get("rpc_passed"))
        entry["ui_passed"] = _coerce_optional_bool(entry.get("ui_passed"))
        entry["rpc_log_errors"] = _dedup_str_list(entry.get("rpc_log_errors") or ())
        entry["ui_log_errors"] = _dedup_str_list(entry.get("ui_log_errors") or ())
        entry.setdefault("rpc_commit", None)
        entry.setdefault("rpc_last_run_at", None)
        entry.setdefault("rpc_result_dir", None)
        entry.setdefault("rpc_evidence", None)
        entry.setdefault("ui_commit", None)
        entry.setdefault("ui_last_run_at", None)
        entry.setdefault("ui_result_dir", None)
        entry.setdefault("ui_evidence", None)

    if spec is not None:
        entry["ui_scenario_file"] = entry.get("ui_scenario_file") or spec.filename
        entry["ui_scenario_id"] = entry.get("ui_scenario_id") or spec.scenario_id
        default_total = spec.expected_steps
    else:
        entry.setdefault("ui_scenario_file", None)
        entry.setdefault("ui_scenario_id", None)
        default_total = 0

    entry["ui_steps_total"] = _coerce_nonneg_int(
        entry.get("ui_steps_total"),
        default=default_total,
    )
    if spec is not None and entry["ui_steps_total"] == 0:
        entry["ui_steps_total"] = spec.expected_steps
    entry["ui_steps_passed"] = _coerce_nonneg_int(entry.get("ui_steps_passed"), default=0)
    if entry["ui_steps_total"] > 0 and entry["ui_steps_passed"] > entry["ui_steps_total"]:
        entry["ui_steps_passed"] = entry["ui_steps_total"]
    entry["ui_failure_screenshots"] = _dedup_str_list(entry.get("ui_failure_screenshots") or ())

    combined_errs = _dedup_str_list(
        list(entry["rpc_log_errors"]) + list(entry["ui_log_errors"])
    )
    passed, status, ui_scenario_flag = compute_combined_status(
        entry["rpc_passed"],
        entry["ui_passed"],
        rpc_log_errors=entry["rpc_log_errors"],
        ui_log_errors=entry["ui_log_errors"],
    )
    entry["passed"] = passed
    entry["status"] = status
    entry["ui_scenario"] = ui_scenario_flag
    entry["log_errors"] = combined_errs

    if "real" not in entry:
        entry["real"] = bool(doc_defaults.get("real", False))
    else:
        entry["real"] = bool(entry["real"])

    cbuild = _coerce_optional_int_build(entry.get("client_build"))
    if cbuild is None:
        cbuild = _coerce_optional_int_build(doc_defaults.get("client_build"))
    entry["client_build"] = cbuild

    cver = entry.get("client_version") or doc_defaults.get("client_version")
    entry["client_version"] = str(cver).strip() if isinstance(cver, str) and cver.strip() else None

    if not entry.get("git_sha"):
        entry["git_sha"] = entry.get("ui_commit") or entry.get("rpc_commit") or doc_defaults.get("git_sha")
    if not entry.get("result_dir"):
        entry["result_dir"] = (
            entry.get("ui_result_dir")
            or entry.get("rpc_result_dir")
            or doc_defaults.get("result_dir")
        )
    entry["evidence"] = _compose_combined_evidence(entry)
    entry.setdefault("client_guards_off", bool(doc_defaults.get("client_guards_off", False)))
    entry["guard_hits_count"] = _coerce_nonneg_int(entry.get("guard_hits_count"), default=0)
    return entry


def make_empty_scorecard(
    client_journeys_path: Optional[Path] = None,
) -> Dict[str, Any]:
    """Return a clean, unrun scorecard template compatible with `final_gate.py`."""
    all_ids, smoke_ids = load_canonical_journey_ids(client_journeys_path)
    doc: Dict[str, Any] = {
        "schema_version": 1,
        "stage": "interim_smoke",
        "git_sha": None,
        "client_version": None,
        "client_build": None,
        "real": False,
        "client_guards_off": False,
        "recorded_at": None,
        "result_dir": None,
        "rpc_last_run_at": None,
        "rpc_commit": None,
        "rpc_result_dir": None,
        "ui_last_run_at": None,
        "ui_commit": None,
        "ui_result_dir": None,
        "log_errors": [],
        "rpc_run_log_errors": [],
        "ui_run_log_errors": [],
        "smoke_required": list(smoke_ids),
        "ui_scenario_map": dict(JOURNEY_UI_SCENARIO_MAP),
        "ui_scenarios": {},
        "scenarios": {},
        "journeys": {},
    }
    return _refresh_scorecard_rollups(doc, canonical_ids=all_ids, smoke_ids=smoke_ids)


def normalize_scorecard_doc(
    raw_doc: Mapping[str, Any],
    client_journeys_path: Optional[Path] = None,
) -> Dict[str, Any]:
    """Migrate and normalize any existing v1/v2 `supervisor_journeys.json` object."""
    if not isinstance(raw_doc, Mapping):
        raise ScorecardError("Scorecard root must be a JSON object")

    all_ids, default_smoke_ids = load_canonical_journey_ids(client_journeys_path)
    canonical_set = set(all_ids)

    doc: Dict[str, Any] = dict(raw_doc)
    doc.setdefault("schema_version", 1)
    if not isinstance(doc.get("stage"), str) or not doc["stage"].strip():
        doc["stage"] = "interim_smoke"
    doc["client_build"] = _coerce_optional_int_build(doc.get("client_build"))
    cver = doc.get("client_version")
    doc["client_version"] = str(cver).strip() if isinstance(cver, str) and cver.strip() else None
    doc["real"] = bool(doc.get("real", False))
    doc.setdefault("git_sha", None)
    doc.setdefault("recorded_at", None)
    doc.setdefault("result_dir", None)
    doc.setdefault("client_guards_off", False)

    raw_smoke = doc.get("smoke_required")
    if isinstance(raw_smoke, list) and raw_smoke:
        smoke_ids = tuple(str(s).strip() for s in raw_smoke if str(s or "").strip())
    else:
        smoke_ids = default_smoke_ids
    doc["smoke_required"] = list(smoke_ids)
    doc["ui_scenario_map"] = dict(JOURNEY_UI_SCENARIO_MAP)

    had_split_run_errors = ("rpc_run_log_errors" in doc) or ("ui_run_log_errors" in doc)
    legacy_top_errors = _dedup_str_list(doc.get("log_errors") or ())
    doc["rpc_run_log_errors"] = _dedup_str_list(doc.get("rpc_run_log_errors") or ())
    doc["ui_run_log_errors"] = _dedup_str_list(doc.get("ui_run_log_errors") or ())

    merged_raw: Dict[str, Dict[str, Any]] = {}
    for section in ("scenarios", "journeys", "ui_scenarios"):
        sub = doc.get(section)
        if isinstance(sub, Mapping):
            for raw_k, raw_v in sub.items():
                if not isinstance(raw_v, Mapping):
                    continue
                k = str(raw_k).strip()
                if not k:
                    continue
                if k not in canonical_set:
                    mapped = resolve_catalog_key(k)
                    if mapped is not None:
                        k = mapped
                prev = merged_raw.get(k, {})
                combined = dict(prev)
                for fk, fv in raw_v.items():
                    if fv is not None or fk not in combined:
                        combined[fk] = fv
                merged_raw[k] = combined

    doc_defaults = {
        "git_sha": doc.get("git_sha"),
        "recorded_at": doc.get("recorded_at"),
        "result_dir": doc.get("result_dir"),
        "client_version": doc.get("client_version"),
        "client_build": doc.get("client_build"),
        "real": doc.get("real"),
        "client_guards_off": doc.get("client_guards_off"),
    }

    normalized_all: Dict[str, Dict[str, Any]] = {}
    for k, val in merged_raw.items():
        normalized_all[k] = _normalize_entry(k, val, doc_defaults)

    # Preserve any unattributed legacy top-level log errors so migration never drops them.
    if not had_split_run_errors and legacy_top_errors:
        entry_err_set = set()
        for ent in normalized_all.values():
            entry_err_set.update(ent.get("log_errors") or ())
        unattributed = [e for e in legacy_top_errors if e not in entry_err_set]
        if unattributed:
            doc["rpc_run_log_errors"] = _dedup_str_list(
                list(doc["rpc_run_log_errors"]) + unattributed
            )

    if doc.get("rpc_commit") is None:
        rpc_commits = [e.get("rpc_commit") for e in normalized_all.values() if e.get("rpc_commit")]
        doc["rpc_commit"] = rpc_commits[0] if rpc_commits else None
    if doc.get("rpc_last_run_at") is None:
        rpc_times = [e.get("rpc_last_run_at") for e in normalized_all.values() if e.get("rpc_last_run_at")]
        doc["rpc_last_run_at"] = rpc_times[0] if rpc_times else None
    if doc.get("rpc_result_dir") is None:
        rpc_dirs = [e.get("rpc_result_dir") for e in normalized_all.values() if e.get("rpc_result_dir")]
        doc["rpc_result_dir"] = rpc_dirs[0] if rpc_dirs else None
    if doc.get("ui_commit") is None:
        ui_commits = [e.get("ui_commit") for e in normalized_all.values() if e.get("ui_commit")]
        doc["ui_commit"] = ui_commits[0] if ui_commits else None
    if doc.get("ui_last_run_at") is None:
        ui_times = [e.get("ui_last_run_at") for e in normalized_all.values() if e.get("ui_last_run_at")]
        doc["ui_last_run_at"] = ui_times[0] if ui_times else None
    if doc.get("ui_result_dir") is None:
        ui_dirs = [e.get("ui_result_dir") for e in normalized_all.values() if e.get("ui_result_dir")]
        doc["ui_result_dir"] = ui_dirs[0] if ui_dirs else None

    journeys_out: Dict[str, Dict[str, Any]] = {}
    scenarios_out: Dict[str, Dict[str, Any]] = {}
    ui_scenarios_out: Dict[str, Dict[str, Any]] = {}

    for jid in all_ids:
        if jid in normalized_all:
            journeys_out[jid] = dict(normalized_all[jid])
            scenarios_out[jid] = dict(normalized_all[jid])

    for spec in UI_SCENARIO_CATALOG:
        if spec.key in normalized_all:
            ent = dict(normalized_all[spec.key])
            ui_scenarios_out[spec.key] = ent
            scenarios_out[spec.key] = dict(ent)
            if spec.is_canonical_journey and spec.journey_id:
                journeys_out[spec.journey_id] = dict(ent)

    for k in sorted(normalized_all.keys()):
        if k not in scenarios_out:
            ent = dict(normalized_all[k])
            scenarios_out[k] = ent
            if ent.get("ui_passed") is not None or ent.get("ui_scenario_file"):
                ui_scenarios_out[k] = dict(ent)
            else:
                journeys_out[k] = dict(ent)

    doc["journeys"] = journeys_out
    doc["scenarios"] = scenarios_out
    doc["ui_scenarios"] = ui_scenarios_out
    return _refresh_scorecard_rollups(doc, canonical_ids=all_ids, smoke_ids=smoke_ids)


def summarize_scorecard(
    doc: Mapping[str, Any],
    canonical_ids: Optional[Sequence[str]] = None,
    smoke_ids: Optional[Sequence[str]] = None,
) -> Dict[str, Any]:
    """Compute machine-readable & formatted RPC vs UI coverage counters."""
    if canonical_ids is None or smoke_ids is None:
        loaded_all, loaded_smoke = load_canonical_journey_ids()
        if canonical_ids is None:
            canonical_ids = loaded_all
        if smoke_ids is None:
            raw_smoke = doc.get("smoke_required")
            smoke_ids = tuple(raw_smoke) if isinstance(raw_smoke, list) and raw_smoke else loaded_smoke

    journeys = doc.get("journeys") if isinstance(doc.get("journeys"), Mapping) else {}
    scenarios = doc.get("scenarios") if isinstance(doc.get("scenarios"), Mapping) else {}
    ui_scenarios = doc.get("ui_scenarios") if isinstance(doc.get("ui_scenarios"), Mapping) else {}

    rpc_passed = 0
    rpc_failed = 0
    rpc_not_run = 0
    combined_passed = 0
    dual_verified = 0
    for jid in canonical_ids:
        ent = journeys.get(jid) if isinstance(journeys.get(jid), Mapping) else scenarios.get(jid)
        if not isinstance(ent, Mapping):
            rpc_not_run += 1
            continue
        rp = ent.get("rpc_passed")
        up = ent.get("ui_passed")
        if rp is True:
            rpc_passed += 1
        elif rp is False:
            rpc_failed += 1
        else:
            rpc_not_run += 1
        if ent.get("passed") is True:
            combined_passed += 1
        if rp is True and up is True and ent.get("passed") is True:
            dual_verified += 1

    smoke_passed = 0
    for sid in smoke_ids:
        ent = journeys.get(sid) if isinstance(journeys.get(sid), Mapping) else scenarios.get(sid)
        if isinstance(ent, Mapping) and ent.get("passed") is True:
            smoke_passed += 1

    ui_passed = 0
    ui_failed = 0
    ui_not_run = 0
    ui_steps_passed = 0
    ui_steps_total = 0
    failure_screenshots: Dict[str, List[str]] = {}
    per_ui_scenario: Dict[str, Dict[str, Any]] = {}

    for spec in UI_SCENARIO_CATALOG:
        ent = (
            ui_scenarios.get(spec.key)
            if isinstance(ui_scenarios.get(spec.key), Mapping)
            else scenarios.get(spec.key)
        )
        step_total = spec.expected_steps
        step_passed = 0
        u_pass: Optional[bool] = None
        shots: List[str] = []
        status = "not_run"
        if isinstance(ent, Mapping):
            u_pass = _coerce_optional_bool(ent.get("ui_passed"))
            step_total = _coerce_nonneg_int(ent.get("ui_steps_total"), default=spec.expected_steps)
            if step_total == 0:
                step_total = spec.expected_steps
            step_passed = min(_coerce_nonneg_int(ent.get("ui_steps_passed"), default=0), step_total)
            shots = _dedup_str_list(ent.get("ui_failure_screenshots") or ())
            status = str(ent.get("status") or ("passed" if u_pass else "not_run"))
        ui_steps_total += step_total
        ui_steps_passed += step_passed
        if u_pass is True:
            ui_passed += 1
        elif u_pass is False:
            ui_failed += 1
        else:
            ui_not_run += 1
        if shots:
            failure_screenshots[spec.key] = shots
        per_ui_scenario[spec.key] = {
            "scenario_file": spec.filename,
            "scenario_id": spec.scenario_id,
            "journey_id": spec.journey_id,
            "ui_passed": u_pass,
            "ui_steps_passed": step_passed,
            "ui_steps_total": step_total,
            "ui_failure_screenshots": shots,
            "status": status,
        }

    rpc_total = len(canonical_ids)
    ui_total = len(UI_SCENARIO_CATALOG)
    formatted = (
        "rpc_passed: %d/%d, ui_passed: %d/%d (%d/%d steps)"
        % (rpc_passed, rpc_total, ui_passed, ui_total, ui_steps_passed, ui_steps_total)
    )
    return {
        "rpc_passed": rpc_passed,
        "rpc_failed": rpc_failed,
        "rpc_not_run": rpc_not_run,
        "rpc_total": rpc_total,
        "ui_passed": ui_passed,
        "ui_failed": ui_failed,
        "ui_not_run": ui_not_run,
        "ui_total": ui_total,
        "ui_steps_passed": ui_steps_passed,
        "ui_steps_total": ui_steps_total,
        "combined_journeys_passed": combined_passed,
        "combined_journeys_total": rpc_total,
        "dual_verified_journeys": dual_verified,
        "smoke_passed": smoke_passed,
        "smoke_required": len(smoke_ids),
        "ui_failure_screenshots": failure_screenshots,
        "ui_failure_screenshots_count": sum(len(v) for v in failure_screenshots.values()),
        "ui_scenarios": per_ui_scenario,
        "formatted": formatted,
    }


def format_coverage_summary_line(doc_or_summary: Mapping[str, Any]) -> str:
    """Return concise single-line `rpc_passed: X/29, ui_passed: Y/6 (Z/358 steps)` summary."""
    if "formatted" in doc_or_summary and "rpc_total" in doc_or_summary:
        return str(doc_or_summary["formatted"])
    summary = (
        doc_or_summary.get("coverage_summary")
        if isinstance(doc_or_summary.get("coverage_summary"), Mapping)
        else summarize_scorecard(doc_or_summary)
    )
    return str(summary["formatted"])


def format_coverage_report(doc: Mapping[str, Any]) -> str:
    """Render a clear multi-line console coverage summary for RPC + UI layers."""
    summary = (
        doc.get("coverage_summary")
        if isinstance(doc.get("coverage_summary"), Mapping)
        else summarize_scorecard(doc)
    )
    lines = [
        summary["formatted"],
        "  combined_journeys: %d/%d (smoke: %d/%d, dual_verified: %d/%d)"
        % (
            summary["combined_journeys_passed"],
            summary["combined_journeys_total"],
            summary["smoke_passed"],
            summary["smoke_required"],
            summary["dual_verified_journeys"],
            summary["combined_journeys_total"],
        ),
    ]
    per_ui = summary.get("ui_scenarios") or {}
    for spec in UI_SCENARIO_CATALOG:
        info = per_ui.get(spec.key) or {}
        u_pass = info.get("ui_passed")
        badge = "PASS" if u_pass is True else ("FAIL" if u_pass is False else "NOT_RUN")
        line = "  ui %-16s [%s] %d/%d steps (%s)" % (
            spec.key,
            badge,
            int(info.get("ui_steps_passed", 0) or 0),
            int(info.get("ui_steps_total", spec.expected_steps) or spec.expected_steps),
            spec.filename,
        )
        shots = info.get("ui_failure_screenshots") or []
        if shots:
            line += " screenshots=%s" % ", ".join(shots)
        lines.append(line)
    return "\n".join(lines)


def _refresh_scorecard_rollups(
    doc: Dict[str, Any],
    canonical_ids: Sequence[str],
    smoke_ids: Sequence[str],
) -> Dict[str, Any]:
    """Recompute deterministic top-level `log_errors`, `coverage_summary`, and `baseline_summary`."""
    all_entry_errors: List[str] = []
    seen_entry_keys = set()
    for section in ("journeys", "scenarios", "ui_scenarios"):
        sub = doc.get(section)
        if not isinstance(sub, Mapping):
            continue
        for k, ent in sub.items():
            if k in seen_entry_keys or not isinstance(ent, Mapping):
                continue
            seen_entry_keys.add(k)
            all_entry_errors.extend(ent.get("log_errors") or ())

    top_errors = _dedup_str_list(
        list(doc.get("rpc_run_log_errors") or ())
        + list(doc.get("ui_run_log_errors") or ())
        + all_entry_errors
    )
    doc["log_errors"] = top_errors

    summary = summarize_scorecard(doc, canonical_ids=canonical_ids, smoke_ids=smoke_ids)
    doc["coverage_summary"] = summary

    prev_bs = doc.get("baseline_summary")
    bs = dict(prev_bs) if isinstance(prev_bs, Mapping) else {}
    bs["total_journeys"] = summary["combined_journeys_total"]
    bs["passed_count"] = summary["combined_journeys_passed"]
    bs["failed_count"] = summary["combined_journeys_total"] - summary["combined_journeys_passed"]
    bs["smoke_passed_count"] = summary["smoke_passed"]
    bs["smoke_required_count"] = summary["smoke_required"]
    bs["rpc_passed_count"] = summary["rpc_passed"]
    bs["ui_passed_count"] = summary["ui_passed"]
    bs["ui_total_count"] = summary["ui_total"]
    bs["ui_steps_passed"] = summary["ui_steps_passed"]
    bs["ui_steps_total"] = summary["ui_steps_total"]
    doc["baseline_summary"] = bs
    return doc


def load_scorecard(
    path: Path,
    client_journeys_path: Optional[Path] = None,
) -> Dict[str, Any]:
    """Load and normalize `supervisor_journeys.json` (fail-closed on corrupt JSON)."""
    target = Path(path)
    if not target.exists():
        return make_empty_scorecard(client_journeys_path=client_journeys_path)
    try:
        raw_text = target.read_text(encoding="utf-8")
        raw_doc = json.loads(raw_text)
    except Exception as exc:
        raise ScorecardError(
            "Failed to read or parse scorecard %s: %s" % (target, exc)
        ) from exc
    return normalize_scorecard_doc(raw_doc, client_journeys_path=client_journeys_path)


def write_scorecard_atomic(path: Path, doc: Mapping[str, Any]) -> Path:
    """Atomically write `supervisor_journeys.json` via temp file + fsync + `os.replace`."""
    target = Path(path)
    target.parent.mkdir(parents=True, exist_ok=True)
    payload = json.dumps(doc, indent=2, default=str) + "\n"
    fd, tmp_name = tempfile.mkstemp(
        prefix=".%s." % target.name,
        suffix=".tmp",
        dir=str(target.parent),
    )
    tmp_path = Path(tmp_name)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as handle:
            handle.write(payload)
            handle.flush()
            os.fsync(handle.fileno())
        os.replace(str(tmp_path), str(target))
    except Exception:
        try:
            if tmp_path.exists():
                tmp_path.unlink()
        except OSError:
            pass
        raise
    return target


def _extract_ui_failure_screenshots(raw_entry: Mapping[str, Any]) -> List[str]:
    shots: List[Any] = []
    raw_list = raw_entry.get("ui_failure_screenshots")
    if isinstance(raw_list, list):
        shots.extend(raw_list)
    fail_obj = raw_entry.get("failure")
    if isinstance(fail_obj, Mapping) and fail_obj.get("screenshot"):
        shots.append(fail_obj.get("screenshot"))
    if raw_entry.get("screenshot"):
        shots.append(raw_entry.get("screenshot"))
    steps = raw_entry.get("steps")
    if isinstance(steps, list):
        for st in steps:
            if isinstance(st, Mapping) and st.get("screenshot"):
                shots.append(st.get("screenshot"))
    return _dedup_str_list(shots)


def _sync_entry_into_sections(
    doc: Dict[str, Any],
    key: str,
    entry: Dict[str, Any],
    *,
    canonical_set: set,
    is_ui_entry: bool,
) -> None:
    spec = UI_SCENARIO_BY_KEY.get(key)
    doc.setdefault("scenarios", {})[key] = dict(entry)
    if key in canonical_set or (spec is not None and spec.is_canonical_journey):
        jid = spec.journey_id if (spec is not None and spec.journey_id) else key
        doc.setdefault("journeys", {})[jid] = dict(entry)
    if is_ui_entry or spec is not None:
        doc.setdefault("ui_scenarios", {})[key] = dict(entry)


def _reorder_scorecard_sections(
    doc: Dict[str, Any],
    canonical_ids: Sequence[str],
) -> None:
    raw_j = doc.get("journeys") or {}
    raw_s = doc.get("scenarios") or {}
    raw_u = doc.get("ui_scenarios") or {}

    ordered_j: Dict[str, Dict[str, Any]] = {}
    for jid in canonical_ids:
        if jid in raw_j:
            ordered_j[jid] = raw_j[jid]
    for k in sorted(raw_j.keys()):
        if k not in ordered_j:
            ordered_j[k] = raw_j[k]

    ordered_u: Dict[str, Dict[str, Any]] = {}
    for spec in UI_SCENARIO_CATALOG:
        if spec.key in raw_u:
            ordered_u[spec.key] = raw_u[spec.key]
    for k in sorted(raw_u.keys()):
        if k not in ordered_u:
            ordered_u[k] = raw_u[k]

    ordered_s: Dict[str, Dict[str, Any]] = {}
    for jid in canonical_ids:
        if jid in raw_s:
            ordered_s[jid] = raw_s[jid]
    for spec in UI_SCENARIO_CATALOG:
        if spec.key in raw_s and spec.key not in ordered_s:
            ordered_s[spec.key] = raw_s[spec.key]
    for k in sorted(raw_s.keys()):
        if k not in ordered_s:
            ordered_s[k] = raw_s[k]

    doc["journeys"] = ordered_j
    doc["scenarios"] = ordered_s
    doc["ui_scenarios"] = ordered_u


def merge_rpc_results_into_scorecard(
    doc: Mapping[str, Any],
    rpc_result: Mapping[str, Any],
    *,
    result_dir: Optional[str] = None,
    git_sha: Optional[str] = None,
    recorded_at: Optional[str] = None,
    real: Optional[bool] = None,
    expected_journey_ids: Optional[Sequence[str]] = None,
    returncode: Optional[int] = None,
    client_journeys_path: Optional[Path] = None,
) -> Dict[str, Any]:
    """Merge a `run_journeys` `result.json` payload into a scorecard without clobbering `ui_*`."""
    all_ids, default_smoke_ids = load_canonical_journey_ids(client_journeys_path)
    canonical_set = set(all_ids)
    updated = normalize_scorecard_doc(doc, client_journeys_path=client_journeys_path)
    smoke_ids = tuple(updated.get("smoke_required") or default_smoke_ids)

    now_iso = recorded_at or utc_now_iso()
    run_sha = (
        str(git_sha).strip()
        if isinstance(git_sha, str) and git_sha.strip()
        else (
            str(rpc_result.get("git_sha") or rpc_result.get("server_commit") or "").strip()
            or detect_git_head()
            or updated.get("git_sha")
        )
    )
    run_ver = str(rpc_result.get("client_version") or "").strip() or updated.get("client_version")
    run_build = _coerce_optional_int_build(rpc_result.get("client_build"))
    if run_build is None:
        run_build = updated.get("client_build")
    run_dir = str(result_dir) if result_dir else updated.get("rpc_result_dir")

    raw_journeys = rpc_result.get("journeys")
    if not isinstance(raw_journeys, Mapping):
        raw_journeys = {}

    if real is None:
        if raw_journeys:
            real_flag = any(
                isinstance(v, Mapping) and (v.get("real_client_verified") is True or v.get("passed") is True)
                for v in raw_journeys.values()
            )
            if not real_flag:
                real_flag = bool(rpc_result.get("client_app_present", False)) and int(
                    rpc_result.get("concurrent_clients_tested", 0) or 0
                ) > 0
        else:
            real_flag = bool(updated.get("real", False))
    else:
        real_flag = bool(real)

    global_rpc_errs = _dedup_str_list(
        list(rpc_result.get("unattributed_log_errors") or ())
        + list(rpc_result.get("stale_errors") or ())
        + list(rpc_result.get("driver_errors") or ())
    )
    if returncode is not None and int(returncode) != 0 and not global_rpc_errs:
        any_failed = any(
            not (isinstance(v, Mapping) and v.get("passed") is True)
            for v in raw_journeys.values()
        )
        if not raw_journeys or not any_failed:
            global_rpc_errs.append(
                "run_journeys exited with non-zero code %d" % int(returncode)
            )
    updated["rpc_run_log_errors"] = global_rpc_errs

    target_ids: List[str] = list(raw_journeys.keys())
    for exp_id in (expected_journey_ids or ()):
        eid = str(exp_id).strip()
        if eid and eid not in target_ids:
            target_ids.append(eid)

    doc_defaults = {
        "git_sha": run_sha,
        "recorded_at": now_iso,
        "result_dir": run_dir,
        "client_version": run_ver,
        "client_build": run_build,
        "real": real_flag,
        "client_guards_off": bool(rpc_result.get("client_guards_off", False)),
    }

    for jid in target_ids:
        raw_ent = raw_journeys.get(jid)
        existing = (
            updated["journeys"].get(jid)
            or updated["scenarios"].get(jid)
            or updated["ui_scenarios"].get(jid)
        )
        merged_ent = _normalize_entry(jid, existing, doc_defaults)

        if not isinstance(raw_ent, Mapping):
            rpc_errs = ["RPC journey %r missing from result.json" % (jid,)]
            rpc_ok = False
            rpc_ev = rpc_errs[0]
        else:
            rpc_errs = _dedup_str_list(raw_ent.get("log_errors") or ())
            claimed_pass = raw_ent.get("passed") is True
            if real_flag and raw_ent.get("real_client_verified") is False:
                claimed_pass = False
                if not rpc_errs:
                    rpc_errs.append("RPC journey %r lacked real_client_verified=true" % (jid,))
            rpc_ok = claimed_pass and (len(rpc_errs) == 0)
            rpc_ev = str(raw_ent.get("evidence") or "")
            if raw_ent.get("worker_id") is not None:
                merged_ent["worker_id"] = raw_ent.get("worker_id")
            if "client_guards_off" in raw_ent:
                merged_ent["client_guards_off"] = bool(raw_ent.get("client_guards_off"))
            if "guard_hits_count" in raw_ent:
                merged_ent["guard_hits_count"] = _coerce_nonneg_int(raw_ent.get("guard_hits_count"), 0)

        merged_ent["rpc_passed"] = rpc_ok
        merged_ent["rpc_log_errors"] = rpc_errs
        merged_ent["rpc_last_run_at"] = now_iso
        merged_ent["rpc_commit"] = run_sha
        merged_ent["rpc_result_dir"] = run_dir
        merged_ent["rpc_evidence"] = rpc_ev
        merged_ent["real"] = real_flag
        merged_ent["git_sha"] = run_sha
        if run_ver:
            merged_ent["client_version"] = run_ver
        if run_build is not None:
            merged_ent["client_build"] = run_build
        if run_dir:
            merged_ent["result_dir"] = run_dir

        merged_ent = _normalize_entry(jid, merged_ent, doc_defaults)
        _sync_entry_into_sections(
            updated,
            jid,
            merged_ent,
            canonical_set=canonical_set,
            is_ui_entry=(merged_ent.get("ui_passed") is not None),
        )

    updated["git_sha"] = run_sha
    if run_ver:
        updated["client_version"] = run_ver
    if run_build is not None:
        updated["client_build"] = run_build
    updated["real"] = bool(real_flag)
    updated["recorded_at"] = now_iso
    if run_dir:
        updated["result_dir"] = run_dir
        updated["rpc_result_dir"] = run_dir
    updated["rpc_last_run_at"] = now_iso
    updated["rpc_commit"] = run_sha
    if "client_guards_off" in rpc_result:
        updated["client_guards_off"] = bool(rpc_result.get("client_guards_off"))

    _reorder_scorecard_sections(updated, canonical_ids=all_ids)
    return _refresh_scorecard_rollups(updated, canonical_ids=all_ids, smoke_ids=smoke_ids)


def merge_ui_results_into_scorecard(
    doc: Mapping[str, Any],
    ui_result: Mapping[str, Any],
    *,
    result_dir: Optional[str] = None,
    git_sha: Optional[str] = None,
    recorded_at: Optional[str] = None,
    real: bool = True,
    expected_catalog_keys: Optional[Sequence[str]] = None,
    returncode: Optional[int] = None,
    client_journeys_path: Optional[Path] = None,
) -> Dict[str, Any]:
    """Merge a `ScenarioRunner` `result.json` payload into a scorecard without clobbering `rpc_*`."""
    all_ids, default_smoke_ids = load_canonical_journey_ids(client_journeys_path)
    canonical_set = set(all_ids)
    updated = normalize_scorecard_doc(doc, client_journeys_path=client_journeys_path)
    smoke_ids = tuple(updated.get("smoke_required") or default_smoke_ids)

    now_iso = recorded_at or utc_now_iso()
    run_sha = (
        str(git_sha).strip()
        if isinstance(git_sha, str) and git_sha.strip()
        else (
            str(ui_result.get("server_commit") or ui_result.get("git_sha") or "").strip()
            or detect_git_head()
            or updated.get("git_sha")
        )
    )
    run_ver = str(ui_result.get("client_version") or "").strip() or updated.get("client_version")
    run_build = _coerce_optional_int_build(ui_result.get("client_build"))
    if run_build is None:
        run_build = updated.get("client_build")
    run_dir = str(result_dir) if result_dir else updated.get("ui_result_dir")

    raw_journeys = ui_result.get("journeys")
    if not isinstance(raw_journeys, Mapping):
        raw_journeys = {}

    mapped_results: Dict[str, Tuple[str, Mapping[str, Any]]] = {}
    for raw_key, raw_val in raw_journeys.items():
        if not isinstance(raw_val, Mapping):
            continue
        catalog_key = (
            resolve_catalog_key(raw_key)
            or resolve_catalog_key(raw_val.get("scenario_file"))
            or resolve_catalog_key(raw_val.get("scenario_id"))
            or str(raw_key).strip()
        )
        if catalog_key:
            mapped_results[catalog_key] = (str(raw_key), raw_val)

    target_keys: List[str] = []
    for exp_k in (expected_catalog_keys or ()):
        resolved = resolve_catalog_key(exp_k) or str(exp_k).strip()
        if resolved and resolved not in target_keys:
            target_keys.append(resolved)
    for mk in mapped_results.keys():
        if mk not in target_keys:
            target_keys.append(mk)

    doc_defaults = {
        "git_sha": run_sha,
        "recorded_at": now_iso,
        "result_dir": run_dir,
        "client_version": run_ver,
        "client_build": run_build,
        "real": bool(real),
        "client_guards_off": bool(ui_result.get("client_guards_off", False)),
    }

    entry_errs_collected = set()
    any_ui_failed = False

    for key in target_keys:
        spec = UI_SCENARIO_BY_KEY.get(key)
        existing = (
            updated["ui_scenarios"].get(key)
            or updated["journeys"].get(key)
            or updated["scenarios"].get(key)
        )
        merged_ent = _normalize_entry(key, existing, doc_defaults)
        pair = mapped_results.get(key)

        if pair is None:
            ui_errs = ["Expected UI scenario %r missing from ScenarioRunner result.json" % (key,)]
            ui_ok = False
            steps_passed = 0
            steps_total = spec.expected_steps if spec is not None else 0
            shots: List[str] = []
            ui_ev = ui_errs[0]
            scen_file = spec.filename if spec is not None else merged_ent.get("ui_scenario_file")
            scen_id = spec.scenario_id if spec is not None else merged_ent.get("ui_scenario_id")
        else:
            raw_key, raw_ent = pair
            ui_errs = _dedup_str_list(raw_ent.get("log_errors") or ())
            raw_steps = raw_ent.get("steps")
            steps_valid_list = isinstance(raw_steps, list)
            step_dicts = [s for s in raw_steps if isinstance(s, Mapping)] if steps_valid_list else []

            explicit_total = _coerce_nonneg_int(raw_ent.get("ui_steps_total"), default=0)
            if spec is not None:
                steps_total = max(explicit_total, spec.expected_steps)
            elif explicit_total > 0:
                steps_total = explicit_total
            else:
                steps_total = len(step_dicts)

            if steps_valid_list:
                steps_passed = sum(1 for s in step_dicts if s.get("passed") is True)
            else:
                steps_passed = 0
            if steps_total > 0 and steps_passed > steps_total:
                steps_passed = steps_total

            claimed_pass = raw_ent.get("passed") is True
            has_failure_obj = raw_ent.get("failure") is not None
            is_ui_flag = raw_ent.get("ui_scenario") is not False

            integrity_errors: List[str] = []
            if claimed_pass:
                if not is_ui_flag:
                    integrity_errors.append(
                        "UI scenario %r marked ui_scenario=false" % (key,)
                    )
                if has_failure_obj:
                    integrity_errors.append(
                        "UI scenario %r claimed passed=true despite non-null failure payload" % (key,)
                    )
                if not steps_valid_list or len(step_dicts) == 0:
                    integrity_errors.append(
                        "UI scenario %r missing executed step records" % (key,)
                    )
                elif steps_total > 0 and steps_passed < steps_total:
                    integrity_errors.append(
                        "UI scenario %r only passed %d/%d steps" % (key, steps_passed, steps_total)
                    )
            ui_errs = _dedup_str_list(list(ui_errs) + integrity_errors)

            ui_ok = (
                claimed_pass
                and is_ui_flag
                and (not has_failure_obj)
                and (len(ui_errs) == 0)
                and steps_valid_list
                and (len(step_dicts) > 0)
                and (steps_total > 0)
                and (steps_passed >= steps_total)
            )
            shots = [] if ui_ok else _extract_ui_failure_screenshots(raw_ent)
            ui_ev = str(raw_ent.get("evidence") or "")
            if integrity_errors:
                ui_ev = (ui_ev + "; " if ui_ev else "") + "; ".join(integrity_errors)
            scen_file = (
                str(raw_ent.get("scenario_file") or "").strip()
                or (spec.filename if spec is not None else merged_ent.get("ui_scenario_file"))
            )
            scen_id = (
                str(raw_ent.get("scenario_id") or "").strip()
                or (spec.scenario_id if spec is not None else raw_key)
            )
            if "client_guards_off" in raw_ent:
                merged_ent["client_guards_off"] = bool(raw_ent.get("client_guards_off"))
            if "guard_hits_count" in raw_ent:
                merged_ent["guard_hits_count"] = _coerce_nonneg_int(raw_ent.get("guard_hits_count"), 0)

        if not ui_ok:
            any_ui_failed = True
        entry_errs_collected.update(ui_errs)

        merged_ent["ui_passed"] = ui_ok
        merged_ent["ui_scenario_file"] = scen_file
        merged_ent["ui_scenario_id"] = scen_id
        merged_ent["ui_steps_passed"] = steps_passed
        merged_ent["ui_steps_total"] = steps_total
        merged_ent["ui_failure_screenshots"] = shots
        merged_ent["ui_log_errors"] = ui_errs
        merged_ent["ui_last_run_at"] = now_iso
        merged_ent["ui_commit"] = run_sha
        merged_ent["ui_result_dir"] = run_dir
        merged_ent["ui_evidence"] = ui_ev
        merged_ent["real"] = bool(real)
        merged_ent["git_sha"] = run_sha
        if run_ver:
            merged_ent["client_version"] = run_ver
        if run_build is not None:
            merged_ent["client_build"] = run_build
        if run_dir:
            merged_ent["result_dir"] = run_dir

        merged_ent = _normalize_entry(key, merged_ent, doc_defaults)
        _sync_entry_into_sections(
            updated,
            key,
            merged_ent,
            canonical_set=canonical_set,
            is_ui_entry=True,
        )

    top_ui_errors = [
        e
        for e in _dedup_str_list(ui_result.get("log_errors") or ())
        if e not in entry_errs_collected
    ]
    if returncode is not None and int(returncode) != 0 and not any_ui_failed and not top_ui_errors:
        top_ui_errors.append("ScenarioRunner exited with non-zero code %d" % int(returncode))
    updated["ui_run_log_errors"] = top_ui_errors

    updated["git_sha"] = run_sha
    if run_ver:
        updated["client_version"] = run_ver
    if run_build is not None:
        updated["client_build"] = run_build
    updated["real"] = bool(real)
    updated["recorded_at"] = now_iso
    if run_dir:
        updated["result_dir"] = run_dir
        updated["ui_result_dir"] = run_dir
    updated["ui_last_run_at"] = now_iso
    updated["ui_commit"] = run_sha
    if "client_guards_off" in ui_result:
        updated["client_guards_off"] = bool(ui_result.get("client_guards_off"))

    _reorder_scorecard_sections(updated, canonical_ids=all_ids)
    return _refresh_scorecard_rollups(updated, canonical_ids=all_ids, smoke_ids=smoke_ids)


def update_scorecard_from_rpc_result(
    scorecard_path: Path,
    rpc_result: Mapping[str, Any],
    *,
    result_dir: Optional[str] = None,
    git_sha: Optional[str] = None,
    recorded_at: Optional[str] = None,
    real: Optional[bool] = None,
    expected_journey_ids: Optional[Sequence[str]] = None,
    returncode: Optional[int] = None,
    client_journeys_path: Optional[Path] = None,
) -> Dict[str, Any]:
    """Load, merge RPC results without clobbering UI state, and atomically write scorecard."""
    doc = load_scorecard(scorecard_path, client_journeys_path=client_journeys_path)
    updated = merge_rpc_results_into_scorecard(
        doc,
        rpc_result,
        result_dir=result_dir,
        git_sha=git_sha,
        recorded_at=recorded_at,
        real=real,
        expected_journey_ids=expected_journey_ids,
        returncode=returncode,
        client_journeys_path=client_journeys_path,
    )
    write_scorecard_atomic(scorecard_path, updated)
    return updated


def update_scorecard_from_ui_result(
    scorecard_path: Path,
    ui_result: Mapping[str, Any],
    *,
    result_dir: Optional[str] = None,
    git_sha: Optional[str] = None,
    recorded_at: Optional[str] = None,
    real: bool = True,
    expected_catalog_keys: Optional[Sequence[str]] = None,
    returncode: Optional[int] = None,
    client_journeys_path: Optional[Path] = None,
) -> Dict[str, Any]:
    """Load, merge UI scenario results without clobbering RPC state, and atomically write scorecard."""
    doc = load_scorecard(scorecard_path, client_journeys_path=client_journeys_path)
    updated = merge_ui_results_into_scorecard(
        doc,
        ui_result,
        result_dir=result_dir,
        git_sha=git_sha,
        recorded_at=recorded_at,
        real=real,
        expected_catalog_keys=expected_catalog_keys,
        returncode=returncode,
        client_journeys_path=client_journeys_path,
    )
    write_scorecard_atomic(scorecard_path, updated)
    return updated


def validate_catalog_files(
    scenarios_dir: Optional[Path] = None,
    loader: Any = None,
) -> Dict[str, Any]:
    """Verify all 6 catalog UI scenario JSON files exist, parse, and validate cleanly."""
    if loader is None:
        if str(HARNESS_DIR) not in sys.path:
            sys.path.insert(0, str(HARNESS_DIR))
        import playtester as _pt  # noqa: E402

        loader = _pt.load_scenario_file

    total_steps = 0
    details: Dict[str, Dict[str, Any]] = {}
    errors: List[str] = []

    for spec in UI_SCENARIO_CATALOG:
        path = spec.resolve_path(scenarios_dir)
        if not path.is_file():
            errors.append("Missing UI scenario file for %s: %s" % (spec.key, path))
            continue
        try:
            loaded = loader(path)
        except Exception as exc:
            errors.append("Failed to validate %s (%s): %s" % (spec.key, path.name, exc))
            continue
        loaded_id = str(loaded.get("id") or "")
        step_count = len(loaded.get("steps") or [])
        if loaded_id != spec.scenario_id:
            errors.append(
                "%s id mismatch: expected %r, got %r" % (path.name, spec.scenario_id, loaded_id)
            )
        if step_count != spec.expected_steps:
            errors.append(
                "%s step count mismatch: expected %d, got %d"
                % (path.name, spec.expected_steps, step_count)
            )
        total_steps += step_count
        details[spec.key] = {
            "filename": spec.filename,
            "scenario_id": loaded_id,
            "journey_id": spec.journey_id,
            "steps": step_count,
            "declared_setup_steps": len(loaded.get("declared_setup_steps") or []),
        }

    return {
        "ok": len(errors) == 0 and len(details) == len(UI_SCENARIO_CATALOG),
        "scenario_count": len(details),
        "expected_scenario_count": len(UI_SCENARIO_CATALOG),
        "total_steps": total_steps,
        "scenarios": details,
        "errors": errors,
    }


def parse_args(argv: Optional[Sequence[str]] = None) -> argparse.Namespace:
    ap = argparse.ArgumentParser(
        description="Inspect, validate, and atomically update dual-layer RPC + UI journey scorecards."
    )
    ap.add_argument(
        "--scorecard",
        default="",
        help="Path to supervisor_journeys.json scorecard file",
    )
    ap.add_argument(
        "--merge-rpc",
        default="",
        metavar="RESULT_JSON",
        help="Merge a run_journeys result.json payload into --scorecard (preserves ui_*)",
    )
    ap.add_argument(
        "--merge-ui",
        default="",
        metavar="RESULT_JSON",
        help="Merge a ScenarioRunner result.json payload into --scorecard (preserves rpc_*)",
    )
    ap.add_argument(
        "--git-sha",
        default="",
        help="Override git commit SHA recorded for merged results",
    )
    ap.add_argument(
        "--result-dir",
        default="",
        help="Override result directory recorded for merged results",
    )
    ap.add_argument(
        "--summarize",
        action="store_true",
        help="Print RPC vs UI coverage summary for --scorecard",
    )
    ap.add_argument(
        "--validate-scenarios",
        action="store_true",
        help="Validate all 6 canonical UI scenario JSON files against ScenarioRunner schema",
    )
    ap.add_argument(
        "--list",
        action="store_true",
        help="List all 6 canonical UI scenarios and their journey mappings",
    )
    ap.add_argument(
        "--json",
        action="store_true",
        dest="as_json",
        help="Emit machine-readable JSON output",
    )
    return ap.parse_args(argv)


def main(argv: Optional[Sequence[str]] = None) -> int:
    args = parse_args(argv)

    if args.list:
        items = [
            {
                "key": s.key,
                "scenario_id": s.scenario_id,
                "filename": s.filename,
                "journey_id": s.journey_id,
                "is_canonical_journey": s.is_canonical_journey,
                "expected_steps": s.expected_steps,
                "title": s.title,
            }
            for s in UI_SCENARIO_CATALOG
        ]
        if args.as_json:
            print(json.dumps({"scenarios": items, "total_steps": sum(s.expected_steps for s in UI_SCENARIO_CATALOG)}, indent=2))
        else:
            for item in items:
                print(
                    "%-16s -> %-28s (%3d steps, journey=%s)"
                    % (item["key"], item["filename"], item["expected_steps"], item["journey_id"] or "standalone")
                )
        return 0

    if args.validate_scenarios:
        res = validate_catalog_files()
        if args.as_json:
            print(json.dumps(res, indent=2))
        elif res["ok"]:
            print(
                "UI scenario catalog valid: %d/%d scenarios, %d total steps"
                % (res["scenario_count"], res["expected_scenario_count"], res["total_steps"])
            )
        else:
            for err in res["errors"]:
                sys.stderr.write("ERROR: %s\n" % err)
        return 0 if res["ok"] else 1

    if args.merge_rpc or args.merge_ui:
        if not args.scorecard:
            sys.stderr.write("ERROR: --scorecard is required with --merge-rpc / --merge-ui\n")
            return 2
        scorecard_path = Path(args.scorecard)
        try:
            updated: Optional[Dict[str, Any]] = None
            if args.merge_rpc:
                rpc_path = Path(args.merge_rpc)
                rpc_payload = json.loads(rpc_path.read_text(encoding="utf-8"))
                updated = update_scorecard_from_rpc_result(
                    scorecard_path,
                    rpc_payload,
                    result_dir=args.result_dir or str(rpc_path.parent),
                    git_sha=args.git_sha or None,
                )
            if args.merge_ui:
                ui_path = Path(args.merge_ui)
                ui_payload = json.loads(ui_path.read_text(encoding="utf-8"))
                updated = update_scorecard_from_ui_result(
                    scorecard_path,
                    ui_payload,
                    result_dir=args.result_dir or str(ui_path.parent),
                    git_sha=args.git_sha or None,
                )
        except Exception as exc:
            sys.stderr.write("ERROR: %s\n" % exc)
            return 1
        assert updated is not None
        if args.as_json:
            print(json.dumps(updated["coverage_summary"], indent=2))
        else:
            print(format_coverage_report(updated))
        return 0

    if args.summarize:
        if not args.scorecard:
            sys.stderr.write("ERROR: --scorecard is required with --summarize\n")
            return 2
        try:
            doc = load_scorecard(Path(args.scorecard))
        except Exception as exc:
            sys.stderr.write("ERROR: %s\n" % exc)
            return 1
        if args.as_json:
            print(json.dumps(doc["coverage_summary"], indent=2))
        else:
            print(format_coverage_report(doc))
        return 0

    sys.stderr.write("Specify one of --list, --validate-scenarios, --summarize, --merge-rpc, or --merge-ui\n")
    return 2


if __name__ == "__main__":
    sys.exit(main())
