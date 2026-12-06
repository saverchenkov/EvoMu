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
DEFAULT_STARTER_BALANCE_ISK = 50_000_000
DEFAULT_STARTER_ITEM_QTY = 5000
DEFAULT_WORKER_RPC_TIMEOUT = 60.0
ORDER_MODIFY_COOLDOWN_SEC = 300.0
MIN_WARP_DISTANCE_M = 150_000.0

JITA_SYSTEM_ID = 30000142
JITA_STATION_ID = 60003760
JITA_REGION_ID = 10000002
PERIMETER_SYSTEM_ID = 30000144
DEFAULT_SHARED_TYPE_ID = 34  # Tritanium

# Dedicated GM account used ONLY by pre-soak item seeding via evomu_bridge;
# worker accounts remain strictly non-GM [[player_accounts]].
STRESS_GM_USER = "evomu_stress_gm"
STRESS_GM_PASSWORD = "evomu-stress-gm-secret"
STRESS_GM_CHAR_ID = 90_000_099
STRESS_GM_CHAR_NAME = "Stress GM Seeder"

# Journal entry types representing external GM ISK injections (crates/eve-server/src/services/character_gm_auth_slash.rs).
GM_GRANT_ENTRY_TYPES = frozenset({"GMGiveIsk", "GmGrant", "SlashGiveIsk"})

# Hard-enforced exclusion list: stress runner must NEVER invoke artificial time-warps.
FORBIDDEN_TIME_WARP_ACTIONS = frozenset(
    {
        "_advance_clock",
        "advance_clock",
        "advance_server_time",
        "clear_timers",
        "ClearSessionTimer",
        "complete_skills",
        "advance_upwell_timer",
        "complete_industry_jobs",
        "open_structure_cosmetics",
        "reload_hook",
        "time_control",
        "timeControl",
        "AdvanceTime",
        "ClearTimers",
        "set_clock_offset",
    }
)
FORBIDDEN_TIME_WARP_ACTIONS_LOWER = frozenset(m.lower() for m in FORBIDDEN_TIME_WARP_ACTIONS)

FORBIDDEN_TIME_WARP_SLASH_VERBS = frozenset(
    {
        "/advancetime",
        "/cleartimers",
        "/fastforward",
        "/ff",
        "/completeskills",
        "/finishskills",
        "/trainskills",
        "/completeindustry",
        "/finishjobs",
        "/industrytimer",
        "/finishstructure",
        "/structuretimer",
        "/upwelltimer",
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


def _extract_slash_verb(raw: Any) -> str:
    txt = str(raw or "").strip().lower()
    if not txt.startswith("/"):
        return ""
    return txt.split(None, 1)[0]


def assert_no_time_warp_action(action_or_method: str, params: Optional[Dict[str, Any]] = None) -> None:
    """Reject any accidental invocation of clock-jumping / time-warp helpers, slash aliases, or overrides."""
    name = (action_or_method or "").strip()
    if name.lower() in FORBIDDEN_TIME_WARP_ACTIONS_LOWER:
        raise RuntimeError(
            f"Time-warp or forbidden action {name!r} is disabled in multi-client stress mode (zero _advance_clock)"
        )
    verb_top = _extract_slash_verb(name)
    if verb_top in FORBIDDEN_TIME_WARP_SLASH_VERBS:
        raise RuntimeError(
            f"Time-warp slash command {name!r} is forbidden in multi-client stress mode"
        )

    def _inspect_mapping(mapping: Dict[str, Any]) -> None:
        for key in ("type", "action", "method", "cmd"):
            raw_val = mapping.get(key)
            if isinstance(raw_val, str):
                sub_name = raw_val.strip()
                if sub_name.lower() in FORBIDDEN_TIME_WARP_ACTIONS_LOWER:
                    raise RuntimeError(
                        f"Time-warp or forbidden sub-action {sub_name!r} is disabled in multi-client stress mode"
                    )
                if _extract_slash_verb(sub_name) in FORBIDDEN_TIME_WARP_SLASH_VERBS:
                    raise RuntimeError(
                        f"Time-warp slash sub-action {sub_name!r} is forbidden in multi-client stress mode"
                    )
        for key in ("command", "slash", "slash_cmd", "target"):
            cmd_val = str(mapping.get(key) or "").strip()
            if _extract_slash_verb(cmd_val) in FORBIDDEN_TIME_WARP_SLASH_VERBS:
                raise RuntimeError(
                    f"Time-warp slash command {cmd_val!r} is forbidden in multi-client stress mode"
                )
        for tc_key in ("host_time_control", "time_control"):
            if bool(mapping.get(tc_key)):
                raise RuntimeError(
                    f"Time-control override {tc_key!r} is forbidden in multi-client stress mode"
                )
        if "scenario_mode" in mapping and not bool(mapping.get("scenario_mode")):
            raise RuntimeError(
                "Disabling scenario_mode is forbidden in multi-client stress mode"
            )

    if isinstance(params, dict):
        candidates: List[Dict[str, Any]] = [params]
        nested_params = params.get("params")
        if isinstance(nested_params, dict):
            candidates.append(nested_params)
        for container in list(candidates):
            act = container.get("action")
            if isinstance(act, dict):
                candidates.append(act)
        for cand in candidates:
            _inspect_mapping(cand)


def validate_whole_isk_amount(value: Any, name: str = "initial_balance_isk") -> int:
    """Validate that an ISK amount is a positive whole integer (matching Option<i64> config)."""
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        raise ValueError(f"{name} must be a positive whole-ISK integer, got {value!r}")
    if isinstance(value, float):
        if not math.isfinite(value) or not value.is_integer():
            raise ValueError(f"{name} must be a whole-ISK integer (no fractional ISK), got {value!r}")
    whole = int(round(float(value)))
    if whole <= 0:
        raise ValueError(f"{name} must be positive, got {value!r}")
    return whole


def round_to_4_sig_figs(price: float) -> float:
    """Round a positive price to EVE's 4-significant-figure market tick rule."""
    val = float(price)
    if not math.isfinite(val) or val <= 0.0:
        return 0.01
    exp = math.floor(math.log10(abs(val)))
    scale = 10.0 ** (3 - exp)
    rounded = round(val * scale) / scale
    return round(max(0.01, rounded), 2)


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
    initial_balance_isk: int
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
    initial_balance_isk: int = DEFAULT_STARTER_BALANCE_ISK,
    client_build_id: str = "local",
) -> List[WorkerSpec]:
    """Construct N completely disjoint WorkerSpec instances with verified uniqueness."""
    validate_client_count(num_workers)
    ports.validate_distinct()
    if len(ports.worker_rpc_ports) != num_workers:
        raise ValueError(
            f"worker_rpc_ports length ({len(ports.worker_rpc_ports)}) != num_workers ({num_workers})"
        )
    whole_isk = validate_whole_isk_amount(initial_balance_isk, "initial_balance_isk")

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
        # Place inclient_cfg inside logs_dir so evomu_site writes client_tracebacks.log where teardown preserves it and log scans read it.
        w_cfg_path = w_logs_dir / f"inclient_cfg_{worker_id}.json"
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
                initial_balance_isk=whole_isk,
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
    """Generate eve-server TOML configuring 1 shared server, N non-GM players, and 1 GM seeder."""
    ports.validate_distinct()
    verify_worker_specs_isolation(worker_specs)
    for spec in worker_specs:
        if spec.username == STRESS_GM_USER:
            raise ValueError(f"Worker username collides with dedicated GM seeder {STRESS_GM_USER!r}")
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
        "# Dedicated pre-soak GM seeder account (seed_demo = false; worker accounts remain non-GM).",
        "[[admin_accounts]]",
        f"username = {_toml_str(STRESS_GM_USER)}",
        f"password_token = {_toml_str(STRESS_GM_PASSWORD)}",
        f"character_id = {int(STRESS_GM_CHAR_ID)}",
        f"character_name = {_toml_str(STRESS_GM_CHAR_NAME)}",
        "",
    ]

    for spec in worker_specs:
        whole_isk = validate_whole_isk_amount(spec.initial_balance_isk, f"{spec.worker_id}.initial_balance_isk")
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
                f"initial_balance_isk = {int(round(whole_isk))}",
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
import time

_STR_TYPES = (str,) if sys.version_info[0] >= 3 else (str, unicode)
_NUM_TYPES = (int, float) if sys.version_info[0] >= 3 else (int, long, float)

_FORBIDDEN_TIME_WARP_ACTIONS_LOWER = frozenset([
    "_advance_clock",
    "advance_clock",
    "advance_server_time",
    "clear_timers",
    "clearsessiontimer",
    "complete_skills",
    "advance_upwell_timer",
    "complete_industry_jobs",
    "open_structure_cosmetics",
    "reload_hook",
    "time_control",
    "timecontrol",
    "advancetime",
    "cleartimers",
    "set_clock_offset",
])

_FORBIDDEN_TIME_WARP_SLASH_VERBS = frozenset([
    "/advancetime",
    "/cleartimers",
    "/fastforward",
    "/ff",
    "/completeskills",
    "/finishskills",
    "/trainskills",
    "/completeindustry",
    "/finishjobs",
    "/industrytimer",
    "/finishstructure",
    "/structuretimer",
    "/upwelltimer",
])


def _sleep_ms_safe(ms):
    try:
        import evomu_inclient_helpers as _h
        fn = getattr(_h, "_sleep_ms", None)
        if callable(fn):
            fn(ms)
            return
    except Exception:
        pass
    time.sleep(max(0.005, float(ms) / 1000.0))


def _wait_session_timer_clear(max_wait_sec=12.0):
    try:
        import evomu_inclient_helpers as _h
        fn = getattr(_h, "_wait_session_timer_clear", None)
        if callable(fn):
            fn(max_wait_sec=max_wait_sec)
            return True
    except Exception:
        pass
    return False


def _extract_slash_verb(raw):
    txt = _safe_str(raw or "").strip().lower()
    if not txt.startswith("/"):
        return ""
    parts = txt.split(None, 1)
    return parts[0] if parts else ""


def _safe_seq_len(val):
    if val is None:
        return 0
    if isinstance(val, (list, tuple, set, dict)):
        return len(val)
    try:
        return len(val)
    except Exception:
        pass
    try:
        cnt = 0
        for _ in val:
            cnt += 1
        return cnt
    except Exception:
        return 0


def _count_chat_members(members):
    if members is None:
        return 0
    rows = _get_field(members, "members", None)
    if rows is not None:
        return _safe_seq_len(rows)
    explicit = _get_field(members, "memberCount", None)
    if explicit is not None and not isinstance(explicit, bool):
        try:
            return int(explicit)
        except Exception:
            pass
    if isinstance(members, (list, tuple)):
        return len(members)
    return 0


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
            return {
                "ok": True,
                "result": {
                    "op": "buy",
                    "order_id": _extract_id(res, ("orderID", "id")),
                    "filled_immediately": bool(_get_field(res, "filledImmediately", False)),
                },
            }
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
            return {
                "ok": True,
                "result": {
                    "op": "sell",
                    "order_id": _extract_id(res, ("orderID", "id")),
                    "filled_immediately": bool(_get_field(res, "filledImmediately", False)),
                },
            }
        if op == "book":
            res = mkt.GetOrders(type_id)
            sells = res[0] if isinstance(res, (list, tuple)) and len(res) >= 1 else []
            buys = res[1] if isinstance(res, (list, tuple)) and len(res) >= 2 else []
            sell_prices = []
            buy_prices = []
            for row in (sells or []):
                row_station = int(_get_field(row, "stationID", station_id) or 0)
                if row_station == station_id:
                    p = float(_get_field(row, "price", 0.0) or 0.0)
                    if p > 0.0:
                        sell_prices.append(p)
            for row in (buys or []):
                row_station = int(_get_field(row, "stationID", station_id) or 0)
                if row_station == station_id:
                    p = float(_get_field(row, "price", 0.0) or 0.0)
                    if p > 0.0:
                        buy_prices.append(p)
            return {
                "ok": True,
                "result": {
                    "op": "book",
                    "lowest_ask": min(sell_prices) if sell_prices else None,
                    "highest_bid": max(buy_prices) if buy_prices else None,
                },
            }
        if op == "modify":
            order_id = int(params.get("order_id", 0) or 0)
            expect_cooldown = bool(params.get("expect_cooldown", False))
            char_orders = mkt.GetCharOrders() or []
            open_ids = set(int(_get_field(o, "orderID", 0) or 0) for o in char_orders)
            if order_id <= 0:
                for o in char_orders:
                    if int(_get_field(o, "typeID", 0) or 0) == type_id:
                        order_id = int(_get_field(o, "orderID", 0) or 0)
                        break
            elif order_id not in open_ids:
                return {"ok": True, "result": {"op": "modify", "skipped": "order_not_open", "order_id": order_id}}
            if order_id <= 0:
                return {"ok": True, "result": {"op": "modify", "skipped": "no_open_order"}}
            try:
                mkt.ModifyCharOrder(order_id, price, False, True, False)
            except Exception as exc:
                if expect_cooldown and "OrderModificationCooldown" in _safe_str(exc):
                    return {
                        "ok": True,
                        "result": {
                            "op": "modify",
                            "order_id": order_id,
                            "cooldown_enforced": True,
                        },
                    }
                raise
            if expect_cooldown:
                return {
                    "ok": False,
                    "error": "Expected OrderModificationCooldown rejection on fresh order %d" % (order_id,),
                }
            return {"ok": True, "result": {"op": "modify", "order_id": order_id}}
        if op == "cancel":
            order_id = int(params.get("order_id", 0) or 0)
            char_orders = mkt.GetCharOrders() or []
            open_ids = set(int(_get_field(o, "orderID", 0) or 0) for o in char_orders)
            if order_id <= 0:
                if char_orders:
                    order_id = int(_get_field(char_orders[0], "orderID", 0) or 0)
            elif order_id not in open_ids:
                return {"ok": True, "result": {"op": "cancel", "skipped": "order_not_open", "order_id": order_id}}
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
            req_qty = max(1, int(params.get("quantity", 1) or 1))
            offer_isk = float(params.get("offer_isk", 0.0))
            item_id, avail_qty = _find_hangar_item(sm, station_id, type_id, min_qty=1)
            offer_qty = min(req_qty, int(avail_qty)) if item_id > 0 else 0
            t_res = trade_mgr.InitiateTrade(partner_id, station_id)
            list_fn = getattr(t_res, "List", None)
            if callable(list_fn):
                t_info = list_fn()
                trade_id = _extract_id(t_info, ("tradeContainerID", "tradeID", "id"))
                if item_id > 0 and offer_qty > 0:
                    t_res.AddItem(item_id, offer_qty)
                if offer_isk > 0.0:
                    t_res.OfferMoney(offer_isk)
                t_res.MakeOffer()
            else:
                trade_id = _extract_id(t_res, ("tradeContainerID", "tradeID", "id"))
                if item_id > 0 and offer_qty > 0:
                    trade_mgr.AddItem(trade_id, item_id, offer_qty)
                if offer_isk > 0.0:
                    trade_mgr.OfferMoney(trade_id, offer_isk)
                trade_mgr.MakeOffer(trade_id)
            return {"ok": True, "result": {"trade_id": trade_id, "item_id": item_id, "quantity": offer_qty}}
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
                    "system_channels": _safe_seq_len(chans),
                    "joined": join_res is not None,
                    "member_count": _count_chat_members(members),
                },
            }
        if op == "members":
            members = xmpp.GetMembers(channel_id)
            return {"ok": True, "result": {"channel_id": channel_id, "member_count": _count_chat_members(members)}}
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
            # stationSvc.Dock sets a 10s "dock" session-change timer that rejects AcceptInvite with SessionChangeTimerActive.
            # Client session.nextSessionChange may be None or trail server time, so retry in a bounded 12.0s real-time loop.
            deadline = time.time() + 12.0
            while True:
                rem = max(0.0, deadline - time.time())
                _wait_session_timer_clear(max_wait_sec=rem)
                try:
                    res = fmgr.AcceptInvite(fid, 0, 0)
                    break
                except Exception as exc:
                    if "SessionChangeTimerActive" not in _safe_str(exc) or time.time() >= deadline:
                        raise
                    _sleep_ms_safe(1000)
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
        method_s = _safe_str(method).strip()
        raw_params = req_dict.get("params")
        # Mirror evomu_playtester_hook.py (`params = req.get("params") or req`) for flat requests.
        params = raw_params if isinstance(raw_params, dict) and raw_params else req_dict
        if method_s.lower() in _FORBIDDEN_TIME_WARP_ACTIONS_LOWER or _extract_slash_verb(method_s) in _FORBIDDEN_TIME_WARP_SLASH_VERBS:
            return {"ok": False, "error": "time-warp or forbidden method %r disabled in stress mode" % (method,)}

        inspect_dicts = [req_dict]
        if isinstance(raw_params, dict):
            inspect_dicts.append(raw_params)
        for _container in list(inspect_dicts):
            _act = _container.get("action")
            if isinstance(_act, dict):
                inspect_dicts.append(_act)

        for _d in inspect_dicts:
            for _tkey in ("type", "action", "method", "cmd"):
                _val = _d.get(_tkey)
                if isinstance(_val, _STR_TYPES):
                    _val_s = _safe_str(_val).strip()
                    if _val_s.lower() in _FORBIDDEN_TIME_WARP_ACTIONS_LOWER:
                        return {"ok": False, "error": "time-warp or forbidden sub-action %r disabled in stress mode" % (_val_s,)}
                    if _extract_slash_verb(_val_s) in _FORBIDDEN_TIME_WARP_SLASH_VERBS:
                        return {"ok": False, "error": "time-warp slash %r disabled in stress mode" % (_val_s,)}
            for _k in ("command", "slash", "slash_cmd", "target"):
                if _extract_slash_verb(_d.get(_k)) in _FORBIDDEN_TIME_WARP_SLASH_VERBS:
                    return {"ok": False, "error": "time-warp slash %r disabled in stress mode" % (_d.get(_k),)}
            for _tc in ("host_time_control", "time_control"):
                if bool(_d.get(_tc)):
                    return {"ok": False, "error": "time-control override %r disabled in stress mode" % (_tc,)}
            if "scenario_mode" in _d and not bool(_d.get("scenario_mode")):
                return {"ok": False, "error": "scenario_mode=False disabled in stress mode"}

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
    env["EVE_PUBLIC_GATEWAY_ADDRESS"] = f"127.0.0.1:{ports.quasar_grpc_port}"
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

    # Write per-worker in-client JSON configuration with allow_time_control=False, host_gm_port=0,
    # defer_char_select=False, and per-worker isolated run_dir/out_dir.
    inclient_cfg = {
        "user": spec.username,
        "password": spec.password_token,
        "char_id": int(spec.character_id or 0),
        "defer_char_select": False,
        "scenario_mode": True,
        "allow_time_control": False,
        "host_gm_port": 0,
        "playtester_port": int(spec.rpc_port),
        "run_dir": str(spec.logs_dir),
        "out_dir": str(spec.logs_dir),
        "client_logs_dir": str(spec.logs_dir),
        "window_width": int(spec.window_width),
        "window_height": int(spec.window_height),
        "window_left": int(spec.window_left),
        "window_top": int(spec.window_top),
        "window_ui_scale": 1.0,
    }
    spec.inclient_cfg_path.parent.mkdir(parents=True, exist_ok=True)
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


def _parse_isk_cents_json(raw: Any) -> int:
    if isinstance(raw, bool):
        return 0
    if isinstance(raw, int):
        return raw
    if isinstance(raw, float):
        return int(round(raw))
    if isinstance(raw, (list, tuple)) and raw:
        return _parse_isk_cents_json(raw[0])
    if isinstance(raw, dict):
        for k in ("cents", "raw_cents", "0"):
            if k in raw:
                return _parse_isk_cents_json(raw[k])
    return 0


def read_sqlite_conservation_snapshot(
    world_db_path: Path,
    character_ids: Sequence[int],
    tracked_type_ids: Sequence[int],
    *,
    since_seq_idx: int = 0,
    since_market_tx_id: int = 0,
) -> Dict[str, Any]:
    """
    Read exact character balances, open buy order escrow, inventory + sell-order item counts,
    wallet journal fee/tax/GM-grant deltas, and non-worker market counterparty fills directly
    from flushed world SQLite database.
    """
    char_list = sorted({int(c) for c in character_ids if int(c) > 0})
    char_set = set(char_list)
    type_list = sorted({int(t) for t in tracked_type_ids if int(t) > 0})
    type_set = set(type_list)
    if not char_list:
        raise ValueError("character_ids must be non-empty for SQLite conservation snapshot")

    uri = f"file:{Path(world_db_path).resolve()}?mode=ro"
    conn = sqlite3.connect(uri, uri=True, timeout=10.0)
    try:
        conn.row_factory = sqlite3.Row
        cur = conn.cursor()
        placeholders = ",".join("?" for _ in char_list)

        cur.execute("SELECT name FROM sqlite_master WHERE type = 'table'")
        existing_tables = {str(r["name"]) for r in cur.fetchall()}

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
            elif etype in GM_GRANT_ENTRY_TYPES:
                external_grants_cents += amt

        # Reconcile fills against non-worker counterparties (e.g. Dual-Anchor NPC orders
        # owner_id=1_000_035 / 1_000_125) stored in domain_rows or legacy market_transactions.
        market_txs_by_id: Dict[int, Dict[str, Any]] = {}
        if "domain_rows" in existing_tables:
            cur.execute(
                "SELECT key, value FROM domain_rows WHERE domain = 'ledger.market_transactions'"
            )
            for row in cur.fetchall():
                try:
                    rec = json.loads(str(row["value"]))
                except ValueError:
                    continue
                if isinstance(rec, dict):
                    tx_id = int(rec.get("transaction_id") or row["key"] or 0)
                    if tx_id > 0:
                        market_txs_by_id[tx_id] = rec
        if "market_transactions" in existing_tables:
            cur.execute("SELECT transaction_id, tx_json FROM market_transactions")
            for row in cur.fetchall():
                try:
                    rec = json.loads(str(row["tx_json"]))
                except ValueError:
                    continue
                if isinstance(rec, dict):
                    tx_id = int(rec.get("transaction_id") or row["transaction_id"] or 0)
                    if tx_id > 0 and tx_id not in market_txs_by_id:
                        market_txs_by_id[tx_id] = rec

        max_market_tx_id = max(market_txs_by_id.keys()) if market_txs_by_id else 0
        external_counterparty_isk_cents = 0
        external_counterparty_item_deltas: Dict[int, int] = {tid: 0 for tid in type_list}
        non_worker_fills_seen = 0
        for tx_id, rec in sorted(market_txs_by_id.items()):
            if tx_id <= int(since_market_tx_id):
                continue
            buyer_id = int(rec.get("buyer_id") or 0)
            seller_id = int(rec.get("seller_id") or 0)
            buyer_in_pool = buyer_id in char_set
            seller_in_pool = seller_id in char_set
            if buyer_in_pool == seller_in_pool:
                continue
            tid = int(rec.get("type_id") or 0)
            qty = max(0, int(rec.get("quantity") or 0))
            price_cents = _parse_isk_cents_json(rec.get("price"))
            gross_cents = qty * price_cents
            non_worker_fills_seen += 1
            if buyer_in_pool and not seller_in_pool:
                # Worker paid gross_cents out of pool to NPC/external seller and gained +qty items.
                external_counterparty_isk_cents -= gross_cents
                if tid in type_set:
                    external_counterparty_item_deltas[tid] = (
                        external_counterparty_item_deltas.get(tid, 0) + qty
                    )
            elif seller_in_pool and not buyer_in_pool:
                # Worker sold qty items to NPC/external buyer: gross_cents flowed into pool
                # (seller's TransactionTax debit is already accounted for in sales_taxes_paid_cents).
                external_counterparty_isk_cents += gross_cents
                if tid in type_set:
                    external_counterparty_item_deltas[tid] = (
                        external_counterparty_item_deltas.get(tid, 0) - qty
                    )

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
            "max_market_tx_id": max_market_tx_id,
            "fees_since_baseline": {
                "broker_fees_paid_cents": broker_fees_paid_cents,
                "sales_taxes_paid_cents": sales_taxes_paid_cents,
                "external_grants_cents": external_grants_cents,
                "external_counterparty_isk_cents": external_counterparty_isk_cents,
                "external_counterparty_item_deltas": {
                    str(k): v for k, v in external_counterparty_item_deltas.items() if v != 0
                },
                "non_worker_fills_seen": non_worker_fills_seen,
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
    ext_isk = (
        int(external_net_isk_cents)
        + int(post_fees.get("external_grants_cents", 0))
        + int(post_fees.get("external_counterparty_isk_cents", 0))
    )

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

    ext_items: Dict[int, int] = {}
    raw_npc_items = post_fees.get("external_counterparty_item_deltas") or {}
    if isinstance(raw_npc_items, dict):
        for k, v in raw_npc_items.items():
            ext_items[int(k)] = ext_items.get(int(k), 0) + int(v or 0)
    if external_item_deltas:
        for k, v in external_item_deltas.items():
            ext_items[int(k)] = ext_items.get(int(k), 0) + int(v or 0)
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
    churn_drop_line_intervals: Optional[Dict[str, Dict[str, Sequence[Tuple[int, int]]]]] = None,
    max_excerpts_per_kind: int = 20,
) -> Dict[str, Any]:
    """
    Scan eve-server logs, lifecycle.jsonl, and every worker's client logs/tracebacks
    for panics, deadlocks, lock-rank violations, UnimplementedRPC, tracebacks, and
    unexpected session drops among non-killed clients (or outside recorded churn intervals).
    """
    churn_set = set(churned_workers or ())
    intervals_by_worker = churn_drop_line_intervals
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
        wid_intervals = (
            intervals_by_worker.get(wid) if intervals_by_worker is not None else None
        )
        for lfile in log_files:
            try:
                lines = lfile.read_text(encoding="utf-8", errors="replace").splitlines()
            except OSError:
                continue
            file_intervals: List[Tuple[int, int]] = []
            if wid in churn_set:
                if intervals_by_worker is None:
                    file_intervals = [(0, len(lines))]
                elif isinstance(wid_intervals, dict):
                    raw_ivs = wid_intervals.get(str(lfile.resolve()), ())
                    file_intervals = [(int(s), int(e)) for s, e in raw_ivs]
            for idx, line in enumerate(lines, start=1):
                if CLIENT_TRACEBACK_RE.search(line):
                    _push("client_tracebacks", f"{wid}/{lfile.name}:{idx}: {line[:240]}")
                if CLIENT_EXCEPTION_RE.search(line):
                    _push("client_exceptions", f"{wid}/{lfile.name}:{idx}: {line[:240]}")
                in_churn_interval = any(start < idx <= end for start, end in file_intervals)
                if not in_churn_interval and CLIENT_UNEXPECTED_DROP_RE.search(line):
                    _push("unexpected_drops", f"{wid}/{lfile.name}:{idx}: {line[:240]}")

    total_errors = sum(len(v) for v in findings.values())
    return {
        "ok": total_errors == 0,
        "total_error_count": total_errors,
        "counts": {k: len(v) for k, v in findings.items()},
        "findings": findings,
    }


def _extract_guard_payload_from_rpc(resp: Any) -> Optional[Dict[str, Any]]:
    """Normalize a worker `get_guard_hits` RPC response into its inner guard payload dict."""
    if not isinstance(resp, dict) or not resp.get("ok", False):
        return None
    inner = resp.get("result")
    if isinstance(inner, dict) and inner:
        return dict(inner)
    return dict(resp)


def _extract_guard_counts_and_flags(payload: Dict[str, Any]) -> Dict[str, Any]:
    """Reconcile counts, summary dicts, hit list, and `client_guards_off` for one guard payload."""
    cum_sum = payload.get("cumulative_summary")
    if not isinstance(cum_sum, dict):
        cum_sum = {}
    grd_sum = payload.get("guard_summary")
    if not isinstance(grd_sum, dict):
        grd_sum = {}
    nested_summary = cum_sum or grd_sum

    off_candidates = [
        val
        for val in (
            payload.get("client_guards_off"),
            cum_sum.get("client_guards_off"),
            grd_sum.get("client_guards_off"),
        )
        if val is not None
    ]
    guards_off = bool(off_candidates) and all(bool(val) for val in off_candidates) and not payload.get("error")

    hits = payload.get("guard_hits")
    if isinstance(hits, list):
        summary = guard_registry.summarize_guard_hits(
            hits,
            client_guards_off=guards_off,
        )
    else:
        summary = {
            "client_guards_off": guards_off,
            "guard_hits_count": 0,
            "guard_hits_by_guard": {},
            "client_only_guard_hits": 0,
            "client_only_guard_hits_by_guard": {},
            "server_caused_guard_hits": 0,
        }

    def _reconcile_max(key: str) -> int:
        return max(
            int(summary.get(key, 0) or 0),
            int(payload.get(key, 0) or 0),
            int(cum_sum.get(key, 0) or 0),
            int(grd_sum.get(key, 0) or 0),
        )

    total_hits = _reconcile_max("guard_hits_count")
    server_hits = _reconcile_max("server_caused_guard_hits")
    client_only_hits = _reconcile_max("client_only_guard_hits")
    workaround_hits = _reconcile_max("harness_workaround_hits")

    sum_by_guard = dict(summary.get("guard_hits_by_guard") or {})
    nested_by_guard = dict(nested_summary.get("guard_hits_by_guard") or {})
    by_guard = (
        nested_by_guard
        if sum(int(v or 0) for v in nested_by_guard.values()) > sum(int(v or 0) for v in sum_by_guard.values())
        else sum_by_guard
    )

    sum_client_by_guard = dict(summary.get("client_only_guard_hits_by_guard") or {})
    nested_client_by_guard = dict(nested_summary.get("client_only_guard_hits_by_guard") or {})
    client_only_by_guard = (
        nested_client_by_guard
        if sum(int(v or 0) for v in nested_client_by_guard.values())
        > sum(int(v or 0) for v in sum_client_by_guard.values())
        else sum_client_by_guard
    )

    return {
        "client_guards_off": guards_off,
        "hits": hits if isinstance(hits, list) else None,
        "guard_hits_count": total_hits,
        "server_caused_guard_hits": server_hits,
        "client_only_guard_hits": client_only_hits,
        "harness_workaround_hits": workaround_hits,
        "guard_hits_by_guard": by_guard,
        "client_only_guard_hits_by_guard": client_only_by_guard,
    }


def merge_worker_guard_payloads(incarnations: Sequence[Dict[str, Any]]) -> Dict[str, Any]:
    """
    Merge `get_guard_hits` payloads across all incarnations of a worker (pre-churn
    snapshots captured immediately before `kill_abrupt` plus the final post-soak snapshot).

    - Sums `guard_hits_count`, `server_caused_guard_hits`, `client_only_guard_hits`,
      and `harness_workaround_hits` (mirroring totals into `guard_summary` and `cumulative_summary`).
    - Concatenates `guard_hits` lists in chronological order, tagging each entry with
      `"incarnation"` (when unset) without mutating caller dicts.
    - Logical-ANDs `client_guards_off` across all incarnations so any incarnation with
      guards enabled or a failed telemetry query fails closed.
    """
    if not incarnations:
        empty_summary: Dict[str, Any] = {
            "client_guards_off": False,
            "guard_hits_count": 0,
            "guard_hits_by_guard": {},
            "client_only_guard_hits": 0,
            "client_only_guard_hits_by_guard": {},
            "server_caused_guard_hits": 0,
            "harness_workaround_hits": 0,
        }
        return {
            "client_guards_off": False,
            "guard_hits": [],
            "guard_hits_count": 0,
            "server_caused_guard_hits": 0,
            "client_only_guard_hits": 0,
            "harness_workaround_hits": 0,
            "guard_summary": dict(empty_summary),
            "cumulative_summary": dict(empty_summary),
            "incarnation_count": 0,
        }

    merged_client_guards_off = True
    merged_hits: List[Any] = []
    total_hits = 0
    total_server_hits = 0
    total_client_only = 0
    total_workaround = 0
    by_guard: Dict[str, int] = {}
    client_only_by_guard: Dict[str, int] = {}
    errors: List[str] = []

    for inc_idx, payload in enumerate(incarnations):
        if not isinstance(payload, dict):
            merged_client_guards_off = False
            total_hits += 1
            total_server_hits += 1
            errors.append(f"incarnation {inc_idx}: invalid guard payload type {type(payload).__name__}")
            continue
        if payload.get("error"):
            errors.append(f"incarnation {inc_idx}: {payload.get('error')}")
        if isinstance(payload.get("errors"), list):
            errors.extend(str(e) for e in payload["errors"])

        info = _extract_guard_counts_and_flags(payload)
        merged_client_guards_off = merged_client_guards_off and bool(info["client_guards_off"])
        total_hits += int(info["guard_hits_count"])
        total_server_hits += int(info["server_caused_guard_hits"])
        total_client_only += int(info["client_only_guard_hits"])
        total_workaround += int(info["harness_workaround_hits"])

        for gid, cnt in info["guard_hits_by_guard"].items():
            by_guard[str(gid)] = by_guard.get(str(gid), 0) + int(cnt or 0)
        for gid, cnt in info["client_only_guard_hits_by_guard"].items():
            client_only_by_guard[str(gid)] = client_only_by_guard.get(str(gid), 0) + int(cnt or 0)

        inc_hits = info["hits"]
        if isinstance(inc_hits, list):
            for hit in inc_hits:
                if isinstance(hit, dict):
                    entry = dict(hit)
                    entry.setdefault("incarnation", inc_idx)
                    merged_hits.append(entry)
                else:
                    merged_hits.append(hit)

    ordered_by_guard = {gid: by_guard[gid] for gid in sorted(by_guard.keys())}
    ordered_client_only_by_guard = {
        gid: client_only_by_guard[gid] for gid in sorted(client_only_by_guard.keys())
    }
    merged_summary: Dict[str, Any] = {
        "client_guards_off": merged_client_guards_off,
        "guard_hits_count": total_hits,
        "guard_hits_by_guard": ordered_by_guard,
        "client_only_guard_hits": total_client_only,
        "client_only_guard_hits_by_guard": ordered_client_only_by_guard,
        "server_caused_guard_hits": total_server_hits,
        "harness_workaround_hits": total_workaround,
    }
    merged: Dict[str, Any] = {
        "client_guards_off": merged_client_guards_off,
        "guard_hits": merged_hits,
        "guard_hits_count": total_hits,
        "server_caused_guard_hits": total_server_hits,
        "client_only_guard_hits": total_client_only,
        "harness_workaround_hits": total_workaround,
        "guard_summary": dict(merged_summary),
        "cumulative_summary": dict(merged_summary),
        "incarnation_count": len(incarnations),
    }
    if errors:
        merged["errors"] = errors
    return merged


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
            # Reconcile cumulative counts from payload and nested_summary via max() so cumulative hits are never masked by partial lists.
            summary["guard_hits_count"] = max(
                int(summary.get("guard_hits_count", 0) or 0),
                int(payload.get("guard_hits_count", 0) or 0),
                int(nested_summary.get("guard_hits_count", 0) or 0),
            )
            summary["server_caused_guard_hits"] = max(
                int(summary.get("server_caused_guard_hits", 0) or 0),
                int(payload.get("server_caused_guard_hits", 0) or 0),
                int(nested_summary.get("server_caused_guard_hits", 0) or 0),
            )
            if (
                "client_only_guard_hits" in summary
                or "client_only_guard_hits" in payload
                or "client_only_guard_hits" in nested_summary
            ):
                summary["client_only_guard_hits"] = max(
                    int(summary.get("client_only_guard_hits", 0) or 0),
                    int(payload.get("client_only_guard_hits", 0) or 0),
                    int(nested_summary.get("client_only_guard_hits", 0) or 0),
                )
            if (
                "harness_workaround_hits" in summary
                or "harness_workaround_hits" in payload
                or "harness_workaround_hits" in nested_summary
            ):
                summary["harness_workaround_hits"] = max(
                    int(summary.get("harness_workaround_hits", 0) or 0),
                    int(payload.get("harness_workaround_hits", 0) or 0),
                    int(nested_summary.get("harness_workaround_hits", 0) or 0),
                )
        else:
            count = max(
                int(payload.get("guard_hits_count", 0) or 0),
                int(nested_summary.get("guard_hits_count", 0) or 0),
            )
            srv_count = max(
                int(payload.get("server_caused_guard_hits", 0) or 0),
                int(nested_summary.get("server_caused_guard_hits", 0) or 0),
            )
            summary = {
                "guard_hits_count": count,
                "server_caused_guard_hits": srv_count,
                "harness_workaround_hits": max(
                    int(payload.get("harness_workaround_hits", 0) or 0),
                    int(nested_summary.get("harness_workaround_hits", 0) or 0),
                ),
                "client_guards_off": bool(raw_off),
            }
            if "client_only_guard_hits" in payload or "client_only_guard_hits" in nested_summary:
                summary["client_only_guard_hits"] = max(
                    int(payload.get("client_only_guard_hits", 0) or 0),
                    int(nested_summary.get("client_only_guard_hits", 0) or 0),
                )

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

    def call(
        self,
        method: str,
        params: Optional[Dict[str, Any]] = None,
        timeout: float = DEFAULT_WORKER_RPC_TIMEOUT,
    ) -> Dict[str, Any]:
        assert_no_time_warp_action(method, params)
        try:
            inner = self.bridge.call(method, params or {}, timeout=timeout)
        except Exception as exc:
            return {"ok": False, "error": str(exc)}
        inner_dict: Dict[str, Any] = inner if isinstance(inner, dict) else {"value": inner}
        if method in ("execute_action", "act"):
            act_ok = bool(inner_dict.get("ok", True)) and bool(inner_dict.get("action_ok", True))
            if not act_ok:
                return {
                    "ok": False,
                    "error": str(inner_dict.get("error") or f"{method} failed"),
                    "result": inner_dict,
                }
        return {"ok": True, "result": inner_dict}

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
            if isinstance(pong, dict) and bool(pong.get("pong")):
                return _DefaultClientHandle(spec=spec, proc=proc, bridge=bridge, stdio_log=stdio_log)
        except Exception:
            pass
        time.sleep(0.5)
    handle = _DefaultClientHandle(spec=spec, proc=proc, bridge=bridge, stdio_log=stdio_log)
    handle.shutdown_graceful()
    raise RuntimeError(f"{spec.worker_id} timed out waiting for in-client RPC hook on {spec.rpc_port}")


def _default_seed_worker_items(
    ports: StressPortSet,
    specs: Sequence[WorkerSpec],
    *,
    type_id: int,
    quantity: int,
) -> Dict[int, Dict[str, Any]]:
    """
    Pre-soak item seeder using a dedicated [[admin_accounts]] GM connection via evomu_bridge
    and disconnecting before baseline conservation snapshotting. Worker accounts stay non-GM.
    """
    if int(quantity) <= 0:
        return {}
    bridge_dir = str(REPO_ROOT / "client-bridge")
    if bridge_dir not in sys.path:
        sys.path.insert(0, bridge_dir)
    import evomu_bridge  # type: ignore

    class _GmSeederLog:
        def info(self, _msg: str) -> None:
            pass

        def warn(self, _msg: str) -> None:
            pass

        def error(self, _msg: str) -> None:
            pass

    class _GmSeederSM:
        def __init__(self) -> None:
            self.services: Dict[str, Any] = {}
            self.logger = _GmSeederLog()

        def ScatterEvent(self, *_args: Any, **_kw: Any) -> None:
            pass

    gm_sm = _GmSeederSM()
    bridge_conn = evomu_bridge.install_service_manager_hook(
        gm_sm,
        host="127.0.0.1",
        port=int(ports.bridge_port),
    )
    results: Dict[int, Dict[str, Any]] = {}
    try:
        gm_sm.RemoteSvc("authentication").Login(STRESS_GM_USER, STRESS_GM_PASSWORD)
        chars = gm_sm.RemoteSvc("charUnboundMgr").GetCharactersToSelect() or []
        sel_cid = int(STRESS_GM_CHAR_ID)
        avail_ids: List[int] = []
        for ch in chars:
            cid_raw = ch.get("characterID") if isinstance(ch, dict) else getattr(ch, "characterID", None)
            if cid_raw is not None:
                avail_ids.append(int(cid_raw))
        if avail_ids and sel_cid not in avail_ids:
            sel_cid = avail_ids[0]
        gm_sm.RemoteSvc("charUnboundMgr").SelectCharacterID(sel_cid)
        slash_svc = gm_sm.RemoteSvc("slash")
        for spec in specs:
            cid = int(spec.character_id or 0)
            if cid <= 0:
                raise RuntimeError(f"Cannot GM-seed items for {spec.worker_id}: invalid character_id={cid}")
            res = slash_svc.SlashCmd(f"/createitem {cid} {int(type_id)} {int(quantity)}")
            item_id = int(res.get("itemID", 0) or 0) if isinstance(res, dict) else int(getattr(res, "itemID", 0) or 0)
            results[cid] = {"item_id": item_id, "type_id": int(type_id), "quantity": int(quantity)}
    finally:
        try:
            bridge_conn.close()
        except Exception:
            pass
    return results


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
    starter_isk: int = DEFAULT_STARTER_BALANCE_ISK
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
        item_seeder: Callable[..., Any] = _default_seed_worker_items,
        app_support_root: Optional[Path] = None,
        sleeper: Callable[[float], None] = time.sleep,
        monotonic_clock: Callable[[], float] = time.monotonic,
        order_modify_cooldown_sec: float = ORDER_MODIFY_COOLDOWN_SEC,
    ) -> None:
        validate_client_count(cfg.clients)
        validate_whole_isk_amount(cfg.starter_isk, "starter_isk")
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
        self._item_seeder = item_seeder
        self._app_support_root = app_support_root
        self._sleeper = sleeper
        self._clock = monotonic_clock
        self._order_modify_cooldown_sec = float(order_modify_cooldown_sec)

        self._lock = threading.Lock()
        self._workers: Dict[str, Any] = {}
        self._rpc_latencies_ms: List[float] = []
        self._rpc_errors: List[str] = []
        self._telemetry_samples: List[Dict[str, Any]] = []
        self._churned_workers: Set[str] = set()
        self._active_churn_workers: Set[str] = set()
        self._churn_drop_line_intervals: Dict[str, Dict[str, List[Tuple[int, int]]]] = {}
        self._pre_churn_guard_payloads: Dict[str, List[Dict[str, Any]]] = {}
        self._churn_events: List[Dict[str, Any]] = []
        self._dropped_non_killed: List[str] = []
        self._peer_grid_sightings = 0
        self._chat_member_observations: List[int] = []
        self._resting_orders: Dict[str, List[Dict[str, Any]]] = {}
        self._cooldown_probe_verified = False
        self._npc_spread_bounds: Optional[Tuple[float, float]] = None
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
        timeout: float = DEFAULT_WORKER_RPC_TIMEOUT,
    ) -> Dict[str, Any]:
        assert_no_time_warp_action(method, params)
        with self._lock:
            handle = self._workers.get(worker_id)
        if handle is None:
            raise RuntimeError(f"Worker {worker_id} handle missing")
        t0 = self._clock()
        resp = handle.call(method, params or {}, timeout=timeout)
        elapsed_ms = max(0.0, (self._clock() - t0) * 1000.0)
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
            active_churn = set(self._active_churn_workers)
        for wid, handle in items:
            if wid in active_churn:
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

    def _wait_warp_complete(
        self,
        wid: str,
        *,
        max_wait_s: float = 90.0,
        poll_interval_s: float = 0.5,
    ) -> None:
        """Poll `get_state` until `space.ego.mode != 3` (warp finished or no longer in space)."""
        deadline = self._clock() + float(max_wait_s)
        while True:
            state_resp = self._call_worker(wid, "get_state", {})
            state = state_resp.get("result") or state_resp.get("state") or {}
            space_state = state.get("space") if isinstance(state.get("space"), dict) else {}
            if space_state and not space_state.get("in_space", True):
                return
            ego = space_state.get("ego") if isinstance(space_state.get("ego"), dict) else {}
            if ego.get("mode") != 3:
                return
            if self._clock() >= deadline:
                raise RuntimeError(
                    f"{wid} timed out waiting for warp exit (space.ego.mode == 3 after {max_wait_s:.1f}s)"
                )
            self._sleeper(poll_interval_s)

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
        all_peer_ship_ids = {sid for sid in peer_ships.values() if sid > 0}

        def _select_warp_target(nearby_entries: Iterable[Any]) -> Optional[Dict[str, Any]]:
            candidates: List[Tuple[int, float, Dict[str, Any]]] = []
            for entry in nearby_entries:
                if not isinstance(entry, dict):
                    continue
                item_id = int(entry.get("item_id") or 0)
                dist_m = float(entry.get("distance_m") or 0.0)
                if item_id <= 0 or item_id == JITA_STATION_ID or item_id in all_peer_ship_ids:
                    continue
                if dist_m < MIN_WARP_DISTANCE_M:
                    continue
                group_id = int(entry.get("group_id") or 0)
                cat_id = int(entry.get("category_id") or 0)
                # Prefer stargates (group 10), then celestials/stations/structures (cat 2, 3, 65).
                prio = 0 if group_id == 10 else (1 if cat_id in (2, 3, 65) else 2)
                candidates.append((prio, dist_m, entry))
            if not candidates:
                return None
            candidates.sort(key=lambda item: (item[0], item[1]))
            return candidates[0][2]

        def _maneuver_one(wid: str, idx: int) -> None:
            state_resp = self._call_worker(wid, "get_state", {})
            state = state_resp.get("result") or state_resp.get("state") or {}
            space_state = state.get("space") if isinstance(state.get("space"), dict) else {}
            target_peer_ids = [sid for peer_w, sid in peer_ships.items() if peer_w != wid and sid > 0]
            nearby = (
                space_state.get("nearby_balls")
                or space_state.get("ballpark_item_ids")
                or state.get("nearby_balls")
                or state.get("ballpark_item_ids")
                or []
            )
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
                action["distance"] = 2500.0
            self._call_worker(wid, "execute_action", {"action": action})
            if idx % 2 == 0:
                warp_target = _select_warp_target(nearby)
                if warp_target is not None:
                    self._call_worker(
                        wid,
                        "execute_action",
                        {
                            "action": {
                                "type": "warp_to",
                                "target": str(warp_target.get("name") or warp_target["item_id"]),
                                "item_id": int(warp_target["item_id"]),
                            }
                        },
                    )
                else:
                    self._call_worker(
                        wid,
                        "execute_action",
                        {
                            "action": {
                                "type": "warp_to",
                                "target": "Perimeter",
                            }
                        },
                    )
                # Wait for outbound warp exit, then return-warp to Jita 4-4 before dock's 38s tasklet cap.
                self._wait_warp_complete(wid)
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
                self._wait_warp_complete(wid)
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

    def _compute_worker_market_prices(self, idx: int, round_idx: int) -> Tuple[float, float, float]:
        bounds = self._npc_spread_bounds
        if bounds is not None:
            npc_bid, npc_ask = bounds
            spread = npc_ask - npc_bid
            if spread >= 0.06:
                sell_p = round_to_4_sig_figs(npc_bid + spread * min(0.85, 0.55 + 0.05 * (idx % 6)))
                buy_p = round_to_4_sig_figs(npc_bid + spread * min(0.80, 0.25 + 0.12 * (idx % 6)))
                mod_p = round_to_4_sig_figs(npc_bid + spread * (0.40 + 0.05 * (round_idx % 6)))
                if npc_bid < sell_p < npc_ask and npc_bid < buy_p < npc_ask and npc_bid < mod_p < npc_ask:
                    return sell_p, buy_p, mod_p
        return (
            round_to_4_sig_figs(12.0 + float(idx % 6)),
            round_to_4_sig_figs(11.0 + float(idx % 6)),
            round_to_4_sig_figs(13.0 + float(round_idx % 5)),
        )

    def _run_economy_phase(
        self,
        active_ids: Sequence[str],
        specs_by_id: Dict[str, WorkerSpec],
        round_idx: int,
    ) -> None:
        tid = self.cfg.shared_type_id
        book_bid: Optional[float] = None
        book_ask: Optional[float] = None
        if active_ids:
            try:
                book_resp = self._call_worker(
                    active_ids[0],
                    "stress_market_order",
                    {"op": "book", "type_id": tid, "station_id": JITA_STATION_ID},
                )
                book = book_resp.get("result") or {}
                lo_bid = book.get("highest_bid")
                hi_ask = book.get("lowest_ask")
                if lo_bid is not None:
                    book_bid = float(lo_bid)
                if hi_ask is not None:
                    book_ask = float(hi_ask)
                if self._npc_spread_bounds is None and book_bid is not None and book_ask is not None and book_ask > book_bid:
                    self._npc_spread_bounds = (book_bid, book_ask)
            except Exception:
                pass

        comp_prices = [self._compute_worker_market_prices(i, round_idx) for i in range(max(1, len(active_ids)))]
        min_comp_sell = min(p[0] for p in comp_prices)
        max_comp_buy = max(p[1] for p in comp_prices)
        npc_bid = self._npc_spread_bounds[0] if self._npc_spread_bounds is not None else None
        npc_ask = self._npc_spread_bounds[1] if self._npc_spread_bounds is not None else None

        ask_candidates = [p for p in (book_ask, min_comp_sell, npc_ask) if p is not None and p > 0.0]
        ask_cap = min(ask_candidates) if ask_candidates else 10.0
        if npc_bid is not None and ask_cap > npc_bid + 0.04:
            safe_buy = round_to_4_sig_figs(npc_bid + (ask_cap - npc_bid) * 0.25)
        else:
            safe_buy = round_to_4_sig_figs(max(0.01, ask_cap * 0.8))
        if safe_buy >= ask_cap:
            safe_buy = round_to_4_sig_figs(max(0.01, ask_cap * 0.75))

        bid_candidates = [p for p in (book_bid, max_comp_buy, npc_bid) if p is not None and p > 0.0]
        bid_floor = max(bid_candidates) if bid_candidates else 10.0
        if npc_ask is not None and npc_ask > bid_floor + 0.04:
            safe_sell = round_to_4_sig_figs(bid_floor + (npc_ask - bid_floor) * 0.6)
        else:
            safe_sell = round_to_4_sig_figs(bid_floor + max(1.0, bid_floor * 0.25))
        if safe_sell <= bid_floor:
            safe_sell = round_to_4_sig_figs(bid_floor + max(1.0, bid_floor * 0.25))

        def _record_resting_order(
            wid: str,
            placed_res: Dict[str, Any],
            *,
            is_bid: bool,
            non_crossing: bool,
            now_mono: float,
        ) -> bool:
            # Immediately-filled orders return counterparty orderID + filledImmediately=True; never track them as resting.
            placed_oid = int(placed_res.get("order_id", 0) or 0)
            if (
                placed_oid > 0
                and not placed_res.get("skipped")
                and not placed_res.get("filled_immediately")
            ):
                with self._lock:
                    self._resting_orders.setdefault(wid, []).append(
                        {
                            "order_id": placed_oid,
                            "type_id": tid,
                            "bid": is_bid,
                            "non_crossing": non_crossing,
                            "created_mono": now_mono,
                            "last_modified_mono": now_mono,
                        }
                    )
                return True
            return False

        # Competing buy / sell / cooldown-safe modify / cancel waves across workers on shared type_id.
        def _market_worker(idx: int, wid: str) -> None:
            sell_price, buy_price, mod_price = self._compute_worker_market_prices(idx, round_idx)
            now_mono = self._clock()
            if idx % 2 == 0:
                placed = self._call_worker(
                    wid,
                    "stress_market_order",
                    {"op": "sell", "type_id": tid, "price": sell_price, "quantity": 10, "station_id": JITA_STATION_ID},
                )
                is_bid = False
            else:
                placed = self._call_worker(
                    wid,
                    "stress_market_order",
                    {"op": "buy", "type_id": tid, "price": buy_price, "quantity": 5, "station_id": JITA_STATION_ID},
                )
                is_bid = True
            _record_resting_order(
                wid,
                placed.get("result") or {},
                is_bid=is_bid,
                non_crossing=False,
                now_mono=now_mono,
            )

            # Ensure at least one guaranteed non-crossing resting order per worker/round for cooldown & aging probes.
            nc_is_bid = idx % 2 != 0
            if not nc_is_bid:
                nc_resp = self._call_worker(
                    wid,
                    "stress_market_order",
                    {"op": "sell", "type_id": tid, "price": safe_sell, "quantity": 5, "station_id": JITA_STATION_ID},
                )
                nc_res = nc_resp.get("result") or {}
                if nc_res.get("skipped") == "no_hangar_stock" or nc_res.get("filled_immediately"):
                    nc_is_bid = True
                    nc_resp = self._call_worker(
                        wid,
                        "stress_market_order",
                        {"op": "buy", "type_id": tid, "price": safe_buy, "quantity": 5, "station_id": JITA_STATION_ID},
                    )
                    nc_res = nc_resp.get("result") or {}
            else:
                nc_resp = self._call_worker(
                    wid,
                    "stress_market_order",
                    {"op": "buy", "type_id": tid, "price": safe_buy, "quantity": 5, "station_id": JITA_STATION_ID},
                )
                nc_res = nc_resp.get("result") or {}
            _record_resting_order(
                wid,
                nc_res,
                is_bid=nc_is_bid,
                non_crossing=True,
                now_mono=self._clock(),
            )

            # Respect server's 300s OrderModificationCooldown: only modify orders aged >= 300s,
            # and verify an expected OrderModificationCooldown probe once against a live resting order.
            aged_order: Optional[Dict[str, Any]] = None
            probe_candidates: List[int] = []
            with self._lock:
                worker_orders = list(self._resting_orders.get(wid, []))
                for o in worker_orders:
                    if (now_mono - float(o["last_modified_mono"])) >= self._order_modify_cooldown_sec:
                        aged_order = o
                        break
                if aged_order is None and not self._cooldown_probe_verified and worker_orders:
                    ordered = sorted(
                        worker_orders,
                        key=lambda o: (0 if o.get("non_crossing") else 1, float(o["created_mono"])),
                    )
                    probe_candidates = [int(o["order_id"]) for o in ordered]

            if aged_order is not None:
                aged_mod_price = (
                    round_to_4_sig_figs(safe_buy + 0.01)
                    if (aged_order.get("bid") and (safe_buy + 0.01) < ask_cap)
                    else (safe_buy if aged_order.get("bid") else round_to_4_sig_figs(safe_sell + 0.01))
                )
                mod_resp = self._call_worker(
                    wid,
                    "stress_market_order",
                    {
                        "op": "modify",
                        "order_id": int(aged_order["order_id"]),
                        "type_id": tid,
                        "price": aged_mod_price,
                        "station_id": JITA_STATION_ID,
                    },
                )
                mod_res = mod_resp.get("result") or {}
                with self._lock:
                    if mod_res.get("skipped") in ("order_not_open", "no_open_order") or mod_res.get("skipped"):
                        self._resting_orders[wid] = [
                            o for o in self._resting_orders.get(wid, []) if o["order_id"] != aged_order["order_id"]
                        ]
                    else:
                        aged_order["last_modified_mono"] = self._clock()
            else:
                for probe_oid in probe_candidates:
                    with self._lock:
                        if self._cooldown_probe_verified:
                            break
                    mod_resp = self._call_worker(
                        wid,
                        "stress_market_order",
                        {
                            "op": "modify",
                            "order_id": probe_oid,
                            "type_id": tid,
                            "price": mod_price,
                            "station_id": JITA_STATION_ID,
                            "expect_cooldown": True,
                        },
                    )
                    mod_res = mod_resp.get("result") or {}
                    if mod_res.get("skipped") == "order_not_open" or mod_res.get("skipped") == "no_open_order":
                        with self._lock:
                            self._resting_orders[wid] = [
                                o for o in self._resting_orders.get(wid, []) if o["order_id"] != probe_oid
                            ]
                        continue
                    if mod_res.get("cooldown_enforced") is True:
                        with self._lock:
                            self._cooldown_probe_verified = True
                        break

            cancel_oids: List[int] = []
            with self._lock:
                worker_orders = self._resting_orders.get(wid, [])
                if len(worker_orders) > 1:
                    keep_oid = (
                        int(aged_order["order_id"])
                        if aged_order is not None
                        else int(
                            next(
                                (o["order_id"] for o in worker_orders if o.get("non_crossing")),
                                worker_orders[0]["order_id"],
                            )
                        )
                    )
                    for cand in reversed(worker_orders):
                        if int(cand["order_id"]) != keep_oid:
                            cancel_oids.append(int(cand["order_id"]))
            for cancel_oid in cancel_oids:
                self._call_worker(
                    wid,
                    "stress_market_order",
                    {"op": "cancel", "order_id": cancel_oid, "type_id": tid},
                )
                with self._lock:
                    self._resting_orders[wid] = [
                        o for o in self._resting_orders.get(wid, []) if o["order_id"] != cancel_oid
                    ]

        with ThreadPoolExecutor(max_workers=len(active_ids)) as pool:
            futs = [pool.submit(_market_worker, idx, wid) for idx, wid in enumerate(active_ids)]
            for fut in as_completed(futs):
                fut.result()

        # Concurrent wallet GiveCash rotation + partial-stack station item trade pair.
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
                        "quantity": 10,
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
        # Undock -> Pre-warp Perimeter gate -> Jump Jita->Perimeter -> Jump Perimeter->Jita -> Warp Jita 4-4 -> Dock.
        def _jump_cycle(wid: str) -> None:
            self._call_worker(wid, "execute_action", {"action": {"type": "undock"}})
            state_resp = self._call_worker(wid, "get_state", {})
            state = state_resp.get("result") or state_resp.get("state") or {}
            space_state = state.get("space") if isinstance(state.get("space"), dict) else {}
            nearby = (
                space_state.get("nearby_balls")
                or state.get("nearby_balls")
                or []
            )
            perimeter_gate: Optional[Dict[str, Any]] = None
            for entry in nearby:
                if not isinstance(entry, dict):
                    continue
                if int(entry.get("group_id") or 0) != 10:
                    continue
                if "perimeter" in str(entry.get("name") or "").lower():
                    perimeter_gate = entry
                    break
            if perimeter_gate is not None:
                raw_dist = perimeter_gate.get("distance_m")
                if raw_dist is None or float(raw_dist) >= MIN_WARP_DISTANCE_M:
                    warp_act: Dict[str, Any] = {
                        "type": "warp_to",
                        "target": str(perimeter_gate.get("name") or "Perimeter"),
                    }
                    gate_iid = int(perimeter_gate.get("item_id") or 0)
                    if gate_iid > 0:
                        warp_act["item_id"] = gate_iid
                    self._call_worker(wid, "execute_action", {"action": warp_act})
                    self._wait_warp_complete(wid)
            else:
                self._call_worker(
                    wid,
                    "execute_action",
                    {
                        "action": {
                            "type": "warp_to",
                            "target": "Perimeter",
                        }
                    },
                )
                self._wait_warp_complete(wid)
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
            self._wait_warp_complete(wid)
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
            self._wait_warp_complete(wid)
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
            self._wait_warp_complete(wid)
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

    def _snapshot_worker_log_line_counts(self, spec: WorkerSpec) -> Dict[str, int]:
        wdir = spec.logs_dir
        counts: Dict[str, int] = {}
        if not wdir.exists():
            return counts
        for lfile in sorted(
            p for p in wdir.rglob("*") if p.is_file() and p.suffix.lower() in (".log", ".txt")
        ):
            try:
                counts[str(lfile.resolve())] = len(
                    lfile.read_text(encoding="utf-8", errors="replace").splitlines()
                )
            except OSError:
                continue
        return counts

    def _append_churn_log_intervals(
        self,
        wid: str,
        pre_counts: Dict[str, int],
        post_counts: Dict[str, int],
    ) -> None:
        all_files = sorted(set(pre_counts.keys()) | set(post_counts.keys()))
        with self._lock:
            wid_map = self._churn_drop_line_intervals.setdefault(wid, {})
            for fpath in all_files:
                start_excl = int(pre_counts.get(fpath, 0))
                end_incl = int(post_counts.get(fpath, start_excl))
                if end_incl > start_excl:
                    wid_map.setdefault(fpath, []).append((start_excl, end_incl))

    def _run_churn_disconnect_and_reconnect(
        self,
        target_spec: WorkerSpec,
        ports: StressPortSet,
    ) -> None:
        wid = target_spec.worker_id
        pre_kill_counts = self._snapshot_worker_log_line_counts(target_spec)
        with self._lock:
            self._churned_workers.add(wid)
            self._active_churn_workers.add(wid)
            old_handle = self._workers.get(wid)

        t_kill = self._clock()
        try:
            if old_handle is not None:
                is_alive_fn = getattr(old_handle, "is_alive", None)
                old_alive = bool(is_alive_fn()) if callable(is_alive_fn) else True
                if old_alive:
                    try:
                        g_res = old_handle.call("get_guard_hits", {}, timeout=3.0)
                        pre_payload = _extract_guard_payload_from_rpc(g_res)
                        if pre_payload is None:
                            pre_payload = {
                                "client_guards_off": False,
                                "guard_hits_count": 1,
                                "server_caused_guard_hits": 1,
                                "error": f"pre-churn get_guard_hits non-ok: {g_res!r}",
                            }
                    except Exception as exc:
                        pre_payload = {
                            "client_guards_off": False,
                            "guard_hits_count": 1,
                            "server_caused_guard_hits": 1,
                            "error": f"pre-churn get_guard_hits failed: {exc}",
                        }
                else:
                    pre_payload = {
                        "client_guards_off": False,
                        "guard_hits_count": 1,
                        "server_caused_guard_hits": 1,
                        "error": "pre-churn worker not alive before kill_abrupt",
                    }
                with self._lock:
                    self._pre_churn_guard_payloads.setdefault(wid, []).append(pre_payload)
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

            boot_resp = self._call_worker(
                wid,
                "bootstrap_session",
                {"user": target_spec.username, "defer_char_select": False},
                timeout=self.cfg.client_wait_sec,
            )
            boot_res = boot_resp.get("result") or {}
            info = self._call_worker(wid, "stress_session_info", {}).get("result") or {}
            cid = int(info.get("char_id") or boot_res.get("char_id") or 0)
            if cid <= 0:
                raise RuntimeError(
                    f"{wid} failed character selection on churn reconnect (resolved char_id={cid})"
                )
            target_spec.character_id = cid
            post_reconnect_counts = self._snapshot_worker_log_line_counts(target_spec)
            self._append_churn_log_intervals(wid, pre_kill_counts, post_reconnect_counts)
        finally:
            # Always clear active churn exemption once reconnect finishes or aborts so
            # subsequent unexpected drops of this worker are never hidden.
            with self._lock:
                self._active_churn_workers.discard(wid)

        with self._lock:
            self._phase_counts["churn_reconnect"] += 1
            self._churn_events.append(
                {
                    "worker_id": wid,
                    "reconnect_elapsed_sec": round(max(0.0, self._clock() - t_kill), 3),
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

            # Pre-soak login bootstrap (defer_char_select=False) & dedicated GM item seeding BEFORE pre_snapshot.
            for spec in specs:
                boot_resp = self._call_worker(
                    spec.worker_id,
                    "bootstrap_session",
                    {"user": spec.username, "defer_char_select": False},
                    timeout=self.cfg.client_wait_sec,
                )
                boot_res = boot_resp.get("result") or {}
                info = self._call_worker(spec.worker_id, "stress_session_info", {}).get("result") or {}
                cid = int(info.get("char_id") or boot_res.get("char_id") or 0)
                if cid <= 0:
                    raise RuntimeError(
                        f"{spec.worker_id} failed character selection after bootstrap_session (resolved char_id={cid})"
                    )
                spec.character_id = cid

            if self.cfg.starter_item_qty > 0:
                self._item_seeder(
                    ports,
                    specs,
                    type_id=self.cfg.shared_type_id,
                    quantity=self.cfg.starter_item_qty,
                )

            # Capture baseline snapshots (RPC + SQLite journal/transaction watermarks).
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
                        sample = self._sample_telemetry(server)
                        with self._lock:
                            if isinstance(ops, dict):
                                all_ops_snapshots.append(ops)
                            self._telemetry_samples.append(sample)
                        self._check_non_killed_liveness()
                    except Exception:
                        pass
                    stop_sampler.wait(self.cfg.poll_interval_sec)

            sampler_thread = threading.Thread(target=_telemetry_loop, daemon=True)
            sampler_thread.start()

            # Soak workload loop (zero _advance_clock).
            soak_deadline = self._clock() + self.cfg.duration_sec
            next_churn_at = (
                self._clock() + self.cfg.churn_interval_sec
                if self.cfg.churn_interval_sec > 0.0
                else float("inf")
            )
            round_idx = 0
            churn_cursor = 0
            while self._clock() < soak_deadline:
                round_idx += 1
                active_ids = [s.worker_id for s in specs]
                self._run_space_grid_phase(active_ids, specs_by_id)
                self._check_non_killed_liveness()
                if self._clock() >= soak_deadline and round_idx >= 1:
                    break

                self._run_economy_phase(active_ids, specs_by_id, round_idx)
                self._run_comms_fleet_mail_phase(active_ids, specs_by_id, round_idx)
                self._run_mass_transitions_phase(active_ids)

                if self._clock() >= next_churn_at and len(specs) >= 2:
                    churn_spec = specs[churn_cursor % len(specs)]
                    churn_cursor += 1
                    self._run_churn_disconnect_and_reconnect(churn_spec, ports)
                    next_churn_at = self._clock() + self.cfg.churn_interval_sec

                self._check_non_killed_liveness()

            # Ensure at least one churn cycle exercised during soak if churn_interval_sec > 0 and elapsed hasn't fired yet
            # (only when duration allowed churn or explicit short tests). We do not force past soak if disabled.
            stop_sampler.set()
            if sampler_thread is not None:
                sampler_thread.join(timeout=5.0)

            # Final ops + post-soak client snapshots + guard hits.
            final_ops = server.fetch_ops(timeout=2.0)
            final_sample = self._sample_telemetry(server)
            with self._lock:
                if isinstance(final_ops, dict):
                    all_ops_snapshots.append(final_ops)
                self._telemetry_samples.append(final_sample)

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
                    final_guard_payload = _extract_guard_payload_from_rpc(g_res)
                    if final_guard_payload is None:
                        final_guard_payload = {
                            "client_guards_off": False,
                            "guard_hits_count": 1,
                            "server_caused_guard_hits": 1,
                            "error": f"post-soak get_guard_hits non-ok: {g_res!r}",
                        }
                except Exception as exc:
                    final_guard_payload = {
                        "client_guards_off": False,
                        "guard_hits_count": 1,
                        "server_caused_guard_hits": 1,
                        "error": str(exc),
                    }
                with self._lock:
                    pre_churn_payloads = list(self._pre_churn_guard_payloads.get(spec.worker_id, []))
                guard_payloads[spec.worker_id] = merge_worker_guard_payloads(
                    [*pre_churn_payloads, final_guard_payload]
                )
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
                since_tx_id = int((pre_sqlite_snapshot or {}).get("max_market_tx_id", 0))
                post_sqlite_snapshot = read_sqlite_conservation_snapshot(
                    world_db_path,
                    char_ids,
                    [self.cfg.shared_type_id],
                    since_seq_idx=since_seq,
                    since_market_tx_id=since_tx_id,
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

        with self._lock:
            pre_churn_map = {k: list(v) for k, v in self._pre_churn_guard_payloads.items()}
        if pre_churn_map and (not guard_payloads or len(guard_payloads) < len(specs)):
            for spec in specs:
                if spec.worker_id not in guard_payloads:
                    guard_payloads[spec.worker_id] = merge_worker_guard_payloads(
                        [
                            *pre_churn_map.get(spec.worker_id, []),
                            {
                                "client_guards_off": False,
                                "guard_hits_count": 1,
                                "server_caused_guard_hits": 1,
                                "error": "post-soak get_guard_hits not collected before abort",
                            },
                        ]
                    )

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
            churn_drop_line_intervals=self._churn_drop_line_intervals,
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
    parser.add_argument("--starter-isk", type=int, default=DEFAULT_STARTER_BALANCE_ISK)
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
    try:
        starter_isk_whole = validate_whole_isk_amount(ns.starter_isk, "--starter-isk")
    except ValueError as exc:
        parser.error(str(exc))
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
        starter_isk=starter_isk_whole,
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
