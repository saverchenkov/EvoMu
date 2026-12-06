#!/usr/bin/env python3
"""
Multi-Client Real-Client Stress & Concurrency Test Runner (Issue #1757).

Launches 4 to 8 isolated real `EVE.app` client instances (distinct accounts,
characters, per-worker isolated `stage_root`, unique `/settingsprofile=`, and
in-process `uicore` / `sm.RemoteSvc` actions via `EVOMU_BACKGROUND_MODE=order_out`)
against ONE shared `eve-server` + SQLite world with ZERO artificial
`_advance_clock` time-warps.

Usage:
    python3 tools/client-harness/multi_client_stress.py --clients 4 --duration 300 --out out/stress_run
    python3 tools/client-harness/multi_client_stress.py --clients 6 --duration 600 --dry-run
"""

from __future__ import annotations

import argparse
from concurrent.futures import ThreadPoolExecutor, as_completed
from dataclasses import asdict, dataclass, field
from datetime import datetime, timezone
import http.client
import json
import math
import os
from pathlib import Path
import platform
import re
import shutil
import signal
import socket
import sqlite3
import subprocess
import sys
import threading
import time
from typing import Any, Callable, Dict, Iterable, List, Optional, Sequence, Set, Tuple
import urllib.error
import urllib.request

HARNESS_DIR = Path(__file__).resolve().parent
REPO_ROOT = HARNESS_DIR.parent.parent

if str(HARNESS_DIR) not in sys.path:
    sys.path.insert(0, str(HARNESS_DIR))

import guard_registry  # noqa: E402

try:
    import playtester  # noqa: E402
except Exception:  # pragma: no cover - fallback when loaded outside standard harness
    playtester = None  # type: ignore[assignment]


# ---------------------------------------------------------------------------
# Protocol, World & Gate Constants
# ---------------------------------------------------------------------------

MIN_STRESS_CLIENTS = 4
MAX_STRESS_CLIENTS = 8
DEFAULT_STRESS_CLIENTS = 4
DEFAULT_DURATION_SEC = 300.0
DEFAULT_POLL_INTERVAL_SEC = 2.0
DEFAULT_CLIENT_WAIT_SEC = 120.0
DEFAULT_CHURN_INTERVAL_SEC = 45.0
DEFAULT_MAX_RSS_MB = 2048.0
DEFAULT_MAX_RSS_GROWTH_MB = 512.0
DEFAULT_MAX_BOUND_OBJECTS_PER_SESSION = 500
DEFAULT_TICK_LATENCY_WARN_MS = 250.0
DEFAULT_STARTER_BALANCE_ISK = 50_000_000.0
DEFAULT_STARTER_ITEM_QTY = 5000

JITA_SYSTEM_ID = 30000142
JITA_STATION_ID = 60003760
JITA_REGION_ID = 10000002
PERIMETER_SYSTEM_ID = 30000144
DEFAULT_SHARED_TYPE_ID = 34  # Tritanium

# Hard-enforced exclusion list: stress runner must NEVER invoke artificial time-warps.
FORBIDDEN_TIME_WARP_ACTIONS = frozenset(
    {
        "_advance_clock",
        "advance_clock",
        "time_control",
        "timeControl",
        "AdvanceTime",
        "ClearTimers",
        "set_clock_offset",
    }
)

# Exact server failure signatures matched across server.log & lifecycle.jsonl.
SERVER_PANIC_RE = re.compile(
    r"(panicked at|thread '.*' panicked|RUST_BACKTRACE|SIGSEGV|SIGABRT|aborting due to)",
    re.IGNORECASE,
)
SERVER_DEADLOCK_RE = re.compile(
    r"(deadlock detected|potential deadlock|lock inversion deadlock|mutex deadlock|deadlocked)",
    re.IGNORECASE,
)
SERVER_LOCK_RANK_RE = re.compile(
    r"(lock-rank violation|unratcheted.*lock[- ]rank|LOCK_RANK_VIOLATION)",
    re.IGNORECASE,
)
SERVER_UNIMPLEMENTED_RPC_RE = re.compile(
    r"(UnimplementedRPC|Unimplemented RPC)",
)
SERVER_WAL_ERROR_RE = re.compile(
    r"(Durable WAL persistence failure|WAL record sequence|wal_checkpoint.*failed)",
    re.IGNORECASE,
)

# Client failure patterns across exefile stdio/stderr logs and client_tracebacks.log.
CLIENT_TRACEBACK_RE = re.compile(r"Traceback \(most recent call last\):")
CLIENT_EXCEPTION_RE = re.compile(
    r"(EXCEPTION #|Unhandled exception|UnhandlerException|Fatal Python error)",
    re.IGNORECASE,
)
CLIENT_UNEXPECTED_DROP_RE = re.compile(
    r"(Session terminated unexpectedly|Connection lost to machoNet|machoNet disconnect|Unexpected socket EOF)",
    re.IGNORECASE,
)

SAFE_PROFILE_RE = re.compile(r"[^A-Za-z0-9_]")


# ---------------------------------------------------------------------------
# Guardrails & Formatting Helpers
# ---------------------------------------------------------------------------


def utc_now_iso() -> str:
    return datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def sanitize_profile_token(raw: str, fallback: str = "evomu_stress") -> str:
    cleaned = SAFE_PROFILE_RE.sub("_", (raw or "").strip())
    cleaned = re.sub(r"_+", "_", cleaned).strip("_")
    return cleaned or fallback


def validate_client_count(clients: int) -> int:
    if not isinstance(clients, int) or isinstance(clients, bool):
        raise ValueError(f"--clients must be an integer, got {clients!r}")
    if clients < MIN_STRESS_CLIENTS or clients > MAX_STRESS_CLIENTS:
        raise ValueError(
            f"--clients must be between {MIN_STRESS_CLIENTS} and {MAX_STRESS_CLIENTS}, got {clients}"
        )
    return clients


def assert_no_time_warp_action(action_or_method: str, params: Optional[Dict[str, Any]] = None) -> None:
    """Reject any accidental invocation of clock-jumping / time-warp helpers."""
    name = (action_or_method or "").strip()
    if name in FORBIDDEN_TIME_WARP_ACTIONS or name.lower() in {
        m.lower() for m in FORBIDDEN_TIME_WARP_ACTIONS
    }:
        raise RuntimeError(
            f"Time-warp action {name!r} is forbidden in multi-client stress mode (zero _advance_clock)"
        )
    if params:
        act = params.get("action")
        if isinstance(act, dict):
            sub_type = str(act.get("type") or act.get("action") or "").strip()
            if sub_type in FORBIDDEN_TIME_WARP_ACTIONS:
                raise RuntimeError(
                    f"Time-warp sub-action {sub_type!r} is forbidden in multi-client stress mode"
                )
        cmd = str(params.get("command") or params.get("slash") or "").strip().lower()
        if cmd.startswith("/advancetime") or cmd.startswith("/cleartimers"):
            raise RuntimeError(
                f"Time-warp slash command {cmd!r} is forbidden in multi-client stress mode"
            )


def isk_to_cents(amount_isk: float) -> int:
    if isinstance(amount_isk, bool) or not isinstance(amount_isk, (int, float)):
        raise ValueError(f"Invalid ISK amount: {amount_isk!r}")
    if not math.isfinite(float(amount_isk)):
        raise ValueError(f"Non-finite ISK amount: {amount_isk!r}")
    return int(round(float(amount_isk) * 100.0))


def cents_to_isk(cents: int) -> float:
    return float(cents) / 100.0


# ---------------------------------------------------------------------------
# Port Allocation & Per-Worker Isolation Specs
# ---------------------------------------------------------------------------


@dataclass
class StressPortSet:
    """Distinct TCP ports for one shared eve-server + N isolated worker hooks."""

    macho_port: int
    bridge_port: int
    esi_port: int
    quasar_grpc_port: int
    xmpp_port: int
    worker_rpc_ports: List[int]

    def all_ports(self) -> List[int]:
        return [
            self.macho_port,
            self.bridge_port,
            self.esi_port,
            self.quasar_grpc_port,
            self.xmpp_port,
            *self.worker_rpc_ports,
        ]

    def validate_distinct(self) -> None:
        ports = self.all_ports()
        if any(p <= 0 or p > 65535 for p in ports):
            raise ValueError(f"Invalid port in StressPortSet: {ports}")
        if len(set(ports)) != len(ports):
            raise ValueError(f"Ports must be pairwise distinct: {ports}")


def allocate_stress_ports(num_workers: int, host: str = "127.0.0.1") -> StressPortSet:
    """Bind 5 + N loopback sockets simultaneously so the OS assigns pairwise distinct ports."""
    validate_client_count(num_workers)
    total = 5 + num_workers
    sockets: List[socket.socket] = []
    ports: List[int] = []
    try:
        for _ in range(total):
            sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
            sock.bind((host, 0))
            sock.listen(1)
            sockets.append(sock)
            ports.append(int(sock.getsockname()[1]))
    finally:
        for sock in sockets:
            try:
                sock.close()
            except OSError:
                pass
    port_set = StressPortSet(
        macho_port=ports[0],
        bridge_port=ports[1],
        esi_port=ports[2],
        quasar_grpc_port=ports[3],
        xmpp_port=ports[4],
        worker_rpc_ports=ports[5:],
    )
    port_set.validate_distinct()
    return port_set


@dataclass
class WorkerSpec:
    """Isolated runtime configuration and filesystem layout for one real EVE.app worker."""

    worker_index: int
    worker_id: str
    username: str
    password_token: str
    character_name: str
    settings_profile: str
    stage_root: Path
    stage_dir: Path
    stage_cache_dir: Path
    inclient_cfg_path: Path
    logs_dir: Path
    rpc_port: int
    initial_balance_isk: float
    solar_system_id: int = JITA_SYSTEM_ID
    station_id: int = JITA_STATION_ID
    character_id: int = 0
    window_left: int = 0
    window_top: int = 0
    window_width: int = 800
    window_height: int = 600


def build_worker_specs(
    num_workers: int,
    *,
    out_dir: Path,
    stage_root: Path,
    ports: StressPortSet,
    profile_prefix: str = "evomu_stress",
    initial_balance_isk: float = DEFAULT_STARTER_BALANCE_ISK,
    client_build_id: str = "local",
) -> List[WorkerSpec]:
    """Construct N completely disjoint WorkerSpec instances with verified uniqueness."""
    validate_client_count(num_workers)
    ports.validate_distinct()
    if len(ports.worker_rpc_ports) != num_workers:
        raise ValueError(
            f"worker_rpc_ports length ({len(ports.worker_rpc_ports)}) != num_workers ({num_workers})"
        )
    if initial_balance_isk <= 0.0 or not math.isfinite(initial_balance_isk):
        raise ValueError(f"initial_balance_isk must be positive finite, got {initial_balance_isk!r}")

    safe_prefix = sanitize_profile_token(profile_prefix, "evomu_stress")
    safe_build = sanitize_profile_token(client_build_id, "local")
    resolved_out = Path(out_dir).resolve()
    resolved_stage_root = Path(stage_root).resolve()

    specs: List[WorkerSpec] = []
    cols = 4 if num_workers > 4 else 2
    for idx in range(1, num_workers + 1):
        worker_id = f"worker_{idx}"
        w_stage_root = resolved_stage_root / worker_id
        w_stage_dir = w_stage_root / f"client_build_{safe_build}"
        w_cache_dir = w_stage_root / "stage_cache"
        w_logs_dir = resolved_out / "workers" / worker_id / "client_logs"
        w_cfg_path = w_stage_root / f"inclient_cfg_{worker_id}.json"
        row_i = (idx - 1) // cols
        col_i = (idx - 1) % cols
        specs.append(
            WorkerSpec(
                worker_index=idx,
                worker_id=worker_id,
                username=f"stress_w{idx}",
                password_token=f"stress-secret-w{idx}",
                character_name=f"Stress Pilot {idx}",
                settings_profile=f"{safe_prefix}_w{idx}",
                stage_root=w_stage_root,
                stage_dir=w_stage_dir,
                stage_cache_dir=w_cache_dir,
                inclient_cfg_path=w_cfg_path,
                logs_dir=w_logs_dir,
                rpc_port=ports.worker_rpc_ports[idx - 1],
                initial_balance_isk=float(initial_balance_isk),
                solar_system_id=JITA_SYSTEM_ID,
                station_id=JITA_STATION_ID,
                window_left=col_i * 320,
                window_top=row_i * 240,
                window_width=800,
                window_height=600,
            )
        )

    verify_worker_specs_isolation(specs)
    return specs


def verify_worker_specs_isolation(specs: Sequence[WorkerSpec]) -> None:
    """Assert strict per-worker isolation across profiles, directories, accounts, and ports."""
    if not specs:
        raise ValueError("WorkerSpec sequence must not be empty")
    checks = {
        "worker_id": [s.worker_id for s in specs],
        "username": [s.username for s in specs],
        "character_name": [s.character_name for s in specs],
        "settings_profile": [s.settings_profile for s in specs],
        "stage_root": [str(s.stage_root) for s in specs],
        "stage_dir": [str(s.stage_dir) for s in specs],
        "stage_cache_dir": [str(s.stage_cache_dir) for s in specs],
        "inclient_cfg_path": [str(s.inclient_cfg_path) for s in specs],
        "logs_dir": [str(s.logs_dir) for s in specs],
        "rpc_port": [str(s.rpc_port) for s in specs],
    }
    for field_name, vals in checks.items():
        if len(set(vals)) != len(vals):
            raise ValueError(f"Worker isolation violation: duplicate {field_name} values: {vals}")


def _default_eve_app_support_root(platform_name: Optional[str] = None) -> Path:
    plat = (platform_name or platform.system()).lower()
    if plat == "darwin":
        return Path.home() / "Library" / "Application Support" / "CCP" / "EVE"
    return Path.home() / ".local" / "share" / "CCP" / "EVE"


def find_eve_settings_profile_dirs(
    worker_specs: Sequence[WorkerSpec],
    *,
    app_support_root: Optional[Path] = None,
    platform_name: Optional[str] = None,
) -> List[Path]:
    """Locate CCP EVE settings directories created for these stress workers only."""
    root = (
        Path(app_support_root).resolve()
        if app_support_root is not None
        else _default_eve_app_support_root(platform_name)
    )
    if not root.exists() or not root.is_dir():
        return []

    profiles = {s.settings_profile for s in worker_specs if s.settings_profile}
    profile_slugs = {
        str(s.stage_dir.resolve()).lower().replace("/", "_") + "_127.0.0.1"
        for s in worker_specs
    }

    matches: Set[Path] = set()
    try:
        top_entries = list(root.iterdir())
    except OSError:
        return []

    for child in top_entries:
        if not child.is_dir():
            continue
        name = child.name
        if name in profile_slugs:
            matches.add(child)
            continue
        for prof in profiles:
            if (
                name == prof
                or name == f"settings_{prof}"
                or name.endswith(f"_{prof}")
                or f"_{prof}_" in name
            ):
                matches.add(child)
                break
        # Also look one level inside non-stress slugs for `settings_<profile>` subdirs.
        if child not in matches:
            try:
                for sub in child.iterdir():
                    if not sub.is_dir():
                        continue
                    sname = sub.name
                    for prof in profiles:
                        if sname == f"settings_{prof}" or sname == prof:
                            matches.add(sub)
                            break
            except OSError:
                continue

    return sorted(matches, key=lambda p: str(p))


def cleanup_stress_artifacts(
    worker_specs: Sequence[WorkerSpec],
    *,
    remove_stage: bool = True,
    remove_profiles: bool = True,
    app_support_root: Optional[Path] = None,
    platform_name: Optional[str] = None,
) -> Dict[str, Any]:
    """
    Remove per-worker temporary `stage_root` directories and CCP `/settingsprofile=`
    directories while preserving `--out` logs and `result.json`.
    """
    plat_arg = platform_name
    removed_stage_dirs: List[str] = []
    removed_profile_dirs: List[str] = []
    errors: List[str] = []

    if remove_profiles:
        profile_dirs = find_eve_settings_profile_dirs(
            worker_specs,
            app_support_root=app_support_root,
            platform_name=plat_arg,
        )
        for pdir in profile_dirs:
            try:
                if pdir.exists():
                    shutil.rmtree(pdir)
                    removed_profile_dirs.append(str(pdir))
            except OSError as exc:
                errors.append(f"profile cleanup failed for {pdir}: {exc}")

    if remove_stage:
        seen_roots: Set[Path] = set()
        for spec in worker_specs:
            sroot = spec.stage_root
            if sroot in seen_roots:
                continue
            seen_roots.add(sroot)
            try:
                if sroot.exists():
                    shutil.rmtree(sroot)
                    removed_stage_dirs.append(str(sroot))
            except OSError as exc:
                errors.append(f"stage cleanup failed for {sroot}: {exc}")

    return {
        "ok": len(errors) == 0,
        "removed_stage_dirs": removed_stage_dirs,
        "removed_profile_dirs": removed_profile_dirs,
        "errors": errors,
    }


# ---------------------------------------------------------------------------
# Server TOML Config, Client Launch Env, and In-Client Stress Hook Extension
# ---------------------------------------------------------------------------


def _toml_str(val: str) -> str:
    escaped = str(val).replace("\\", "\\\\").replace('"', '\\"')
    return f'"{escaped}"'


def write_stress_server_config(
    config_path: Path,
    *,
    ports: StressPortSet,
    sde_path: Path,
    world_db_path: Path,
    worker_specs: Sequence[WorkerSpec],
) -> Path:
    """Generate eve-server TOML configuring 1 shared server + N distinct starter accounts."""
    ports.validate_distinct()
    verify_worker_specs_isolation(worker_specs)
    lines: List[str] = [
        "# Auto-generated by multi_client_stress.py (Issue #1757)",
        'bind_address = "127.0.0.1"',
        f"macho_port = {ports.macho_port}",
        f"bridge_port = {ports.bridge_port}",
        f"esi_port = {ports.esi_port}",
        f"quasar_grpc_port = {ports.quasar_grpc_port}",
        f"xmpp_port = {ports.xmpp_port}",
        f"sde_path = {_toml_str(str(sde_path))}",
        f"world_db_path = {_toml_str(str(world_db_path))}",
        "scheduled_downtime_enabled = false",
        "",
        "[feature_flags]",
        "enable_quasar_gateway = true",
        "enable_esi_http = true",
        "enable_living_world = true",
        "seed_demo = false",
        "free_fast_checkout_plex = true",
        "starter_plex_balance = 50000",
        "allow_local_dev_gateway_jwt = true",
        "gm_mode = true",
        "",
    ]

    for spec in worker_specs:
        # Alternate bloodline/ancestry/school conservatively across valid starter presets.
        lines.extend(
            [
                "[[player_accounts]]",
                f"username = {_toml_str(spec.username)}",
                f"password_token = {_toml_str(spec.password_token)}",
                "",
                "[player_accounts.starter_character]",
                f"name = {_toml_str(spec.character_name)}",
                "bloodline_id = 1",
                f"gender = {1 if spec.worker_index % 2 == 1 else 0}",
                "ancestry_id = 1",
                "school_id = 11",
                f"solar_system_id = {int(spec.solar_system_id)}",
                f"station_id = {int(spec.station_id)}",
                f"initial_balance_isk = {spec.initial_balance_isk:.2f}",
                "initial_balance_plex = 1000",
                "",
            ]
        )

    config_path.parent.mkdir(parents=True, exist_ok=True)
    config_path.write_text("\n".join(lines), encoding="utf-8")
    return config_path


def render_evomu_stress_hook_source() -> str:
    """
    Render the Python 2.7 + Python 3.x compatible in-client extension staged inside each
    worker's isolated `evomu_py_site/evomu_stress_hook.py`.

    Extends `evomu_playtester_hook.PlaytesterRpcServer._dispatch` in-process so all
    multi-client stress operations run directly via `sm.RemoteSvc(...)` / `uicore` on
    that client's Stackless main thread without touching `tools/client-harness/evomu_playtester_hook.py`.
    """
    return '''# Auto-generated by multi_client_stress.py (Python 2.7 + 3.x compatible)
try:
    import __builtin__
except ImportError:
    import builtins as __builtin__
import sys

_STR_TYPES = (str,) if sys.version_info[0] >= 3 else (str, unicode)
_NUM_TYPES = (int, float) if sys.version_info[0] >= 3 else (int, long, float)


def _safe_str(val):
    try:
        if bytes is not str and isinstance(val, bytes):
            return val.decode("utf-8", "replace")
        return str(val)
    except Exception:
        return repr(val)


def _get_field(obj, key, default=None):
    if obj is None:
        return default
    if isinstance(obj, dict):
        if key in obj:
            return obj[key]
    try:
        if hasattr(obj, "__getitem__") and not isinstance(obj, _STR_TYPES):
            return obj[key]
    except Exception:
        pass
    return getattr(obj, key, default)


def _extract_id(obj, keys=("itemID", "orderID", "fleetID", "mailID", "tradeContainerID", "tradeID", "id")):
    if obj is None:
        return 0
    if isinstance(obj, bool):
        return 0
    if isinstance(obj, _NUM_TYPES):
        try:
            return int(obj)
        except Exception:
            return 0
    for k in keys:
        val = _get_field(obj, k, None)
        if val is not None and not isinstance(val, bool):
            try:
                return int(val)
            except Exception:
                pass
    if isinstance(obj, (list, tuple)) and obj:
        return _extract_id(obj[0], keys=keys)
    return 0


def _live_attr(name, default=None):
    sess = getattr(__builtin__, "session", None)
    if sess is None:
        return default
    return getattr(sess, name, default)


def _isk_to_cents(val):
    if val is None or isinstance(val, bool):
        return 0
    return int(round(float(val) * 100.0))


def _count_bound_objects(sm):
    bound_map = None
    try:
        macho = sm.services.get("machoNet") if hasattr(sm, "services") and isinstance(sm.services, dict) else None
        if macho is None and hasattr(sm, "GetService"):
            macho = sm.GetService("machoNet")
        if macho is not None:
            for attr in ("boundObjects", "_boundObjects", "bound_objects"):
                candidate = getattr(macho, attr, None)
                if isinstance(candidate, dict):
                    bound_map = candidate
                    break
    except Exception:
        bound_map = None
    sess_bound = None
    try:
        sess = getattr(__builtin__, "session", None)
        if sess is not None:
            cand = getattr(sess, "boundObjects", None)
            if isinstance(cand, dict):
                sess_bound = cand
    except Exception:
        sess_bound = None
    if bound_map is not None:
        return len(bound_map)
    if sess_bound is not None:
        return len(sess_bound)
    return 0


def _collect_hangar_items(sm, station_id):
    rows = None
    try:
        inv_res = sm.RemoteSvc("invbroker").MachoBindObject(int(station_id), ("List", (), {}))
        if isinstance(inv_res, tuple) and len(inv_res) >= 2:
            rows = inv_res[1]
        elif isinstance(inv_res, list):
            rows = inv_res
    except Exception:
        rows = None
    if rows is None:
        try:
            bound_inv, _ = sm.RemoteSvc("invbroker").MachoBindObject(int(station_id), None)
            if hasattr(bound_inv, "GetInventoryFromId"):
                hangar = bound_inv.GetInventoryFromId(int(station_id))
                rows = hangar.List(4)
            elif hasattr(bound_inv, "List"):
                rows = bound_inv.List(4)
        except Exception:
            rows = []
    out = []
    for row in (rows or []):
        try:
            item_id = int(_get_field(row, "itemID", 0) or 0)
            type_id = int(_get_field(row, "typeID", 0) or 0)
            qty = int(_get_field(row, "quantity", 0) or 0)
            flag_id = int(_get_field(row, "flagID", _get_field(row, "flag", 0)) or 0)
            loc_id = int(_get_field(row, "locationID", station_id) or station_id)
            if type_id > 0 and qty > 0:
                out.append({
                    "item_id": item_id,
                    "type_id": type_id,
                    "quantity": qty,
                    "flag": flag_id,
                    "location_id": loc_id,
                })
        except Exception:
            continue
    return out


def _find_hangar_item(sm, station_id, type_id, min_qty=1):
    best_id = 0
    best_qty = 0
    for item in _collect_hangar_items(sm, station_id):
        if int(item["type_id"]) == int(type_id) and int(item["quantity"]) >= int(min_qty):
            if int(item["quantity"]) >= best_qty:
                best_id = int(item["item_id"])
                best_qty = int(item["quantity"])
    return best_id, best_qty


def _handle_stress_cmd(srv, method, params):
    sm = srv.sm
    station_id = int(params.get("station_id") or _live_attr("stationid", 60003760) or 60003760)
    region_id = int(params.get("region_id") or _live_attr("regionid", 10000002) or 10000002)
    solar_system_id = int(params.get("solar_system_id") or _live_attr("solarsystemid2", 30000142) or 30000142)

    if method == "stress_session_info":
        char_id = int(_live_attr("charid", 0) or 0)
        return {
            "ok": True,
            "result": {
                "char_id": char_id,
                "user_id": int(_live_attr("userid", 0) or 0),
                "solar_system_id": int(_live_attr("solarsystemid2", 0) or 0),
                "station_id": int(_live_attr("stationid", 0) or 0),
                "ship_id": int(_live_attr("shipid", 0) or 0),
                "fleet_id": int(_live_attr("fleetid", 0) or 0),
                "bound_objects_count": _count_bound_objects(sm),
            },
        }

    if method == "stress_setup_items":
        type_id = int(params.get("type_id", 34))
        qty = int(params.get("quantity", 5000))
        res = sm.RemoteSvc("slash").SlashCmd("/createitem %d %d" % (type_id, qty))
        return {
            "ok": True,
            "result": {
                "type_id": type_id,
                "quantity": qty,
                "item_id": _extract_id(res, ("itemID", "id")),
            },
        }

    if method == "stress_snapshot_state":
        bal_raw = sm.RemoteSvc("account").GetCashBalance(0)
        bal_isk = float(bal_raw) if isinstance(bal_raw, _NUM_TYPES) and not isinstance(bal_raw, bool) else 0.0
        orders_raw = sm.RemoteSvc("marketProxy").GetCharOrders() or []
        orders = []
        for o in orders_raw:
            orders.append({
                "order_id": int(_get_field(o, "orderID", 0) or 0),
                "type_id": int(_get_field(o, "typeID", 0) or 0),
                "bid": bool(_get_field(o, "bid", False)),
                "price_cents": _isk_to_cents(_get_field(o, "price", 0.0) or 0.0),
                "vol_remaining": int(_get_field(o, "volRemaining", 0) or 0),
                "escrow_cents": _isk_to_cents(_get_field(o, "escrow", 0.0) or 0.0),
            })
        items = _collect_hangar_items(sm, station_id)
        items_by_type = {}
        for item in items:
            tid_key = str(item["type_id"])
            items_by_type[tid_key] = int(items_by_type.get(tid_key, 0)) + int(item["quantity"])
        return {
            "ok": True,
            "result": {
                "char_id": int(_live_attr("charid", 0) or 0),
                "balance_isk": bal_isk,
                "balance_cents": _isk_to_cents(bal_isk),
                "orders": orders,
                "items": items,
                "items_by_type": items_by_type,
                "solar_system_id": int(_live_attr("solarsystemid2", 0) or 0),
                "station_id": int(_live_attr("stationid", 0) or 0),
                "ship_id": int(_live_attr("shipid", 0) or 0),
                "bound_objects_count": _count_bound_objects(sm),
            },
        }

    if method == "stress_market_order":
        op = _safe_str(params.get("op", "list")).lower()
        mkt = sm.RemoteSvc("marketProxy")
        type_id = int(params.get("type_id", 34))
        price = float(params.get("price", 10.0))
        qty = int(params.get("quantity", 10))
        if op == "buy":
            res = mkt.PlaceBuyOrder(station_id, type_id, price, qty, -1, 1, 90, False)
            return {"ok": True, "result": {"op": "buy", "order_id": _extract_id(res, ("orderID", "id"))}}
        if op == "sell":
            item_id = int(params.get("item_id", 0) or 0)
            if item_id <= 0:
                item_id, avail = _find_hangar_item(sm, station_id, type_id, min_qty=qty)
            else:
                avail = qty
            if item_id <= 0:
                return {"ok": True, "result": {"op": "sell", "skipped": "no_hangar_stock", "type_id": type_id}}
            res = mkt.PlaceMultiSellOrder(
                [{"stationID": station_id, "typeID": type_id, "itemID": item_id, "price": price, "quantity": min(qty, avail)}],
                False,
                90,
            )
            return {"ok": True, "result": {"op": "sell", "order_id": _extract_id(res, ("orderID", "id"))}}
        if op == "modify":
            order_id = int(params.get("order_id", 0) or 0)
            if order_id <= 0:
                char_orders = mkt.GetCharOrders() or []
                for o in char_orders:
                    if int(_get_field(o, "typeID", 0) or 0) == type_id:
                        order_id = int(_get_field(o, "orderID", 0) or 0)
                        break
            if order_id <= 0:
                return {"ok": True, "result": {"op": "modify", "skipped": "no_open_order"}}
            mkt.ModifyCharOrder(order_id, price, False, True, False)
            return {"ok": True, "result": {"op": "modify", "order_id": order_id}}
        if op == "cancel":
            order_id = int(params.get("order_id", 0) or 0)
            if order_id <= 0:
                char_orders = mkt.GetCharOrders() or []
                if char_orders:
                    order_id = int(_get_field(char_orders[0], "orderID", 0) or 0)
            if order_id <= 0:
                return {"ok": True, "result": {"op": "cancel", "skipped": "no_open_order"}}
            mkt.CancelCharOrder(order_id, region_id)
            return {"ok": True, "result": {"op": "cancel", "order_id": order_id}}
        char_orders = mkt.GetCharOrders() or []
        return {"ok": True, "result": {"op": "list", "count": len(char_orders)}}

    if method == "stress_give_cash":
        target_char_id = int(params["target_char_id"])
        amount_isk = float(params["amount_isk"])
        reason = _safe_str(params.get("reason", "MultiClientStress"))
        sm.RemoteSvc("account").GiveCash(target_char_id, amount_isk, reason)
        return {"ok": True, "result": {"to": target_char_id, "amount_isk": amount_isk}}

    if method == "stress_trade_items":
        role = _safe_str(params.get("role", "initiate")).lower()
        trade_mgr = sm.RemoteSvc("trademgr")
        if role == "initiate":
            partner_id = int(params["partner_char_id"])
            type_id = int(params.get("type_id", 34))
            offer_isk = float(params.get("offer_isk", 0.0))
            item_id, _ = _find_hangar_item(sm, station_id, type_id, min_qty=1)
            t_res = trade_mgr.InitiateTrade(partner_id, station_id)
            list_fn = getattr(t_res, "List", None)
            if callable(list_fn):
                t_info = list_fn()
                trade_id = _extract_id(t_info, ("tradeContainerID", "tradeID", "id"))
                if item_id > 0:
                    t_res.AddItem(item_id)
                if offer_isk > 0.0:
                    t_res.OfferMoney(offer_isk)
                t_res.MakeOffer()
            else:
                trade_id = _extract_id(t_res, ("tradeContainerID", "tradeID", "id"))
                if item_id > 0:
                    trade_mgr.AddItem(trade_id, item_id)
                if offer_isk > 0.0:
                    trade_mgr.OfferMoney(trade_id, offer_isk)
                trade_mgr.MakeOffer(trade_id)
            return {"ok": True, "result": {"trade_id": trade_id, "item_id": item_id}}
        trade_id = int(params["trade_id"])
        res = trade_mgr.MakeOffer(trade_id, True)
        return {"ok": True, "result": {"trade_id": trade_id, "completed": res is not None}}

    if method == "stress_chat_op":
        op = _safe_str(params.get("op", "send")).lower()
        channel_id = _safe_str(params.get("channel_id") or ("solarsystemid2:%d" % solar_system_id))
        xmpp = sm.RemoteSvc("XmppChatMgr")
        if op == "resync":
            chans = xmpp.ResyncSystemChannelAccess(solar_system_id)
            join_res = xmpp.JoinChannel(channel_id)
            members = xmpp.GetMembers(channel_id)
            return {
                "ok": True,
                "result": {
                    "channel_id": channel_id,
                    "system_channels": len(chans or []),
                    "joined": join_res is not None,
                    "member_count": int(_get_field(members, "memberCount", len(members or [])) if not isinstance(members, (list, tuple)) else len(members)),
                },
            }
        if op == "members":
            members = xmpp.GetMembers(channel_id)
            cnt = _get_field(members, "memberCount", None)
            if cnt is None and isinstance(members, (list, tuple, dict)):
                cnt = len(members)
            return {"ok": True, "result": {"channel_id": channel_id, "member_count": int(cnt or 0)}}
        msg = _safe_str(params.get("message", "stress ping"))
        sent = xmpp.SendMessage(channel_id, msg)
        return {"ok": True, "result": {"channel_id": channel_id, "sent": sent is not None}}

    if method == "stress_fleet_op":
        op = _safe_str(params.get("op", "create")).lower()
        fmgr = sm.RemoteSvc("fleetMgr")
        if op == "create":
            fid = _extract_id(fmgr.CreateFleet())
            fl_handler, _ = sm.RemoteSvc("fleetObjectHandler").MachoBindObject(fid, None)
            fleet_svc = sm.GetService("fleet")
            fleet_svc.fleet = fl_handler
            fl_handler.Init(fleet_svc.GetMyShipTypeID(), None, None)
            fleet_svc.InitFleet()
            return {"ok": True, "result": {"fleet_id": fid}}
        if op == "invite":
            target_id = int(params["target_char_id"])
            res = fmgr.Invite(target_id, None, None, 4)
            return {"ok": True, "result": {"invited": target_id, "ok": res is not None}}
        if op == "accept":
            fid = int(params["fleet_id"])
            res = fmgr.AcceptInvite(fid, 0, 0)
            return {"ok": True, "result": {"fleet_id": fid, "accepted": res is not None}}
        if op == "broadcast":
            res = fmgr.SendBroadcast("Target", 0, None, None)
            return {"ok": True, "result": {"broadcast": res is not None}}
        if op == "leave":
            res = fmgr.LeaveFleet()
            return {"ok": True, "result": {"left": res is not None}}
        return {"ok": False, "error": "unknown fleet op %r" % (op,)}

    if method == "stress_mail_op":
        op = _safe_str(params.get("op", "send")).lower()
        mm = sm.RemoteSvc("mailMgr")
        if op == "send":
            recipients = [int(x) for x in (params.get("recipients") or [])]
            subj = _safe_str(params.get("subject", "Stress Mail"))
            body = _safe_str(params.get("body", "Multi-client concurrent mail"))
            mail_id = _extract_id(mm.SendMail(recipients, None, None, subj, body, False, False), ("mailID", "id"))
            return {"ok": True, "result": {"mail_id": mail_id}}
        if op == "read":
            mid = int(params["mail_id"])
            body_res = mm.GetBody(mid, False)
            return {"ok": True, "result": {"mail_id": mid, "has_body": body_res is not None}}
        return {"ok": False, "error": "unknown mail op %r" % (op,)}

    return None


def install():
    try:
        import evomu_playtester_hook
    except Exception:
        return False
    cls = getattr(evomu_playtester_hook, "PlaytesterRpcServer", None)
    if cls is None:
        return False
    orig = getattr(cls, "_dispatch", None)
    if orig is None:
        return False
    if getattr(orig, "_evomu_stress_wrapped", False):
        return True

    def _wrapped_dispatch(self_srv, req):
        req_dict = req if isinstance(req, dict) else {}
        method = req_dict.get("method") or req_dict.get("cmd") or ""
        params = req_dict.get("params") or {}
        if not isinstance(params, dict):
            params = {}
        if method in ("_advance_clock", "advance_clock", "time_control", "timeControl"):
            return {"ok": False, "error": "time-warp method %r disabled in stress mode" % (method,)}
        if str(method).startswith("stress_"):
            try:
                handled = _handle_stress_cmd(self_srv, str(method), params)
                if handled is not None:
                    return handled
            except Exception as exc:
                return {"ok": False, "error": "%s: %s" % (method, exc)}
        return orig(self_srv, req)

    _wrapped_dispatch._evomu_stress_wrapped = True
    _wrapped_dispatch._evomu_stress_orig = orig
    cls._dispatch = _wrapped_dispatch
    return True
'''


def build_worker_launch_env_and_cmd(
    spec: WorkerSpec,
    *,
    ports: StressPortSet,
    sso_token: str,
    silent: bool = False,
    platform_name: Optional[str] = None,
    base_env: Optional[Dict[str, str]] = None,
) -> Tuple[Dict[str, str], List[str]]:
    """
    Build isolated env + command line for one real `EVE.app` stress client.

    Guarantees:
    - Unique `stage_dir`, `EVOMU_STAGE_CACHE_DIR`, `EVOMU_SETTINGS_PROFILE`, `/settingsprofile=`
    - Zero OS-global focus / input capture (`EVOMU_BACKGROUND_MODE=order_out`, `EVOMU_PARALLEL_WORKER=1`)
    - Server guards disabled (`EVOMU_DISABLE_SERVER_GUARDS=1`)
    - Zero host GM clock bridge (`EVOMU_HOST_GM_PORT` strictly unset)
    """
    plat = (platform_name or platform.system()).lower()
    env = dict(os.environ if base_env is None else base_env)
    # Never inherit global GM clock port or foreground override.
    for forbidden_env in (
        "EVOMU_HOST_GM_PORT",
        "EVOMU_TEST_PLAYTESTER_FOREGROUND",
        "EVOMU_FORCE_FOREGROUND",
    ):
        env.pop(forbidden_env, None)

    py_site = spec.stage_dir / "evomu_py_site"
    existing_pp = env.get("PYTHONPATH", "")
    pp_parts = [str(py_site)]
    if existing_pp:
        pp_parts.append(existing_pp)

    env["PYTHONPATH"] = os.pathsep.join(pp_parts)
    env["EVE_PUBLIC_GATEWAY_ADDRESS"] = f"127.0.0.1:{ports.esi_port}"
    env["EVOMU_HARNESS_DIR"] = str(HARNESS_DIR)
    env["EVOMU_INCLIENT_CFG"] = str(spec.inclient_cfg_path)
    env["EVOMU_PLAYTESTER_CFG"] = str(spec.inclient_cfg_path)
    env["EVOMU_PLAYTESTER_PORT"] = str(spec.rpc_port)
    env["EVOMU_DISABLE_SERVER_GUARDS"] = "1"
    env["EVOMU_PARALLEL_WORKER"] = "1"
    env["EVOMU_STAGE_CACHE_DIR"] = str(spec.stage_cache_dir)
    env["EVOMU_SETTINGS_PROFILE"] = spec.settings_profile
    if plat == "darwin":
        env["EVOMU_BACKGROUND_MODE"] = "order_out"
    else:
        env.pop("EVOMU_BACKGROUND_MODE", None)

    exefile = spec.stage_dir / "bin64" / "exefile"
    cmd = [
        str(exefile),
        "/server:127.0.0.1",
        f"/port:{ports.macho_port}",
        f"/fileLogDirectory:{spec.logs_dir}",
        "/localdevtools",
        "/tools=evomu_playtester",
        f"/settingsprofile={spec.settings_profile}",
        f"/ssoToken={sso_token}",
    ]
    if silent:
        cmd.append("/silent")
    return env, cmd


def _copy_harness_support_files(dest_py_site: Path) -> None:
    dest_py_site.mkdir(parents=True, exist_ok=True)
    for fname in (
        "evomu_site.py",
        "evomu_playtester_hook.py",
        "evomu_inclient_helpers.py",
        "guard_registry.py",
    ):
        src = HARNESS_DIR / fname
        if src.exists():
            shutil.copy2(src, dest_py_site / fname)


def _normalize_client_build_dir(client_app: Optional[Path]) -> Optional[Path]:
    if client_app is None:
        if playtester is not None and hasattr(playtester, "SYSTEM_EVE_BUILD_DIR"):
            cand = Path(playtester.SYSTEM_EVE_BUILD_DIR)
            if (cand / "bin64" / "exefile").exists():
                return cand
        return None
    p = Path(client_app)
    if p.name == "EVE.app" and (p / "Contents" / "Resources" / "build").exists():
        return p / "Contents" / "Resources" / "build"
    return p


def stage_stress_worker_client(
    spec: WorkerSpec,
    *,
    source_client_dir: Optional[Path] = None,
    copy_client_tree: bool = True,
) -> Path:
    """
    Create an isolated client staging tree strictly under `spec.stage_dir` + `spec.stage_cache_dir`.

    Never writes into `~/.cache/evomu/tools/startup` or sibling workers' directories.
    """
    spec.stage_root.mkdir(parents=True, exist_ok=True)
    spec.stage_dir.mkdir(parents=True, exist_ok=True)
    spec.stage_cache_dir.mkdir(parents=True, exist_ok=True)
    spec.logs_dir.mkdir(parents=True, exist_ok=True)

    exefile = spec.stage_dir / "bin64" / "exefile"
    if copy_client_tree and not exefile.exists():
        src_dir = _normalize_client_build_dir(source_client_dir)
        if src_dir is None or not (src_dir / "bin64" / "exefile").exists():
            raise RuntimeError(
                f"Real EVE client build directory not found (searched {src_dir}); pass --client-app"
            )
        if platform.system().lower() == "darwin":
            clone_proc = subprocess.run(
                ["cp", "-c", "-R", f"{src_dir}/.", str(spec.stage_dir)],
                capture_output=True,
                text=True,
            )
            if clone_proc.returncode != 0:
                subprocess.run(["rsync", "-a", f"{src_dir}/", f"{spec.stage_dir}/"], check=True)
        else:
            subprocess.run(["rsync", "-a", f"{src_dir}/", f"{spec.stage_dir}/"], check=True)

    # Write per-worker in-client JSON configuration with allow_time_control=False & host_gm_port=0.
    inclient_cfg = {
        "user": spec.username,
        "password": spec.password_token,
        "char_id": int(spec.character_id or 0),
        "defer_char_select": True,
        "scenario_mode": True,
        "allow_time_control": False,
        "host_gm_port": 0,
        "playtester_port": int(spec.rpc_port),
        "client_logs_dir": str(spec.logs_dir),
        "window_width": int(spec.window_width),
        "window_height": int(spec.window_height),
        "window_left": int(spec.window_left),
        "window_top": int(spec.window_top),
        "window_ui_scale": 1.0,
    }
    spec.inclient_cfg_path.write_text(json.dumps(inclient_cfg, indent=2), encoding="utf-8")

    # Stage harness helpers + stress extension purely inside spec.stage_dir.
    py_site = spec.stage_dir / "evomu_py_site"
    _copy_harness_support_files(py_site)
    (py_site / "evomu_stress_hook.py").write_text(
        render_evomu_stress_hook_source(),
        encoding="utf-8",
    )

    site_customize_code = "\n".join(
        [
            "# Auto-generated by EvoMu multi_client_stress.py",
            "import os",
            "import sys",
            "",
            "sys.dont_write_bytecode = True",
            f"HARNESS_DIR = os.environ.get('EVOMU_HARNESS_DIR', '') or {repr(str(HARNESS_DIR))}",
            "if HARNESS_DIR and HARNESS_DIR not in sys.path:",
            "    sys.path.insert(0, HARNESS_DIR)",
            f"PY_SITE = {repr(str(py_site))}",
            "if PY_SITE not in sys.path:",
            "    sys.path.insert(0, PY_SITE)",
            "",
            f"os.environ.setdefault('EVOMU_INCLIENT_CFG', {repr(str(spec.inclient_cfg_path))})",
            f"os.environ.setdefault('EVOMU_PLAYTESTER_CFG', {repr(str(spec.inclient_cfg_path))})",
            f"os.environ.setdefault('EVOMU_PLAYTESTER_PORT', {repr(str(spec.rpc_port))})",
            "",
            "try:",
            "    import evomu_site",
            "    evomu_site.install()",
            "except Exception:",
            "    pass",
            "",
            "try:",
            "    import evomu_stress_hook",
            "    evomu_stress_hook.install()",
            "except Exception:",
            "    pass",
            "",
        ]
    )

    startup_code = "\n".join(
        [
            "# Auto-generated by EvoMu multi_client_stress.py (/tools=evomu_playtester)",
            "import os",
            "import sys",
            "",
            "sys.dont_write_bytecode = True",
            f"HARNESS_DIR = os.environ.get('EVOMU_HARNESS_DIR', '') or {repr(str(HARNESS_DIR))}",
            "if HARNESS_DIR and HARNESS_DIR not in sys.path:",
            "    sys.path.insert(0, HARNESS_DIR)",
            f"PY_SITE = {repr(str(py_site))}",
            "if PY_SITE not in sys.path:",
            "    sys.path.insert(0, PY_SITE)",
            "",
            "try:",
            "    import evomu_site",
            "    evomu_site.install()",
            "    evomu_site._install_logmodule_hook()",
            "except Exception:",
            "    pass",
            "",
            "try:",
            "    import evomu_stress_hook",
            "    evomu_stress_hook.install()",
            "except Exception:",
            "    pass",
            "",
            "try:",
            "    import evomu_playtester_hook",
            "    evomu_playtester_hook.schedule_startup()",
            "except Exception:",
            "    pass",
            "",
        ]
    )

    (spec.stage_dir / "common.ini").write_text("[main]\ncryptoPack = Placebo\n", encoding="utf-8")

    for dest_dir in (
        py_site,
        spec.stage_dir / "bin64",
        spec.stage_dir / "bin64" / "packages",
        spec.stage_dir,
    ):
        dest_dir.mkdir(parents=True, exist_ok=True)
        (dest_dir / "sitecustomize.py").write_text(site_customize_code, encoding="utf-8")
        (dest_dir / "usercustomize.py").write_text(site_customize_code, encoding="utf-8")

    startup_file = spec.stage_dir / "tools" / "startup" / "evomu_playtester.py"
    startup_file.parent.mkdir(parents=True, exist_ok=True)
    for init_file in (
        startup_file.parent.parent / "__init__.py",
        startup_file.parent / "__init__.py",
    ):
        if not init_file.exists():
            init_file.write_text("", encoding="utf-8")
    startup_file.write_text(startup_code, encoding="utf-8")

    return spec.stage_dir


# ---------------------------------------------------------------------------
# Latency Percentiles, Ops Telemetry & Resource/Leak Evaluation
# ---------------------------------------------------------------------------


def compute_percentile(sorted_values: Sequence[float], pct: float) -> float:
    """Compute linear-interpolated percentile (0 <= pct <= 100) on pre-sorted values."""
    n = len(sorted_values)
    if n == 0:
        return 0.0
    if n == 1:
        return float(sorted_values[0])
    pct_clamped = max(0.0, min(100.0, float(pct)))
    rank = (pct_clamped / 100.0) * (n - 1)
    lo = int(math.floor(rank))
    hi = int(math.ceil(rank))
    if lo == hi:
        return float(sorted_values[lo])
    frac = rank - lo
    return float(sorted_values[lo]) + frac * (float(sorted_values[hi]) - float(sorted_values[lo]))


def summarize_latencies_ms(samples_ms: Sequence[float]) -> Dict[str, Any]:
    cleaned = sorted(float(v) for v in samples_ms if isinstance(v, (int, float)) and math.isfinite(float(v)) and v >= 0.0)
    if not cleaned:
        return {
            "count": 0,
            "min_ms": 0.0,
            "p50_ms": 0.0,
            "p95_ms": 0.0,
            "p99_ms": 0.0,
            "max_ms": 0.0,
            "avg_ms": 0.0,
        }
    return {
        "count": len(cleaned),
        "min_ms": round(cleaned[0], 3),
        "p50_ms": round(compute_percentile(cleaned, 50.0), 3),
        "p95_ms": round(compute_percentile(cleaned, 95.0), 3),
        "p99_ms": round(compute_percentile(cleaned, 99.0), 3),
        "max_ms": round(cleaned[-1], 3),
        "avg_ms": round(sum(cleaned) / len(cleaned), 3),
    }


def summarize_ops_snapshot(ops_json: Dict[str, Any]) -> Dict[str, Any]:
    """Extract session, tick duration, RPC latency histogram, and bound-object gauges from `/ops`."""
    ticks = ops_json.get("last_ticks") or []
    tick_durations = [float(t.get("duration_ms", 0.0)) for t in ticks if isinstance(t, dict)]
    per_sys = ops_json.get("per_system_sessions") or []
    total_sessions = sum(int(entry.get("session_count", 0)) for entry in per_sys if isinstance(entry, dict))

    hist = ops_json.get("latency_histograms") or {}
    methods_raw = hist.get("methods") or []
    method_summaries = []
    for m in methods_raw:
        if not isinstance(m, dict):
            continue
        method_summaries.append(
            {
                "service": m.get("service", ""),
                "method": m.get("method", ""),
                "count": int(m.get("count", 0)),
                "p50_ms": round(float(m.get("p50_micros", 0)) / 1000.0, 3),
                "p95_ms": round(float(m.get("p95_micros", 0)) / 1000.0, 3),
                "p99_ms": round(float(m.get("p99_micros", 0)) / 1000.0, 3),
                "max_ms": round(float(m.get("max_micros", 0)) / 1000.0, 3),
            }
        )

    seq = ops_json.get("sequencer") or {}
    # Forward-compatible server-side bound-object metric lookup if present in /ops.
    server_bound_total = ops_json.get("bound_objects_count")
    if server_bound_total is None and isinstance(ops_json.get("bound_objects"), dict):
        server_bound_total = ops_json["bound_objects"].get("total")

    return {
        "tick_durations_ms": tick_durations,
        "tick_summary": summarize_latencies_ms(tick_durations),
        "active_sessions_per_system": per_sys,
        "active_sessions_total": int(total_sessions),
        "rpc_total_calls": int(hist.get("total_calls", 0)),
        "rpc_overall_p99_ms": round(float(hist.get("overall_p99_ms", 0.0)), 3),
        "rpc_top_methods": method_summaries[:20],
        "sequencer_dropped": int(seq.get("dropped_dependent_notifications_total", 0)),
        "sequencer_invariant_violations": int(seq.get("invariant_violations_total", 0)),
        "server_bound_objects_total": int(server_bound_total) if server_bound_total is not None else None,
    }


def read_process_rss_bytes(pid: int) -> Optional[int]:
    """Read resident set size (bytes) for PID across Linux (`/proc`) and macOS (`ps`)."""
    if pid <= 0:
        return None
    status_path = Path(f"/proc/{pid}/status")
    if status_path.exists():
        try:
            for line in status_path.read_text(encoding="utf-8", errors="replace").splitlines():
                if line.startswith("VmRSS:"):
                    parts = line.split()
                    if len(parts) >= 2:
                        return int(parts[1]) * 1024
        except OSError:
            return None
    try:
        proc = subprocess.run(
            ["ps", "-o", "rss=", "-p", str(pid)],
            capture_output=True,
            text=True,
            timeout=2.0,
        )
        if proc.returncode == 0 and proc.stdout.strip():
            kb = int(proc.stdout.strip().splitlines()[0].strip())
            return kb * 1024
    except Exception:
        return None
    return None


def read_lifecycle_samples(lifecycle_dir: Path) -> List[Dict[str, Any]]:
    """Parse server `lifecycle.jsonl` telemetry rows when available."""
    out: List[Dict[str, Any]] = []
    if not lifecycle_dir.exists():
        return out
    candidates = [lifecycle_dir / "lifecycle.jsonl"]
    candidates.extend(sorted(lifecycle_dir.glob("*.jsonl")))
    seen: Set[Path] = set()
    for path in candidates:
        if path in seen or not path.exists() or not path.is_file():
            continue
        seen.add(path)
        try:
            for line in path.read_text(encoding="utf-8", errors="replace").splitlines():
                s = line.strip()
                if not s:
                    continue
                try:
                    obj = json.loads(s)
                    if isinstance(obj, dict):
                        out.append(obj)
                except ValueError:
                    continue
        except OSError:
            continue
    return out


def evaluate_resource_stability(
    samples: Sequence[Dict[str, Any]],
    *,
    post_disconnect_sample: Optional[Dict[str, Any]] = None,
    max_rss_mb: float = DEFAULT_MAX_RSS_MB,
    max_rss_growth_mb: float = DEFAULT_MAX_RSS_GROWTH_MB,
    max_bound_objects_per_session: int = DEFAULT_MAX_BOUND_OBJECTS_PER_SESSION,
) -> Dict[str, Any]:
    """
    Verify bounded RSS, bounded per-session bound-object count across soak, and clean
    session/bound-object reclamation after clients disconnect (#1707 / #1708 guard).
    """
    issues: List[str] = []
    rss_mb_values = [
        float(s["rss_bytes"]) / (1024.0 * 1024.0)
        for s in samples
        if s.get("rss_bytes") is not None and float(s["rss_bytes"]) > 0
    ]
    baseline_rss_mb = rss_mb_values[0] if rss_mb_values else 0.0
    peak_rss_mb = max(rss_mb_values) if rss_mb_values else 0.0
    end_rss_mb = rss_mb_values[-1] if rss_mb_values else 0.0
    rss_growth_mb = max(0.0, peak_rss_mb - baseline_rss_mb)

    if peak_rss_mb > max_rss_mb:
        issues.append(f"Peak server RSS {peak_rss_mb:.1f} MiB exceeded max_rss_mb {max_rss_mb:.1f} MiB")
    if len(rss_mb_values) >= 2 and rss_growth_mb > max_rss_growth_mb:
        issues.append(
            f"Server RSS grew by {rss_growth_mb:.1f} MiB during soak (limit {max_rss_growth_mb:.1f} MiB)"
        )

    peak_per_session_bound = 0.0
    peak_active_sessions = 0
    for s in samples:
        sess_cnt = int(s.get("active_sessions", 0) or 0)
        if sess_cnt > peak_active_sessions:
            peak_active_sessions = sess_cnt
        per_worker_bounds = s.get("worker_bound_objects") or {}
        if isinstance(per_worker_bounds, dict) and per_worker_bounds:
            for wid, bcnt in per_worker_bounds.items():
                val = int(bcnt or 0)
                if val > peak_per_session_bound:
                    peak_per_session_bound = float(val)
                if val > max_bound_objects_per_session:
                    issues.append(
                        f"Worker {wid} bound_objects={val} exceeded limit {max_bound_objects_per_session}"
                    )
        elif s.get("server_bound_objects_total") is not None and sess_cnt > 0:
            avg_b = float(s["server_bound_objects_total"]) / float(sess_cnt)
            if avg_b > peak_per_session_bound:
                peak_per_session_bound = avg_b
            if avg_b > float(max_bound_objects_per_session):
                issues.append(
                    f"Average bound_objects per session {avg_b:.1f} exceeded limit {max_bound_objects_per_session}"
                )

    post_disconnect_sessions = None
    post_disconnect_bound = None
    if post_disconnect_sample is not None:
        post_disconnect_sessions = int(post_disconnect_sample.get("active_sessions", 0) or 0)
        if post_disconnect_sessions != 0:
            issues.append(
                f"Post-disconnect active sessions remained {post_disconnect_sessions} (expected 0)"
            )
        if post_disconnect_sample.get("server_bound_objects_total") is not None:
            post_disconnect_bound = int(post_disconnect_sample["server_bound_objects_total"])
            if post_disconnect_bound > 0:
                issues.append(
                    f"Post-disconnect server bound objects leaked: {post_disconnect_bound} remaining"
                )
        if post_disconnect_sample.get("rss_bytes") is not None:
            post_rss_mb = float(post_disconnect_sample["rss_bytes"]) / (1024.0 * 1024.0)
            if post_rss_mb > max_rss_mb:
                issues.append(f"Post-disconnect server RSS {post_rss_mb:.1f} MiB exceeded limit {max_rss_mb:.1f} MiB")

    return {
        "ok": len(issues) == 0,
        "issues": issues,
        "sample_count": len(samples),
        "baseline_rss_mb": round(baseline_rss_mb, 2),
        "peak_rss_mb": round(peak_rss_mb, 2),
        "end_rss_mb": round(end_rss_mb, 2),
        "rss_growth_mb": round(rss_growth_mb, 2),
        "peak_active_sessions": peak_active_sessions,
        "peak_bound_objects_per_session": round(peak_per_session_bound, 2),
        "post_disconnect_active_sessions": post_disconnect_sessions,
        "post_disconnect_bound_objects": post_disconnect_bound,
    }


# ---------------------------------------------------------------------------
# ISK & Item Conservation Accounting (Exact Integer Cents)
# ---------------------------------------------------------------------------


def read_sqlite_conservation_snapshot(
    world_db_path: Path,
    character_ids: Sequence[int],
    tracked_type_ids: Sequence[int],
    *,
    since_seq_idx: int = 0,
) -> Dict[str, Any]:
    """
    Read exact character balances, open buy order escrow, inventory + sell-order item counts,
    and wallet journal fee/tax deltas directly from flushed world SQLite database.
    """
    char_list = sorted({int(c) for c in character_ids if int(c) > 0})
    type_list = sorted({int(t) for t in tracked_type_ids if int(t) > 0})
    if not char_list:
        raise ValueError("character_ids must be non-empty for SQLite conservation snapshot")

    uri = f"file:{Path(world_db_path).resolve()}?mode=ro"
    conn = sqlite3.connect(uri, uri=True, timeout=10.0)
    try:
        conn.row_factory = sqlite3.Row
        cur = conn.cursor()
        placeholders = ",".join("?" for _ in char_list)

        cur.execute(
            f"SELECT character_id, name, balance_cents FROM characters WHERE character_id IN ({placeholders})",
            char_list,
        )
        per_char_balance: Dict[int, int] = {int(cid): 0 for cid in char_list}
        for row in cur.fetchall():
            per_char_balance[int(row["character_id"])] = int(row["balance_cents"])

        cur.execute(
            f"""
            SELECT order_id, owner_id, type_id, is_bid, vol_remaining, escrow_cents
            FROM market_orders
            WHERE owner_id IN ({placeholders}) AND is_npc = 0
            """,
            char_list,
        )
        per_char_escrow: Dict[int, int] = {int(cid): 0 for cid in char_list}
        sell_order_qty_by_type: Dict[int, int] = {int(tid): 0 for tid in type_list}
        for row in cur.fetchall():
            oid = int(row["owner_id"])
            tid = int(row["type_id"])
            if int(row["is_bid"]) != 0:
                per_char_escrow[oid] = per_char_escrow.get(oid, 0) + int(row["escrow_cents"])
            elif tid in sell_order_qty_by_type:
                sell_order_qty_by_type[tid] += max(0, int(row["vol_remaining"]))

        inv_qty_by_type: Dict[int, int] = {int(tid): 0 for tid in type_list}
        if type_list:
            t_placeholders = ",".join("?" for _ in type_list)
            cur.execute(
                f"""
                SELECT owner_id, type_id, quantity
                FROM items
                WHERE owner_id IN ({placeholders}) AND type_id IN ({t_placeholders})
                """,
                [*char_list, *type_list],
            )
            for row in cur.fetchall():
                tid = int(row["type_id"])
                inv_qty_by_type[tid] = inv_qty_by_type.get(tid, 0) + max(0, int(row["quantity"]))

        cur.execute("SELECT COALESCE(MAX(seq_idx), 0) AS max_seq FROM wallet_journal")
        max_seq_row = cur.fetchone()
        max_seq_idx = int(max_seq_row["max_seq"]) if max_seq_row is not None else 0

        cur.execute(
            f"""
            SELECT entry_type, amount_cents
            FROM wallet_journal
            WHERE character_id IN ({placeholders}) AND seq_idx > ?
            """,
            [*char_list, int(since_seq_idx)],
        )
        broker_fees_paid_cents = 0
        sales_taxes_paid_cents = 0
        external_grants_cents = 0
        journal_entries_seen = 0
        for row in cur.fetchall():
            journal_entries_seen += 1
            etype = str(row["entry_type"])
            amt = int(row["amount_cents"])
            if etype == "MarketBrokerFee":
                broker_fees_paid_cents += -amt if amt < 0 else amt
            elif etype == "TransactionTax":
                sales_taxes_paid_cents += -amt if amt < 0 else amt
            elif etype in ("GmGrant", "SlashGiveIsk"):
                external_grants_cents += amt

        items_total_by_type = {
            str(tid): inv_qty_by_type.get(tid, 0) + sell_order_qty_by_type.get(tid, 0)
            for tid in type_list
        }
        return {
            "source": "sqlite",
            "per_char_balance_cents": {str(k): v for k, v in per_char_balance.items()},
            "per_char_buy_escrow_cents": {str(k): v for k, v in per_char_escrow.items()},
            "total_wallet_cents": sum(per_char_balance.values()),
            "total_buy_escrow_cents": sum(per_char_escrow.values()),
            "total_isk_cents": sum(per_char_balance.values()) + sum(per_char_escrow.values()),
            "inv_qty_by_type": {str(k): v for k, v in inv_qty_by_type.items()},
            "sell_order_qty_by_type": {str(k): v for k, v in sell_order_qty_by_type.items()},
            "items_total_by_type": items_total_by_type,
            "max_journal_seq_idx": max_seq_idx,
            "fees_since_baseline": {
                "broker_fees_paid_cents": broker_fees_paid_cents,
                "sales_taxes_paid_cents": sales_taxes_paid_cents,
                "external_grants_cents": external_grants_cents,
                "journal_entries_seen": journal_entries_seen,
            },
        }
    finally:
        conn.close()


def build_rpc_conservation_snapshot(
    worker_snapshots: Dict[str, Dict[str, Any]],
    tracked_type_ids: Sequence[int],
) -> Dict[str, Any]:
    """Aggregate live in-client RPC snapshots into the same conservation schema as SQLite."""
    type_list = sorted({int(t) for t in tracked_type_ids if int(t) > 0})
    per_char_balance: Dict[str, int] = {}
    per_char_escrow: Dict[str, int] = {}
    inv_qty_by_type: Dict[int, int] = {int(t): 0 for t in type_list}
    sell_qty_by_type: Dict[int, int] = {int(t): 0 for t in type_list}

    for wid, snap in sorted(worker_snapshots.items()):
        cid_key = str(snap.get("char_id") or wid)
        bal_cents = snap.get("balance_cents")
        if bal_cents is None:
            bal_cents = isk_to_cents(float(snap.get("balance_isk", 0.0)))
        per_char_balance[cid_key] = int(bal_cents)

        escrow_sum = 0
        for order in snap.get("orders") or []:
            if not isinstance(order, dict):
                continue
            tid = int(order.get("type_id", 0) or 0)
            if bool(order.get("bid", False)):
                e_cents = order.get("escrow_cents")
                if e_cents is None:
                    e_cents = isk_to_cents(float(order.get("escrow_isk", 0.0)))
                escrow_sum += int(e_cents)
            elif tid in sell_qty_by_type:
                sell_qty_by_type[tid] += max(0, int(order.get("vol_remaining", 0) or 0))
        per_char_escrow[cid_key] = escrow_sum

        by_type = snap.get("items_by_type") or {}
        for tid in type_list:
            inv_qty_by_type[tid] += max(0, int(by_type.get(str(tid), by_type.get(tid, 0)) or 0))

    items_total_by_type = {
        str(tid): inv_qty_by_type.get(tid, 0) + sell_qty_by_type.get(tid, 0)
        for tid in type_list
    }
    return {
        "source": "rpc",
        "per_char_balance_cents": per_char_balance,
        "per_char_buy_escrow_cents": per_char_escrow,
        "total_wallet_cents": sum(per_char_balance.values()),
        "total_buy_escrow_cents": sum(per_char_escrow.values()),
        "total_isk_cents": sum(per_char_balance.values()) + sum(per_char_escrow.values()),
        "inv_qty_by_type": {str(k): v for k, v in inv_qty_by_type.items()},
        "sell_order_qty_by_type": {str(k): v for k, v in sell_qty_by_type.items()},
        "items_total_by_type": items_total_by_type,
    }


def verify_conservation(
    pre_snapshot: Dict[str, Any],
    post_snapshot: Dict[str, Any],
    tracked_type_ids: Sequence[int],
    *,
    broker_fees_paid_cents: Optional[int] = None,
    sales_taxes_paid_cents: Optional[int] = None,
    external_net_isk_cents: int = 0,
    external_item_deltas: Optional[Dict[int, int]] = None,
    isk_tolerance_cents: int = 0,
) -> Dict[str, Any]:
    """
    Assert exact ISK & item conservation across all participating workers:
      post_total_isk_cents == pre_total_isk_cents - broker_fees - sales_taxes + external_net_isk
      post_item_qty[type] == pre_item_qty[type] + external_item_delta[type]
    """
    if isk_tolerance_cents < 0:
        raise ValueError("isk_tolerance_cents must be non-negative")

    post_fees = post_snapshot.get("fees_since_baseline") or {}
    if broker_fees_paid_cents is None:
        broker_fees_paid_cents = int(post_fees.get("broker_fees_paid_cents", 0))
    if sales_taxes_paid_cents is None:
        sales_taxes_paid_cents = int(post_fees.get("sales_taxes_paid_cents", 0))
    ext_isk = int(external_net_isk_cents) + int(post_fees.get("external_grants_cents", 0))

    pre_total_isk = int(pre_snapshot["total_isk_cents"])
    post_total_isk = int(post_snapshot["total_isk_cents"])
    expected_post_isk = pre_total_isk - int(broker_fees_paid_cents) - int(sales_taxes_paid_cents) + ext_isk
    isk_discrepancy_cents = post_total_isk - expected_post_isk
    isk_ok = abs(isk_discrepancy_cents) <= int(isk_tolerance_cents)

    issues: List[str] = []
    if not isk_ok:
        issues.append(
            "ISK conservation mismatch: pre=%dc fees=%dc taxes=%dc ext=%dc expected=%dc post=%dc diff=%dc"
            % (
                pre_total_isk,
                broker_fees_paid_cents,
                sales_taxes_paid_cents,
                ext_isk,
                expected_post_isk,
                post_total_isk,
                isk_discrepancy_cents,
            )
        )

    ext_items = external_item_deltas or {}
    item_results: Dict[str, Dict[str, Any]] = {}
    items_ok = True
    pre_items = pre_snapshot.get("items_total_by_type") or {}
    post_items = post_snapshot.get("items_total_by_type") or {}
    for tid in sorted({int(t) for t in tracked_type_ids if int(t) > 0}):
        tid_s = str(tid)
        pre_q = int(pre_items.get(tid_s, pre_items.get(tid, 0)) or 0)
        post_q = int(post_items.get(tid_s, post_items.get(tid, 0)) or 0)
        exp_q = pre_q + int(ext_items.get(tid, ext_items.get(tid_s, 0)) or 0)
        diff_q = post_q - exp_q
        matched = diff_q == 0
        if not matched:
            items_ok = False
            issues.append(
                f"Item conservation mismatch for typeID {tid}: pre={pre_q} expected={exp_q} post={post_q} diff={diff_q}"
            )
        item_results[tid_s] = {
            "pre_qty": pre_q,
            "expected_post_qty": exp_q,
            "post_qty": post_q,
            "discrepancy_qty": diff_q,
            "ok": matched,
        }

    return {
        "ok": isk_ok and items_ok,
        "isk_ok": isk_ok,
        "items_ok": items_ok,
        "pre_total_isk_cents": pre_total_isk,
        "post_total_isk_cents": post_total_isk,
        "expected_post_isk_cents": expected_post_isk,
        "isk_discrepancy_cents": isk_discrepancy_cents,
        "broker_fees_paid_cents": int(broker_fees_paid_cents),
        "sales_taxes_paid_cents": int(sales_taxes_paid_cents),
        "external_net_isk_cents": ext_isk,
        "items": item_results,
        "issues": issues,
    }


# ---------------------------------------------------------------------------
# Log Scanning & Guard-Hit Verification
# ---------------------------------------------------------------------------


def scan_stress_logs(
    server_log: Optional[Path],
    worker_log_dirs: Dict[str, Path],
    *,
    lifecycle_dir: Optional[Path] = None,
    churned_workers: Optional[Iterable[str]] = None,
    max_excerpts_per_kind: int = 20,
) -> Dict[str, Any]:
    """
    Scan eve-server logs, lifecycle.jsonl, and every worker's client logs/tracebacks
    for panics, deadlocks, lock-rank violations, UnimplementedRPC, tracebacks, and
    unexpected session drops among non-killed clients.
    """
    churn_set = set(churned_workers or ())
    findings: Dict[str, List[str]] = {
        "server_panics": [],
        "deadlocks": [],
        "lock_rank_violations": [],
        "unimplemented_rpcs": [],
        "wal_errors": [],
        "client_tracebacks": [],
        "client_exceptions": [],
        "unexpected_drops": [],
    }

    def _push(kind: str, entry: str) -> None:
        if len(findings[kind]) < max_excerpts_per_kind:
            findings[kind].append(entry)

    if server_log is not None and Path(server_log).exists():
        for idx, line in enumerate(
            Path(server_log).read_text(encoding="utf-8", errors="replace").splitlines(),
            start=1,
        ):
            if SERVER_PANIC_RE.search(line):
                _push("server_panics", f"{Path(server_log).name}:{idx}: {line[:240]}")
            if SERVER_DEADLOCK_RE.search(line):
                _push("deadlocks", f"{Path(server_log).name}:{idx}: {line[:240]}")
            if SERVER_LOCK_RANK_RE.search(line):
                _push("lock_rank_violations", f"{Path(server_log).name}:{idx}: {line[:240]}")
            if SERVER_UNIMPLEMENTED_RPC_RE.search(line):
                _push("unimplemented_rpcs", f"{Path(server_log).name}:{idx}: {line[:240]}")
            if SERVER_WAL_ERROR_RE.search(line):
                _push("wal_errors", f"{Path(server_log).name}:{idx}: {line[:240]}")

    if lifecycle_dir is not None and Path(lifecycle_dir).exists():
        for row in read_lifecycle_samples(Path(lifecycle_dir)):
            reason = str(row.get("reason") or "")
            raw = json.dumps(row)
            if SERVER_PANIC_RE.search(raw) or "panic" in reason.lower():
                _push("server_panics", f"lifecycle.jsonl: {raw[:240]}")
            if SERVER_LOCK_RANK_RE.search(raw):
                _push("lock_rank_violations", f"lifecycle.jsonl: {raw[:240]}")
            if SERVER_DEADLOCK_RE.search(raw):
                _push("deadlocks", f"lifecycle.jsonl: {raw[:240]}")

    for wid, wdir in sorted(worker_log_dirs.items()):
        wpath = Path(wdir)
        log_files: List[Path] = []
        if wpath.is_file():
            log_files = [wpath]
        elif wpath.is_dir():
            log_files = sorted(
                p for p in wpath.rglob("*") if p.is_file() and p.suffix.lower() in (".log", ".txt")
            )
        for lfile in log_files:
            try:
                lines = lfile.read_text(encoding="utf-8", errors="replace").splitlines()
            except OSError:
                continue
            for idx, line in enumerate(lines, start=1):
                if CLIENT_TRACEBACK_RE.search(line):
                    _push("client_tracebacks", f"{wid}/{lfile.name}:{idx}: {line[:240]}")
                if CLIENT_EXCEPTION_RE.search(line):
                    _push("client_exceptions", f"{wid}/{lfile.name}:{idx}: {line[:240]}")
                if wid not in churn_set and CLIENT_UNEXPECTED_DROP_RE.search(line):
                    _push("unexpected_drops", f"{wid}/{lfile.name}:{idx}: {line[:240]}")

    total_errors = sum(len(v) for v in findings.values())
    return {
        "ok": total_errors == 0,
        "total_error_count": total_errors,
        "counts": {k: len(v) for k, v in findings.items()},
        "findings": findings,
    }


def verify_worker_guard_hits(worker_guard_payloads: Dict[str, Dict[str, Any]]) -> Dict[str, Any]:
    """
    Validate guard telemetry for every worker using `guard_registry.summarize_guard_hits`.
    Requires `client_guards_off is True`, `guard_hits_count == 0`, and `server_caused_guard_hits == 0`.
    """
    issues: List[str] = []
    per_worker: Dict[str, Dict[str, Any]] = {}
    total_hits = 0
    total_server_hits = 0
    all_client_guards_off = True

    for wid, payload in sorted(worker_guard_payloads.items()):
        nested_summary = payload.get("cumulative_summary") or payload.get("guard_summary") or {}
        if not isinstance(nested_summary, dict):
            nested_summary = {}
        raw_off = payload.get("client_guards_off")
        if raw_off is None:
            raw_off = nested_summary.get("client_guards_off", False)

        hits = payload.get("guard_hits")
        if isinstance(hits, list):
            summary = guard_registry.summarize_guard_hits(
                hits,
                client_guards_off=bool(raw_off),
            )
            # If summarize_guard_hits saw 0 hits while nested summary recorded cumulative counts, keep max.
            if int(summary.get("guard_hits_count", 0) or 0) == 0 and int(nested_summary.get("guard_hits_count", 0) or 0) > 0:
                summary["guard_hits_count"] = int(nested_summary.get("guard_hits_count", 0) or 0)
                summary["server_caused_guard_hits"] = int(nested_summary.get("server_caused_guard_hits", 0) or 0)
        else:
            count = int(payload.get("guard_hits_count", nested_summary.get("guard_hits_count", 0)) or 0)
            srv_count = int(payload.get("server_caused_guard_hits", nested_summary.get("server_caused_guard_hits", 0)) or 0)
            summary = {
                "guard_hits_count": count,
                "server_caused_guard_hits": srv_count,
                "harness_workaround_hits": int(
                    payload.get("harness_workaround_hits", nested_summary.get("harness_workaround_hits", 0)) or 0
                ),
                "client_guards_off": bool(raw_off),
            }

        c_off = bool(summary.get("client_guards_off", False))
        g_cnt = int(summary.get("guard_hits_count", 0) or 0)
        s_cnt = int(summary.get("server_caused_guard_hits", 0) or 0)
        if not c_off:
            all_client_guards_off = False
            issues.append(f"{wid}: client_guards_off is False (EVOMU_DISABLE_SERVER_GUARDS=1 required)")
        if g_cnt > 0:
            issues.append(f"{wid}: guard_hits_count={g_cnt} (expected 0)")
        if s_cnt > 0:
            issues.append(f"{wid}: server_caused_guard_hits={s_cnt} (expected 0)")
        total_hits += g_cnt
        total_server_hits += s_cnt
        per_worker[wid] = summary

    return {
        "ok": len(issues) == 0,
        "client_guards_off": all_client_guards_off,
        "guard_hits_count": total_hits,
        "server_caused_guard_hits": total_server_hits,
        "per_worker": per_worker,
        "issues": issues,
    }


# ---------------------------------------------------------------------------
# Live Server & Client Runtime Handles (Injectable for Unit Testing)
# ---------------------------------------------------------------------------


def _http_get_json(host: str, port: int, path: str, timeout: float = 3.0) -> Tuple[int, Optional[Dict[str, Any]]]:
    conn = http.client.HTTPConnection(host, int(port), timeout=timeout)
    try:
        conn.request("GET", path, headers={"Accept": "application/json"})
        resp = conn.getresponse()
        raw = resp.read().decode("utf-8", errors="replace")
        try:
            data = json.loads(raw)
        except ValueError:
            data = None
        return int(resp.status), data if isinstance(data, dict) else None
    finally:
        conn.close()


class _DefaultClientHandle:
    """Wraps a launched EVE.app subprocess + its per-worker InClientRpcBridge."""

    def __init__(
        self,
        spec: WorkerSpec,
        proc: subprocess.Popen,  # type: ignore[type-arg]
        bridge: Any,
        stdio_log: Path,
    ) -> None:
        self.spec = spec
        self.proc = proc
        self.bridge = bridge
        self.stdio_log = stdio_log
        self.killed_intentionally = False

    def is_alive(self) -> bool:
        return self.proc.poll() is None

    def returncode(self) -> Optional[int]:
        return self.proc.poll()

    def call(self, method: str, params: Optional[Dict[str, Any]] = None, timeout: float = 30.0) -> Dict[str, Any]:
        assert_no_time_warp_action(method, params)
        return self.bridge.call(method, params or {}, timeout=timeout)

    def kill_abrupt(self) -> None:
        self.killed_intentionally = True
        if self.proc.poll() is None:
            self.proc.kill()
            try:
                self.proc.wait(timeout=5.0)
            except subprocess.TimeoutExpired:
                pass

    def shutdown_graceful(self, timeout: float = 10.0) -> None:
        if self.proc.poll() is not None:
            return
        try:
            self.bridge.call("shutdown", {}, timeout=2.0)
        except Exception:
            pass
        try:
            self.proc.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=3.0)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                try:
                    self.proc.wait(timeout=3.0)
                except subprocess.TimeoutExpired:
                    pass


class _DefaultServerHandle:
    """Manages the single shared `eve-server` process for all N clients."""

    def __init__(
        self,
        proc: subprocess.Popen,  # type: ignore[type-arg]
        ports: StressPortSet,
        server_log: Path,
        lifecycle_dir: Path,
        world_db_path: Path,
    ) -> None:
        self.proc = proc
        self.ports = ports
        self.server_log = server_log
        self.lifecycle_dir = lifecycle_dir
        self.world_db_path = world_db_path

    def pid(self) -> int:
        return int(self.proc.pid)

    def is_alive(self) -> bool:
        return self.proc.poll() is None

    def fetch_ops(self, timeout: float = 2.5) -> Optional[Dict[str, Any]]:
        try:
            code, payload = _http_get_json("127.0.0.1", self.ports.esi_port, "/ops", timeout=timeout)
            if code == 200 and payload is not None:
                return payload
        except Exception:
            return None
        return None

    def fetch_status(self, timeout: float = 2.5) -> Optional[Dict[str, Any]]:
        try:
            code, payload = _http_get_json("127.0.0.1", self.ports.esi_port, "/latest/status", timeout=timeout)
            if code == 200 and payload is not None:
                return payload
        except Exception:
            return None
        return None

    def read_rss_bytes(self) -> Optional[int]:
        return read_process_rss_bytes(self.pid())

    def stop(self, timeout: float = 15.0) -> Optional[int]:
        if self.proc.poll() is not None:
            return self.proc.returncode
        self.proc.send_signal(signal.SIGTERM)
        try:
            return self.proc.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            self.proc.kill()
            return self.proc.wait(timeout=5.0)


def _resolve_server_binary(worktree: Path, explicit: Optional[Path]) -> Path:
    if explicit is not None:
        return Path(explicit)
    for rel in (
        Path("target/debug/eve-server"),
        Path("target/release/eve-server"),
    ):
        cand = worktree / rel
        if cand.exists():
            return cand
    return worktree / "target/debug/eve-server"


def _resolve_sde_and_descriptors(worktree: Path) -> Tuple[Path, Path]:
    sde_env = os.environ.get("EVOMU_SDE_PATH")
    sde_path = Path(sde_env) if sde_env else (worktree / "data" / "evomu_sde.sqlite")
    desc_env = os.environ.get("EVOMU_QUASAR_DESCRIPTORS_PATH")
    desc_path = Path(desc_env) if desc_env else (worktree / "data" / "quasar_descriptors.sqlite")
    return sde_path, desc_path


def _default_start_server(
    *,
    server_bin: Path,
    config_path: Path,
    ports: StressPortSet,
    sde_path: Path,
    descriptors_path: Path,
    world_db_path: Path,
    server_log: Path,
    lifecycle_dir: Path,
) -> _DefaultServerHandle:
    if not server_bin.exists():
        raise RuntimeError(f"eve-server binary not found at {server_bin}")
    lifecycle_dir.mkdir(parents=True, exist_ok=True)
    server_log.parent.mkdir(parents=True, exist_ok=True)
    env = dict(os.environ)
    env["EVOMU_CONFIG_PATH"] = str(config_path)
    env["EVOMU_SDE_PATH"] = str(sde_path)
    if descriptors_path.exists():
        env["EVOMU_QUASAR_DESCRIPTORS_PATH"] = str(descriptors_path)
    env["EVOMU_LIFECYCLE_LOG_DIR"] = str(lifecycle_dir)
    env.setdefault("RUST_LOG", "info")

    log_fp = open(server_log, "a", encoding="utf-8")
    try:
        proc = subprocess.Popen(
            [str(server_bin), "--gm"],
            env=env,
            stdout=log_fp,
            stderr=subprocess.STDOUT,
            start_new_session=True,
        )
    finally:
        log_fp.close()

    handle = _DefaultServerHandle(
        proc=proc,
        ports=ports,
        server_log=server_log,
        lifecycle_dir=lifecycle_dir,
        world_db_path=world_db_path,
    )
    deadline = time.monotonic() + 30.0
    while time.monotonic() < deadline:
        if proc.poll() is not None:
            raise RuntimeError(f"eve-server exited prematurely rc={proc.returncode} (see {server_log})")
        if handle.fetch_ops(timeout=1.0) is not None:
            return handle
        time.sleep(0.25)
    handle.stop()
    raise RuntimeError(f"Timed out waiting for eve-server /ops endpoint on port {ports.esi_port}")


def _default_mint_sso_token(esi_port: int, username: str, password_token: str) -> str:
    if playtester is not None and hasattr(playtester, "mint_sso_jwt_via_server"):
        return str(playtester.mint_sso_jwt_via_server(esi_port, username, password_token))
    raise RuntimeError("playtester.mint_sso_jwt_via_server unavailable")


def _default_start_client(
    spec: WorkerSpec,
    *,
    ports: StressPortSet,
    sso_token: str,
    silent: bool,
    client_wait_sec: float,
) -> _DefaultClientHandle:
    if playtester is None or not hasattr(playtester, "InClientRpcBridge"):
        raise RuntimeError("playtester.InClientRpcBridge unavailable")
    env, cmd = build_worker_launch_env_and_cmd(
        spec,
        ports=ports,
        sso_token=sso_token,
        silent=silent,
    )
    stdio_log = spec.logs_dir / "exefile_stdio.log"
    stdio_log.parent.mkdir(parents=True, exist_ok=True)
    fp = open(stdio_log, "a", encoding="utf-8")
    try:
        proc = subprocess.Popen(
            cmd,
            cwd=str(spec.stage_dir),
            env=env,
            stdout=fp,
            stderr=subprocess.STDOUT,
            start_new_session=True,
        )
    finally:
        fp.close()

    bridge = playtester.InClientRpcBridge(host="127.0.0.1", port=spec.rpc_port)
    deadline = time.monotonic() + client_wait_sec
    while time.monotonic() < deadline:
        if proc.poll() is not None:
            raise RuntimeError(
                f"{spec.worker_id} exefile exited rc={proc.returncode} before hook ready ({stdio_log})"
            )
        try:
            pong = bridge.call("ping", {}, timeout=2.0)
            if isinstance(pong, dict) and pong.get("ok"):
                return _DefaultClientHandle(spec=spec, proc=proc, bridge=bridge, stdio_log=stdio_log)
        except Exception:
            pass
        time.sleep(0.5)
    handle = _DefaultClientHandle(spec=spec, proc=proc, bridge=bridge, stdio_log=stdio_log)
    handle.shutdown_graceful()
    raise RuntimeError(f"{spec.worker_id} timed out waiting for in-client RPC hook on {spec.rpc_port}")


# ---------------------------------------------------------------------------
# Concurrent Workload Coordinator & Main Orchestrator
# ---------------------------------------------------------------------------


@dataclass
class StressRunConfig:
    clients: int = DEFAULT_STRESS_CLIENTS
    duration_sec: float = DEFAULT_DURATION_SEC
    out_dir: Path = field(default_factory=lambda: REPO_ROOT / "out" / "multi_client_stress")
    stage_root: Optional[Path] = None
    worktree: Path = REPO_ROOT
    server_bin: Optional[Path] = None
    client_app: Optional[Path] = None
    settings_profile_prefix: str = "evomu_stress"
    shared_type_id: int = DEFAULT_SHARED_TYPE_ID
    starter_isk: float = DEFAULT_STARTER_BALANCE_ISK
    starter_item_qty: int = DEFAULT_STARTER_ITEM_QTY
    churn_interval_sec: float = DEFAULT_CHURN_INTERVAL_SEC
    poll_interval_sec: float = DEFAULT_POLL_INTERVAL_SEC
    client_wait_sec: float = DEFAULT_CLIENT_WAIT_SEC
    max_rss_mb: float = DEFAULT_MAX_RSS_MB
    max_rss_growth_mb: float = DEFAULT_MAX_RSS_GROWTH_MB
    max_bound_objects_per_session: int = DEFAULT_MAX_BOUND_OBJECTS_PER_SESSION
    tick_latency_warn_ms: float = DEFAULT_TICK_LATENCY_WARN_MS
    silent: bool = False
    cleanup_stage: bool = True
    cleanup_profiles: bool = True
    dry_run: bool = False
    copy_client_tree: bool = True


class MultiClientStressRunner:
    """
    Coordinates 1 shared `eve-server` + 4..8 isolated real `EVE.app` clients through
    concurrent space, market, economy, chat/fleet/mail, gate-jump, and churn phases.
    """

    def __init__(
        self,
        cfg: StressRunConfig,
        *,
        port_allocator: Callable[[int], StressPortSet] = allocate_stress_ports,
        server_starter: Callable[..., Any] = _default_start_server,
        client_starter: Callable[..., Any] = _default_start_client,
        token_minter: Callable[[int, str, str], str] = _default_mint_sso_token,
        client_stager: Callable[..., Path] = stage_stress_worker_client,
        app_support_root: Optional[Path] = None,
        sleeper: Callable[[float], None] = time.sleep,
    ) -> None:
        validate_client_count(cfg.clients)
        if cfg.duration_sec <= 0.0:
            raise ValueError(f"--duration must be > 0, got {cfg.duration_sec}")
        if cfg.poll_interval_sec <= 0.0:
            raise ValueError(f"--poll-interval must be > 0, got {cfg.poll_interval_sec}")
        self.cfg = cfg
        self._port_allocator = port_allocator
        self._server_starter = server_starter
        self._client_starter = client_starter
        self._token_minter = token_minter
        self._client_stager = client_stager
        self._app_support_root = app_support_root
        self._sleeper = sleeper

        self._lock = threading.Lock()
        self._workers: Dict[str, Any] = {}
        self._rpc_latencies_ms: List[float] = []
        self._rpc_errors: List[str] = []
        self._telemetry_samples: List[Dict[str, Any]] = []
        self._churned_workers: Set[str] = set()
        self._churn_events: List[Dict[str, Any]] = []
        self._dropped_non_killed: List[str] = []
        self._peer_grid_sightings = 0
        self._chat_member_observations: List[int] = []
        self._phase_counts: Dict[str, int] = {
            "space_grid": 0,
            "economy_market": 0,
            "comms_fleet_mail": 0,
            "mass_transitions": 0,
            "churn_reconnect": 0,
        }
        self._external_grants_cents = 0

    def _call_worker(
        self,
        worker_id: str,
        method: str,
        params: Optional[Dict[str, Any]] = None,
        *,
        timeout: float = 30.0,
    ) -> Dict[str, Any]:
        assert_no_time_warp_action(method, params)
        with self._lock:
            handle = self._workers.get(worker_id)
        if handle is None:
            raise RuntimeError(f"Worker {worker_id} handle missing")
        t0 = time.monotonic()
        resp = handle.call(method, params or {}, timeout=timeout)
        elapsed_ms = (time.monotonic() - t0) * 1000.0
        with self._lock:
            self._rpc_latencies_ms.append(elapsed_ms)
        if not isinstance(resp, dict) or not resp.get("ok", False):
            err = f"{worker_id} {method} failed: {resp!r}"
            with self._lock:
                self._rpc_errors.append(err)
            raise RuntimeError(err)
        return resp

    def _check_non_killed_liveness(self) -> None:
        with self._lock:
            items = list(self._workers.items())
            churned = set(self._churned_workers)
        for wid, handle in items:
            if wid in churned:
                continue
            if getattr(handle, "killed_intentionally", False):
                continue
            if not handle.is_alive():
                msg = f"Non-killed client {wid} dropped unexpectedly (rc={handle.returncode()})"
                with self._lock:
                    if msg not in self._dropped_non_killed:
                        self._dropped_non_killed.append(msg)

    def _sample_telemetry(self, server: Any) -> Dict[str, Any]:
        ops_json = server.fetch_ops(timeout=2.0) or {}
        ops_sum = summarize_ops_snapshot(ops_json) if ops_json else {}
        rss_bytes = server.read_rss_bytes()
        bound_by_worker: Dict[str, int] = {}
        with self._lock:
            live_items = list(self._workers.items())
        for wid, handle in live_items:
            if not handle.is_alive():
                continue
            try:
                res = handle.call("stress_session_info", {}, timeout=3.0)
                if isinstance(res, dict) and res.get("ok"):
                    payload = res.get("result") or {}
                    bound_by_worker[wid] = int(payload.get("bound_objects_count", 0) or 0)
            except Exception:
                pass
        active_sessions = ops_sum.get("active_sessions_total")
        if active_sessions is None:
            status_json = server.fetch_status(timeout=1.5) or {}
            active_sessions = int(status_json.get("players", 0) or 0)
        sample = {
            "timestamp_unix": round(time.time(), 3),
            "rss_bytes": rss_bytes,
            "active_sessions": int(active_sessions or 0),
            "worker_bound_objects": bound_by_worker,
            "server_bound_objects_total": ops_sum.get("server_bound_objects_total"),
            "tick_summary": ops_sum.get("tick_summary"),
            "sequencer_dropped": int(ops_sum.get("sequencer_dropped", 0) or 0),
            "sequencer_invariant_violations": int(ops_sum.get("sequencer_invariant_violations", 0) or 0),
        }
        return sample

    def _run_space_grid_phase(self, active_ids: Sequence[str], specs_by_id: Dict[str, WorkerSpec]) -> None:
        # Simultaneous undock into Jita on the same grid (zero _advance_clock).
        def _undock_one(wid: str) -> int:
            info = self._call_worker(wid, "stress_session_info", {}).get("result") or {}
            if not int(info.get("station_id", 0) or 0) and int(info.get("solar_system_id", 0) or 0) == JITA_SYSTEM_ID:
                return int(info.get("ship_id", 0) or 0)
            self._call_worker(wid, "execute_action", {"action": {"type": "undock"}})
            post = self._call_worker(wid, "stress_session_info", {}).get("result") or {}
            return int(post.get("ship_id", 0) or 0)

        with ThreadPoolExecutor(max_workers=len(active_ids)) as pool:
            ship_futs = {pool.submit(_undock_one, wid): wid for wid in active_ids}
            peer_ships: Dict[str, int] = {}
            for fut in as_completed(ship_futs):
                wid = ship_futs[fut]
                peer_ships[wid] = fut.result()

        # Verify shared-grid fan-out / perform orbit, approach, stop movements.
        def _maneuver_one(wid: str, idx: int) -> None:
            state_resp = self._call_worker(wid, "get_state", {})
            state = state_resp.get("state") or state_resp.get("result") or {}
            target_peer_ids = [sid for peer_w, sid in peer_ships.items() if peer_w != wid and sid > 0]
            nearby = state.get("nearby_balls") or state.get("ballpark_item_ids") or []
            nearby_ids = {
                int(entry.get("item_id") if isinstance(entry, dict) else entry)
                for entry in nearby
                if (isinstance(entry, dict) and entry.get("item_id") is not None) or isinstance(entry, int)
            }
            if target_peer_ids and (nearby_ids & set(target_peer_ids)):
                with self._lock:
                    self._peer_grid_sightings += 1
            act_type = ("orbit", "approach", "stop")[idx % 3]
            action: Dict[str, Any] = {"type": act_type}
            if act_type in ("orbit", "approach"):
                if target_peer_ids:
                    action["item_id"] = target_peer_ids[0]
                    action["target"] = str(target_peer_ids[0])
                action["distance_m"] = 2500
            self._call_worker(wid, "execute_action", {"action": action})
            if idx % 2 == 0:
                self._call_worker(
                    wid,
                    "execute_action",
                    {
                        "action": {
                            "type": "warp_to",
                            "target": "Jita IV - Moon 4 - Caldari Navy Assembly Plant",
                            "item_id": JITA_STATION_ID,
                        }
                    },
                )
            self._call_worker(
                wid,
                "execute_action",
                {
                    "action": {
                        "type": "dock",
                        "target": "Jita IV - Moon 4 - Caldari Navy Assembly Plant",
                        "item_id": JITA_STATION_ID,
                        "station_id": JITA_STATION_ID,
                    }
                },
            )

        with ThreadPoolExecutor(max_workers=len(active_ids)) as pool:
            futs = [pool.submit(_maneuver_one, wid, idx) for idx, wid in enumerate(active_ids)]
            for fut in as_completed(futs):
                fut.result()

        with self._lock:
            self._phase_counts["space_grid"] += 1

    def _run_economy_phase(
        self,
        active_ids: Sequence[str],
        specs_by_id: Dict[str, WorkerSpec],
        round_idx: int,
    ) -> None:
        tid = self.cfg.shared_type_id
        # Competing buy / sell / modify / cancel waves across workers on shared type_id.
        def _market_worker(idx: int, wid: str) -> None:
            if idx % 2 == 0:
                self._call_worker(
                    wid,
                    "stress_market_order",
                    {"op": "sell", "type_id": tid, "price": 12.0 + float(idx), "quantity": 10, "station_id": JITA_STATION_ID},
                )
            else:
                self._call_worker(
                    wid,
                    "stress_market_order",
                    {"op": "buy", "type_id": tid, "price": 15.0 + float(idx), "quantity": 5, "station_id": JITA_STATION_ID},
                )
            self._call_worker(
                wid,
                "stress_market_order",
                {"op": "modify", "type_id": tid, "price": 14.0 + float(round_idx % 5), "station_id": JITA_STATION_ID},
            )
            self._call_worker(wid, "stress_market_order", {"op": "cancel", "type_id": tid})

        with ThreadPoolExecutor(max_workers=len(active_ids)) as pool:
            futs = [pool.submit(_market_worker, idx, wid) for idx, wid in enumerate(active_ids)]
            for fut in as_completed(futs):
                fut.result()

        # Concurrent wallet GiveCash rotation + station item trade pair.
        if len(active_ids) >= 2:
            def _transfer_pair(idx: int) -> None:
                src_wid = active_ids[idx]
                dst_wid = active_ids[(idx + 1) % len(active_ids)]
                dst_cid = int(specs_by_id[dst_wid].character_id)
                if dst_cid > 0:
                    self._call_worker(
                        src_wid,
                        "stress_give_cash",
                        {
                            "target_char_id": dst_cid,
                            "amount_isk": 2500.0,
                            "reason": f"StressTransfer_{round_idx}_{idx}",
                        },
                    )

            with ThreadPoolExecutor(max_workers=len(active_ids)) as pool:
                futs = [pool.submit(_transfer_pair, idx) for idx in range(len(active_ids))]
                for fut in as_completed(futs):
                    fut.result()

            initiator_wid = active_ids[0]
            partner_wid = active_ids[1]
            partner_cid = int(specs_by_id[partner_wid].character_id)
            if partner_cid > 0:
                init_resp = self._call_worker(
                    initiator_wid,
                    "stress_trade_items",
                    {
                        "role": "initiate",
                        "partner_char_id": partner_cid,
                        "type_id": tid,
                        "offer_isk": 1000.0,
                        "station_id": JITA_STATION_ID,
                    },
                )
                trade_id = int((init_resp.get("result") or {}).get("trade_id", 0) or 0)
                if trade_id > 0:
                    self._call_worker(
                        partner_wid,
                        "stress_trade_items",
                        {"role": "complete", "trade_id": trade_id, "station_id": JITA_STATION_ID},
                    )

        with self._lock:
            self._phase_counts["economy_market"] += 1

    def _run_comms_fleet_mail_phase(
        self,
        active_ids: Sequence[str],
        specs_by_id: Dict[str, WorkerSpec],
        round_idx: int,
    ) -> None:
        channel_id = f"solarsystemid2:{JITA_SYSTEM_ID}"
        # Sync local chat across all workers & broadcast concurrently.
        with ThreadPoolExecutor(max_workers=len(active_ids)) as pool:
            resync_futs = [
                pool.submit(
                    self._call_worker,
                    wid,
                    "stress_chat_op",
                    {"op": "resync", "channel_id": channel_id, "solar_system_id": JITA_SYSTEM_ID},
                )
                for wid in active_ids
            ]
            for fut in as_completed(resync_futs):
                fut.result()

        with ThreadPoolExecutor(max_workers=len(active_ids)) as pool:
            send_futs = [
                pool.submit(
                    self._call_worker,
                    wid,
                    "stress_chat_op",
                    {
                        "op": "send",
                        "channel_id": channel_id,
                        "message": f"o7 stress wave {round_idx} from {wid}",
                    },
                )
                for wid in active_ids
            ]
            for fut in as_completed(send_futs):
                fut.result()

        # Verify local member visibility across peers.
        for wid in active_ids:
            m_resp = self._call_worker(wid, "stress_chat_op", {"op": "members", "channel_id": channel_id})
            cnt = int((m_resp.get("result") or {}).get("member_count", 0) or 0)
            with self._lock:
                self._chat_member_observations.append(cnt)

        # Fleet invite / accept / broadcast / leave & cross-client mail.
        if len(active_ids) >= 2:
            leader_wid = active_ids[0]
            f_resp = self._call_worker(leader_wid, "stress_fleet_op", {"op": "create"})
            fleet_id = int((f_resp.get("result") or {}).get("fleet_id", 0) or 0)
            if fleet_id > 0:
                for member_wid in active_ids[1:]:
                    mcid = int(specs_by_id[member_wid].character_id)
                    if mcid > 0:
                        self._call_worker(
                            leader_wid,
                            "stress_fleet_op",
                            {"op": "invite", "target_char_id": mcid},
                        )
                        self._call_worker(
                            member_wid,
                            "stress_fleet_op",
                            {"op": "accept", "fleet_id": fleet_id},
                        )
                self._call_worker(leader_wid, "stress_fleet_op", {"op": "broadcast"})
                for wid in active_ids[1:]:
                    self._call_worker(wid, "stress_fleet_op", {"op": "leave"})
                self._call_worker(leader_wid, "stress_fleet_op", {"op": "leave"})

            for idx, wid in enumerate(active_ids):
                peer_wid = active_ids[(idx + 1) % len(active_ids)]
                peer_cid = int(specs_by_id[peer_wid].character_id)
                if peer_cid > 0:
                    m_resp = self._call_worker(
                        wid,
                        "stress_mail_op",
                        {
                            "op": "send",
                            "recipients": [peer_cid],
                            "subject": f"Stress Mail R{round_idx}",
                            "body": f"From {wid} to {peer_wid}",
                        },
                    )
                    mail_id = int((m_resp.get("result") or {}).get("mail_id", 0) or 0)
                    if mail_id > 0:
                        self._call_worker(peer_wid, "stress_mail_op", {"op": "read", "mail_id": mail_id})

        with self._lock:
            self._phase_counts["comms_fleet_mail"] += 1

    def _run_mass_transitions_phase(self, active_ids: Sequence[str]) -> None:
        # Undock -> Jump Jita->Perimeter -> Jump Perimeter->Jita -> Dock.
        def _jump_cycle(wid: str) -> None:
            self._call_worker(wid, "execute_action", {"action": {"type": "undock"}})
            self._call_worker(
                wid,
                "execute_action",
                {
                    "action": {
                        "type": "jump_gate",
                        "target": "Perimeter",
                        "destination_system_id": PERIMETER_SYSTEM_ID,
                    }
                },
            )
            self._call_worker(
                wid,
                "execute_action",
                {
                    "action": {
                        "type": "jump_gate",
                        "target": "Jita",
                        "destination_system_id": JITA_SYSTEM_ID,
                    }
                },
            )
            self._call_worker(
                wid,
                "execute_action",
                {
                    "action": {
                        "type": "dock",
                        "target": "Jita IV - Moon 4 - Caldari Navy Assembly Plant",
                        "item_id": JITA_STATION_ID,
                        "station_id": JITA_STATION_ID,
                    }
                },
            )

        with ThreadPoolExecutor(max_workers=len(active_ids)) as pool:
            futs = [pool.submit(_jump_cycle, wid) for wid in active_ids]
            for fut in as_completed(futs):
                fut.result()

        with self._lock:
            self._phase_counts["mass_transitions"] += 1

    def _run_churn_disconnect_and_reconnect(
        self,
        target_spec: WorkerSpec,
        ports: StressPortSet,
    ) -> None:
        wid = target_spec.worker_id
        with self._lock:
            self._churned_workers.add(wid)
            old_handle = self._workers.get(wid)

        t_kill = time.monotonic()
        if old_handle is not None:
            old_handle.kill_abrupt()

        # Re-mint SSO token and bring worker cleanly back online while siblings keep running.
        fresh_sso = self._token_minter(ports.esi_port, target_spec.username, target_spec.password_token)
        new_handle = self._client_starter(
            target_spec,
            ports=ports,
            sso_token=fresh_sso,
            silent=self.cfg.silent,
            client_wait_sec=self.cfg.client_wait_sec,
        )
        with self._lock:
            self._workers[wid] = new_handle

        self._call_worker(wid, "bootstrap_session", {"user": target_spec.username})
        info = self._call_worker(wid, "stress_session_info", {}).get("result") or {}
        if int(info.get("char_id", 0) or 0) > 0:
            target_spec.character_id = int(info["char_id"])

        with self._lock:
            self._phase_counts["churn_reconnect"] += 1
            self._churn_events.append(
                {
                    "worker_id": wid,
                    "reconnect_elapsed_sec": round(time.monotonic() - t_kill, 3),
                    "recovered_char_id": target_spec.character_id,
                    "timestamp": utc_now_iso(),
                }
            )

    def run(self) -> Dict[str, Any]:
        out_dir = Path(self.cfg.out_dir).resolve()
        stage_root = (
            Path(self.cfg.stage_root).resolve()
            if self.cfg.stage_root is not None
            else (out_dir / "stage_root")
        )
        out_dir.mkdir(parents=True, exist_ok=True)
        ports = self._port_allocator(self.cfg.clients)
        specs = build_worker_specs(
            self.cfg.clients,
            out_dir=out_dir,
            stage_root=stage_root,
            ports=ports,
            profile_prefix=self.cfg.settings_profile_prefix,
            initial_balance_isk=self.cfg.starter_isk,
        )
        specs_by_id = {s.worker_id: s for s in specs}

        sde_path, descriptors_path = _resolve_sde_and_descriptors(Path(self.cfg.worktree))
        world_db_path = out_dir / "stress_world.sqlite"
        server_cfg_path = out_dir / "stress_server.toml"
        server_log_path = out_dir / "server.log"
        lifecycle_dir = out_dir / "lifecycle"

        write_stress_server_config(
            server_cfg_path,
            ports=ports,
            sde_path=sde_path,
            world_db_path=world_db_path,
            worker_specs=specs,
        )

        # Stage isolated per-worker directories unconditionally (even in dry-run, staging overlay
        # validates isolated settings_profile + stage_root + inclient_cfg without copying GBs).
        for spec in specs:
            self._client_stager(
                spec,
                source_client_dir=self.cfg.client_app,
                copy_client_tree=(False if self.cfg.dry_run else self.cfg.copy_client_tree),
            )

        if self.cfg.dry_run:
            report = {
                "schema_version": 1,
                "mode": "dry_run",
                "passed": True,
                "clients": self.cfg.clients,
                "duration_sec": self.cfg.duration_sec,
                "zero_time_warp_enforced": True,
                "ports": asdict(ports),
                "server_config_path": str(server_cfg_path),
                "workers": [
                    {
                        "worker_id": s.worker_id,
                        "username": s.username,
                        "character_name": s.character_name,
                        "settings_profile": s.settings_profile,
                        "stage_dir": str(s.stage_dir),
                        "logs_dir": str(s.logs_dir),
                        "rpc_port": s.rpc_port,
                    }
                    for s in specs
                ],
                "timestamp": utc_now_iso(),
            }
            (out_dir / "result.json").write_text(json.dumps(report, indent=2), encoding="utf-8")
            cleanup_res = cleanup_stress_artifacts(
                specs,
                remove_stage=self.cfg.cleanup_stage,
                remove_profiles=self.cfg.cleanup_profiles,
                app_support_root=self._app_support_root,
            )
            report["cleanup"] = cleanup_res
            (out_dir / "result.json").write_text(json.dumps(report, indent=2), encoding="utf-8")
            return report

        server_bin = _resolve_server_binary(Path(self.cfg.worktree), self.cfg.server_bin)
        server = None
        stop_sampler = threading.Event()
        sampler_thread: Optional[threading.Thread] = None
        pre_rpc_snapshot: Dict[str, Any] = {}
        post_rpc_snapshot: Dict[str, Any] = {}
        pre_sqlite_snapshot: Optional[Dict[str, Any]] = None
        post_sqlite_snapshot: Optional[Dict[str, Any]] = None
        post_disconnect_sample: Optional[Dict[str, Any]] = None
        guard_payloads: Dict[str, Dict[str, Any]] = {}
        all_ops_snapshots: List[Dict[str, Any]] = []
        run_exception: Optional[str] = None

        try:
            server = self._server_starter(
                server_bin=server_bin,
                config_path=server_cfg_path,
                ports=ports,
                sde_path=sde_path,
                descriptors_path=descriptors_path,
                world_db_path=world_db_path,
                server_log=server_log_path,
                lifecycle_dir=lifecycle_dir,
            )

            # Mint SSO tokens & launch all N isolated clients concurrently.
            def _launch_one(spec: WorkerSpec) -> Tuple[str, Any]:
                tok = self._token_minter(ports.esi_port, spec.username, spec.password_token)
                h = self._client_starter(
                    spec,
                    ports=ports,
                    sso_token=tok,
                    silent=self.cfg.silent,
                    client_wait_sec=self.cfg.client_wait_sec,
                )
                return spec.worker_id, h

            with ThreadPoolExecutor(max_workers=len(specs)) as pool:
                for wid, handle in pool.map(_launch_one, specs):
                    with self._lock:
                        self._workers[wid] = handle

            # Pre-soak login bootstrap & starter hangar market liquidity seeding BEFORE pre_snapshot.
            for spec in specs:
                self._call_worker(spec.worker_id, "bootstrap_session", {"user": spec.username})
                info = self._call_worker(spec.worker_id, "stress_session_info", {}).get("result") or {}
                cid = int(info.get("char_id", 0) or 0)
                if cid > 0:
                    spec.character_id = cid
                self._call_worker(
                    spec.worker_id,
                    "stress_setup_items",
                    {
                        "type_id": self.cfg.shared_type_id,
                        "quantity": self.cfg.starter_item_qty,
                        "station_id": JITA_STATION_ID,
                    },
                )

            # Capture baseline snapshots (RPC + SQLite journal watermark).
            pre_worker_snaps: Dict[str, Dict[str, Any]] = {}
            for spec in specs:
                snap_res = self._call_worker(
                    spec.worker_id,
                    "stress_snapshot_state",
                    {"station_id": JITA_STATION_ID},
                )
                pre_worker_snaps[spec.worker_id] = dict(snap_res.get("result") or {})
            pre_rpc_snapshot = build_rpc_conservation_snapshot(
                pre_worker_snaps,
                [self.cfg.shared_type_id],
            )
            char_ids = [s.character_id for s in specs if s.character_id > 0]
            if world_db_path.exists() and len(char_ids) == len(specs):
                try:
                    pre_sqlite_snapshot = read_sqlite_conservation_snapshot(
                        world_db_path,
                        char_ids,
                        [self.cfg.shared_type_id],
                    )
                except sqlite3.Error:
                    pre_sqlite_snapshot = None

            # Start background telemetry sampler polling /ops, RSS, and per-session bound objects.
            def _telemetry_loop() -> None:
                while not stop_sampler.is_set():
                    try:
                        ops = server.fetch_ops(timeout=2.0)
                        if isinstance(ops, dict):
                            all_ops_snapshots.append(ops)
                        sample = self._sample_telemetry(server)
                        with self._lock:
                            self._telemetry_samples.append(sample)
                        self._check_non_killed_liveness()
                    except Exception:
                        pass
                    stop_sampler.wait(self.cfg.poll_interval_sec)

            sampler_thread = threading.Thread(target=_telemetry_loop, daemon=True)
            sampler_thread.start()

            # Soak workload loop (zero _advance_clock).
            soak_deadline = time.monotonic() + self.cfg.duration_sec
            next_churn_at = (
                time.monotonic() + self.cfg.churn_interval_sec
                if self.cfg.churn_interval_sec > 0.0
                else float("inf")
            )
            round_idx = 0
            churn_cursor = 0
            while time.monotonic() < soak_deadline:
                round_idx += 1
                active_ids = [s.worker_id for s in specs]
                self._run_space_grid_phase(active_ids, specs_by_id)
                self._check_non_killed_liveness()
                if time.monotonic() >= soak_deadline and round_idx >= 1:
                    break

                self._run_economy_phase(active_ids, specs_by_id, round_idx)
                self._run_comms_fleet_mail_phase(active_ids, specs_by_id, round_idx)
                self._run_mass_transitions_phase(active_ids)

                if time.monotonic() >= next_churn_at and len(specs) >= 2:
                    churn_spec = specs[churn_cursor % len(specs)]
                    churn_cursor += 1
                    self._run_churn_disconnect_and_reconnect(churn_spec, ports)
                    next_churn_at = time.monotonic() + self.cfg.churn_interval_sec

                self._check_non_killed_liveness()

            # Ensure at least one churn cycle exercised during soak if churn_interval_sec > 0 and elapsed hasn't fired yet
            # (only when duration allowed churn or explicit short tests). We do not force past soak if disabled.
            stop_sampler.set()
            if sampler_thread is not None:
                sampler_thread.join(timeout=5.0)

            # Final ops + post-soak client snapshots + guard hits.
            final_ops = server.fetch_ops(timeout=2.0)
            if isinstance(final_ops, dict):
                all_ops_snapshots.append(final_ops)
            self._telemetry_samples.append(self._sample_telemetry(server))

            post_worker_snaps: Dict[str, Dict[str, Any]] = {}
            for spec in specs:
                snap_res = self._call_worker(
                    spec.worker_id,
                    "stress_snapshot_state",
                    {"station_id": JITA_STATION_ID},
                )
                post_worker_snaps[spec.worker_id] = dict(snap_res.get("result") or {})
                try:
                    g_res = self._call_worker(spec.worker_id, "get_guard_hits", {})
                    guard_payloads[spec.worker_id] = dict(g_res.get("result") or g_res)
                except Exception as exc:
                    guard_payloads[spec.worker_id] = {
                        "client_guards_off": False,
                        "guard_hits_count": 1,
                        "server_caused_guard_hits": 1,
                        "error": str(exc),
                    }
            post_rpc_snapshot = build_rpc_conservation_snapshot(
                post_worker_snaps,
                [self.cfg.shared_type_id],
            )

        except Exception as exc:
            run_exception = f"{type(exc).__name__}: {exc}"
        finally:
            stop_sampler.set()
            if sampler_thread is not None:
                sampler_thread.join(timeout=3.0)
            with self._lock:
                closing_handles = list(self._workers.values())
            for h in closing_handles:
                try:
                    h.shutdown_graceful(timeout=8.0)
                except Exception:
                    pass
            if server is not None and server.is_alive():
                # Give server brief moment to reap sessions, then sample post-disconnect state.
                self._sleeper(0.1)
                try:
                    post_disconnect_sample = self._sample_telemetry(server)
                except Exception:
                    post_disconnect_sample = None
                try:
                    server.stop(timeout=15.0)
                except Exception:
                    pass

        # Read flushed SQLite DB after clean server shutdown (`PRAGMA wal_checkpoint(TRUNCATE)`).
        char_ids = [s.character_id for s in specs if s.character_id > 0]
        if world_db_path.exists() and len(char_ids) == len(specs):
            try:
                since_seq = int((pre_sqlite_snapshot or {}).get("max_journal_seq_idx", 0))
                post_sqlite_snapshot = read_sqlite_conservation_snapshot(
                    world_db_path,
                    char_ids,
                    [self.cfg.shared_type_id],
                    since_seq_idx=since_seq,
                )
            except sqlite3.Error:
                post_sqlite_snapshot = None

        # Compare authoritative pre_rpc_snapshot (captured live right after pre-soak seeding)
        # against flushed post_sqlite_snapshot (when available) or post_rpc_snapshot.
        baseline_snap = pre_rpc_snapshot or pre_sqlite_snapshot
        final_snap = post_sqlite_snapshot or post_rpc_snapshot
        if baseline_snap is not None and final_snap is not None and baseline_snap and final_snap:
            fees_info = (post_sqlite_snapshot or {}).get("fees_since_baseline") or {}
            conservation_res = verify_conservation(
                baseline_snap,
                final_snap,
                [self.cfg.shared_type_id],
                broker_fees_paid_cents=fees_info.get("broker_fees_paid_cents"),
                sales_taxes_paid_cents=fees_info.get("sales_taxes_paid_cents"),
                external_net_isk_cents=self._external_grants_cents,
            )
        else:
            conservation_res = {
                "ok": False,
                "issues": ["Missing pre/post asset snapshots for conservation check"],
            }

        guard_res = (
            verify_worker_guard_hits(guard_payloads)
            if guard_payloads
            else {"ok": False, "client_guards_off": False, "guard_hits_count": 0, "issues": ["No guard telemetry collected"]}
        )

        worker_log_dirs = {s.worker_id: s.logs_dir for s in specs}
        log_scan_res = scan_stress_logs(
            server_log_path,
            worker_log_dirs,
            lifecycle_dir=lifecycle_dir,
            churned_workers=self._churned_workers,
        )

        resource_res = evaluate_resource_stability(
            self._telemetry_samples,
            post_disconnect_sample=post_disconnect_sample,
            max_rss_mb=self.cfg.max_rss_mb,
            max_rss_growth_mb=self.cfg.max_rss_growth_mb,
            max_bound_objects_per_session=self.cfg.max_bound_objects_per_session,
        )

        # Aggregate tick durations across `/ops` snapshots & client RPC latency percentiles.
        all_tick_durations: List[float] = []
        seen_tick_seqs: Set[int] = set()
        latest_ops_summary: Dict[str, Any] = {}
        for ops in all_ops_snapshots:
            for tick in ops.get("last_ticks") or []:
                if not isinstance(tick, dict):
                    continue
                tseq = int(tick.get("tick_seq", -1))
                if tseq not in seen_tick_seqs:
                    seen_tick_seqs.add(tseq)
                    all_tick_durations.append(float(tick.get("duration_ms", 0.0)))
            latest_ops_summary = summarize_ops_snapshot(ops)

        tick_stats = summarize_latencies_ms(all_tick_durations)
        slow_ticks = sum(1 for d in all_tick_durations if d > self.cfg.tick_latency_warn_ms)
        latency_summary = {
            "client_rpc_ms": summarize_latencies_ms(self._rpc_latencies_ms),
            "server_tick_ms": tick_stats,
            "tick_latency_warn_ms": self.cfg.tick_latency_warn_ms,
            "ticks_exceeding_warn_threshold": slow_ticks,
            "server_ops_histograms": latest_ops_summary,
        }

        passed = (
            run_exception is None
            and len(self._rpc_errors) == 0
            and len(self._dropped_non_killed) == 0
            and conservation_res.get("ok", False)
            and guard_res.get("ok", False)
            and log_scan_res.get("ok", False)
            and resource_res.get("ok", False)
        )

        cleanup_res = cleanup_stress_artifacts(
            specs,
            remove_stage=self.cfg.cleanup_stage,
            remove_profiles=self.cfg.cleanup_profiles,
            app_support_root=self._app_support_root,
        )

        report = {
            "schema_version": 1,
            "mode": "stress",
            "passed": bool(passed),
            "timestamp": utc_now_iso(),
            "clients": self.cfg.clients,
            "duration_sec": self.cfg.duration_sec,
            "zero_time_warp_enforced": True,
            "ports": asdict(ports),
            "phase_counts": dict(self._phase_counts),
            "peer_grid_sightings": int(self._peer_grid_sightings),
            "chat_member_observations": list(self._chat_member_observations),
            "churn_events": list(self._churn_events),
            "run_exception": run_exception,
            "rpc_errors": list(self._rpc_errors),
            "dropped_non_killed_sessions": list(self._dropped_non_killed),
            "conservation": conservation_res,
            "guards": guard_res,
            "logs": log_scan_res,
            "resources": resource_res,
            "latency_summary": latency_summary,
            "cleanup": cleanup_res,
        }
        (out_dir / "result.json").write_text(json.dumps(report, indent=2), encoding="utf-8")
        return report


# ---------------------------------------------------------------------------
# CLI Entry Point
# ---------------------------------------------------------------------------


def build_arg_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description="Run 4-8 simultaneous real EVE.app clients against one shared eve-server (Issue #1757)."
    )
    parser.add_argument(
        "--clients",
        type=int,
        default=DEFAULT_STRESS_CLIENTS,
        help=f"Number of simultaneous real EVE.app clients ({MIN_STRESS_CLIENTS}-{MAX_STRESS_CLIENTS}, default {DEFAULT_STRESS_CLIENTS})",
    )
    parser.add_argument(
        "--duration",
        type=float,
        default=DEFAULT_DURATION_SEC,
        help=f"Soak duration in wall-clock seconds with zero time-warps (default {DEFAULT_DURATION_SEC})",
    )
    parser.add_argument(
        "--out",
        type=Path,
        default=REPO_ROOT / "out" / "multi_client_stress",
        help="Output directory for server logs, worker logs, and result.json",
    )
    parser.add_argument(
        "--stage-root",
        type=Path,
        default=None,
        help="Root directory for per-worker isolated client stage dirs (defaults to <out>/stage_root)",
    )
    parser.add_argument(
        "--worktree",
        type=Path,
        default=REPO_ROOT,
        help="Repository worktree root containing data/ and target/",
    )
    parser.add_argument("--server-bin", type=Path, default=None, help="Path to eve-server binary")
    parser.add_argument("--client-app", type=Path, default=None, help="Path to EVE.app or build directory")
    parser.add_argument(
        "--settings-profile-prefix",
        default="evomu_stress",
        help="Prefix for isolated per-worker /settingsprofile=<prefix>_w<n> profiles",
    )
    parser.add_argument("--shared-type-id", type=int, default=DEFAULT_SHARED_TYPE_ID)
    parser.add_argument("--starter-isk", type=float, default=DEFAULT_STARTER_BALANCE_ISK)
    parser.add_argument("--starter-item-qty", type=int, default=DEFAULT_STARTER_ITEM_QTY)
    parser.add_argument(
        "--churn-interval",
        type=float,
        default=DEFAULT_CHURN_INTERVAL_SEC,
        help="Interval (seconds) between mid-soak SIGKILL+reconnect churn cycles (0 disables)",
    )
    parser.add_argument("--poll-interval", type=float, default=DEFAULT_POLL_INTERVAL_SEC)
    parser.add_argument("--client-wait", type=float, default=DEFAULT_CLIENT_WAIT_SEC)
    parser.add_argument("--max-rss-mb", type=float, default=DEFAULT_MAX_RSS_MB)
    parser.add_argument("--max-rss-growth-mb", type=float, default=DEFAULT_MAX_RSS_GROWTH_MB)
    parser.add_argument(
        "--max-bound-objects-per-session",
        type=int,
        default=DEFAULT_MAX_BOUND_OBJECTS_PER_SESSION,
    )
    parser.add_argument("--tick-latency-warn-ms", type=float, default=DEFAULT_TICK_LATENCY_WARN_MS)
    parser.add_argument("--silent", action="store_true", help="Pass /silent to EVE.app")
    parser.add_argument(
        "--no-cleanup-stage",
        action="store_true",
        help="Keep isolated per-worker stage directories after run",
    )
    parser.add_argument(
        "--no-cleanup-profiles",
        action="store_true",
        help="Keep CCP EVE settings profiles after run",
    )
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="Validate ports, server TOML, and per-worker staging overlays without launching binaries",
    )
    return parser


def parse_args(argv: Optional[Sequence[str]] = None) -> StressRunConfig:
    parser = build_arg_parser()
    ns = parser.parse_args(argv)
    try:
        validate_client_count(ns.clients)
    except ValueError as exc:
        parser.error(str(exc))
    if ns.duration <= 0.0 or not math.isfinite(ns.duration):
        parser.error(f"--duration must be positive finite, got {ns.duration}")
    if ns.poll_interval <= 0.0 or not math.isfinite(ns.poll_interval):
        parser.error(f"--poll-interval must be positive finite, got {ns.poll_interval}")
    if ns.churn_interval < 0.0 or not math.isfinite(ns.churn_interval):
        parser.error(f"--churn-interval must be >= 0, got {ns.churn_interval}")
    if ns.shared_type_id <= 0:
        parser.error(f"--shared-type-id must be positive, got {ns.shared_type_id}")
    if ns.starter_isk <= 0.0 or not math.isfinite(ns.starter_isk):
        parser.error(f"--starter-isk must be positive finite, got {ns.starter_isk}")
    if ns.max_rss_mb <= 0.0 or ns.max_rss_growth_mb < 0.0:
        parser.error("RSS limits must be positive/non-negative")

    return StressRunConfig(
        clients=int(ns.clients),
        duration_sec=float(ns.duration),
        out_dir=Path(ns.out),
        stage_root=Path(ns.stage_root) if ns.stage_root is not None else None,
        worktree=Path(ns.worktree),
        server_bin=Path(ns.server_bin) if ns.server_bin is not None else None,
        client_app=Path(ns.client_app) if ns.client_app is not None else None,
        settings_profile_prefix=str(ns.settings_profile_prefix),
        shared_type_id=int(ns.shared_type_id),
        starter_isk=float(ns.starter_isk),
        starter_item_qty=int(ns.starter_item_qty),
        churn_interval_sec=float(ns.churn_interval),
        poll_interval_sec=float(ns.poll_interval),
        client_wait_sec=float(ns.client_wait),
        max_rss_mb=float(ns.max_rss_mb),
        max_rss_growth_mb=float(ns.max_rss_growth_mb),
        max_bound_objects_per_session=int(ns.max_bound_objects_per_session),
        tick_latency_warn_ms=float(ns.tick_latency_warn_ms),
        silent=bool(ns.silent),
        cleanup_stage=not bool(ns.no_cleanup_stage),
        cleanup_profiles=not bool(ns.no_cleanup_profiles),
        dry_run=bool(ns.dry_run),
    )


def main(argv: Optional[Sequence[str]] = None) -> int:
    cfg = parse_args(argv)
    runner = MultiClientStressRunner(cfg)
    report = runner.run()
    print(json.dumps({"passed": report.get("passed", False), "out": str(cfg.out_dir)}, indent=2))
    return 0 if report.get("passed", False) else 1


if __name__ == "__main__":
    sys.exit(main())
