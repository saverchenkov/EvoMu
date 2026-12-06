#!/usr/bin/env python3
"""Unit tests for the in-client RPC flight recorder buffer and step slice cap.

Covers:
  1. Backing ring buffer (`_FLIGHT_RECORDER`) and step slice cap (`_MAX_STEP_MACHO_CALLS`)
     constants satisfy the retention invariant (`MAX_LEN >= TRIM_TO >= MAX_STEP_MACHO_CALLS >= 500`).
  2. Real `_execute_action` (`select_character`) with an 85-call and a 250-call hangar login
     RPC burst (even after prior boot RPCs exceed the legacy 150/120 ring-buffer limit)
     retains the initial `charUnboundMgr.SelectCharacterID` call in
     `flight_recorder["macho_calls"]` and satisfies `playtester.evaluate_scenario_checks`.
  3. Oversized RPC bursts above `_MAX_STEP_MACHO_CALLS` and `_FLIGHT_RECORDER_MAX_LEN` remain
     cleanly bounded across `_record_flight`, `_execute_action`, `bootstrap_session`, and
     `get_flight_recorder` so IPC JSON payloads never grow unbounded.
  4. Strict Stackless Python 2.7 AST syntax compatibility of `evomu_playtester_hook.py`.
"""

from __future__ import annotations

import ast
import builtins
import importlib.util
from pathlib import Path
import sys
import types
import unittest
from unittest import mock

HARNESS_DIR = Path(__file__).resolve().parent
if str(HARNESS_DIR) not in sys.path:
    sys.path.insert(0, str(HARNESS_DIR))

import playtester  # noqa: E402


_CACHED_IN_CLIENT = None


def _load_inclient_module(filename: str, mod_name: str, extra_modules=None):
    """Load a Stackless Py2.7 in-client module under host Python 3.9+ with stubs."""
    path = HARNESS_DIR / filename
    injected = {"__builtin__": builtins}
    if extra_modules:
        injected.update(extra_modules)

    prev_modules = {}
    for k, v in injected.items():
        prev_modules[k] = sys.modules.get(k)
        sys.modules[k] = v
    try:
        spec = importlib.util.spec_from_file_location(mod_name, str(path))
        assert spec is not None and spec.loader is not None
        mod = importlib.util.module_from_spec(spec)
        mod.__dict__.setdefault("unicode", type("_Py2UnicodeStub", (), {}))
        mod.__dict__.setdefault("basestring", str)
        spec.loader.exec_module(mod)
        return mod
    finally:
        for k, old in prev_modules.items():
            if old is None:
                sys.modules.pop(k, None)
            else:
                sys.modules[k] = old


def _load_helpers_and_hook():
    global _CACHED_IN_CLIENT
    if _CACHED_IN_CLIENT is None:
        helpers = _load_inclient_module("evomu_inclient_helpers.py", "_test_helpers_flight_cap")
        hook = _load_inclient_module(
            "evomu_playtester_hook.py",
            "_test_hook_flight_cap",
            extra_modules={"evomu_inclient_helpers": helpers},
        )
        _CACHED_IN_CLIENT = (helpers, hook)
    return _CACHED_IN_CLIENT


class TestLaunchLoginFlightCap(unittest.TestCase):
    """Verify launch_login hangar bursts preserve SelectCharacterID while bounding payloads."""

    def setUp(self):
        self.helpers, self.hook = _load_helpers_and_hook()
        self._orig_flight_recorder = list(self.hook._FLIGHT_RECORDER)
        self._orig_flight_seq = self.hook._FLIGHT_SEQ
        self._orig_consumed_err = self.hook._CONSUMED_FLIGHT_ERR_SEQ
        self._orig_last_obs = self.hook._LAST_OBSERVED_SEQ
        self._orig_last_snap = self.hook._LAST_SNAPSHOT
        self._orig_last_snap_sm = self.hook._LAST_SNAPSHOT_SM
        self._orig_last_snap_ts = self.hook._LAST_SNAPSHOT_TS
        self.hook._FLIGHT_RECORDER = []
        self.hook._FLIGHT_SEQ = 0
        self.hook._CONSUMED_FLIGHT_ERR_SEQ = 0
        self.hook._LAST_OBSERVED_SEQ = 0
        self.hook._LAST_SNAPSHOT = None
        self.hook._LAST_SNAPSHOT_SM = None
        self.hook._LAST_SNAPSHOT_TS = 0.0

    def tearDown(self):
        self.hook._FLIGHT_RECORDER = self._orig_flight_recorder
        self.hook._FLIGHT_SEQ = self._orig_flight_seq
        self.hook._CONSUMED_FLIGHT_ERR_SEQ = self._orig_consumed_err
        self.hook._LAST_OBSERVED_SEQ = self._orig_last_obs
        self.hook._LAST_SNAPSHOT = self._orig_last_snap
        self.hook._LAST_SNAPSHOT_SM = self._orig_last_snap_sm
        self.hook._LAST_SNAPSHOT_TS = self._orig_last_snap_ts

    def _run_select_character_burst(self, burst_count: int, prior_boot_calls: int = 0):
        hook = self.hook
        for idx in range(prior_boot_calls):
            hook._record_flight(
                "macho",
                "charUnboundMgr" if idx == 0 else "bootSvc",
                "GetCharacterSelectionData" if idx == 0 else ("BootCall_%d" % idx),
                "()",
                "OK",
                1.0,
            )

        fake_session = types.SimpleNamespace(
            charid=None,
            stationid=None,
            structureid=None,
            solarsystemid=None,
            solarsystemid2=None,
            mutating=0,
            changing=None,
        )

        class _FakeSlot:
            charID = 90000001

        class _FakeCharselLayer:
            ready = True
            slotsByCharID = {90000001: _FakeSlot()}

            def EnterGameWithCharacter(self, _slot):
                fake_session.charid = 90000001
                fake_session.stationid = 60003760
                hook._record_flight(
                    "macho",
                    "charUnboundMgr",
                    "SelectCharacterID",
                    "(90000001,)",
                    "OK",
                    4.2,
                )
                for idx in range(1, burst_count):
                    hook._record_flight(
                        "macho",
                        "hangarBootSvc",
                        "PostLoginRpc_%d" % idx,
                        "()",
                        "OK",
                        1.5,
                    )

        fake_uicore = types.SimpleNamespace(
            layer=types.SimpleNamespace(charsel=_FakeCharselLayer())
        )
        pre_snap = {
            "active_view": "charsel",
            "session": {"charid": None, "stationid": None},
            "open_windows": [],
            "modals": [],
        }
        post_snap = {
            "active_view": "hangar",
            "session": {"charid": 90000001, "stationid": 60003760, "shipid": 100000001},
            "open_windows": [],
            "modals": [],
            "ship_state": {"ship_id": 100000001, "type_id": 587},
        }
        snaps = [pre_snap, post_snap]

        def _fake_snapshot(_sm):
            return dict(snaps.pop(0) if snaps else post_snap)

        fake_sm = types.SimpleNamespace(services={})
        prev_has_sess = hasattr(builtins, "session")
        prev_sess = getattr(builtins, "session", None)
        setattr(builtins, "session", fake_session)
        try:
            with mock.patch.object(hook, "_install_flight_recorder_hooks"), \
                 mock.patch.object(hook, "_install_warp_telemetry"), \
                 mock.patch.object(hook, "_get_state_snapshot", side_effect=_fake_snapshot), \
                 mock.patch.object(hook, "_get_uicore", return_value=fake_uicore), \
                 mock.patch.object(
                     hook,
                     "_inspect_charsel_state",
                     return_value={
                         "active": True,
                         "characters": [{"character_id": 90000001, "name": "Demo Pilot"}],
                         "names": ["Demo Pilot"],
                     },
                 ), \
                 mock.patch.object(hook, "_settle_after_action", return_value=0), \
                 mock.patch.object(hook.H, "_ensure_view"), \
                 mock.patch.object(hook.H, "_sync_quasar_gateway"), \
                 mock.patch.object(hook.H, "_sleep_ms"):
                res = hook._execute_action(
                    fake_sm,
                    {
                        "type": "select_character",
                        "target": "90000001",
                        "character_id": 90000001,
                        "reuse_pre_state": False,
                    },
                )
        finally:
            if prev_has_sess:
                setattr(builtins, "session", prev_sess)
            else:
                delattr(builtins, "session")
        return pre_snap, post_snap, res

    def test_constants_satisfy_ring_buffer_and_step_cap_invariants(self):
        hook = self.hook
        self.assertGreaterEqual(hook._MAX_STEP_MACHO_CALLS, 500)
        self.assertGreaterEqual(hook._FLIGHT_RECORDER_TRIM_TO, hook._MAX_STEP_MACHO_CALLS)
        self.assertGreaterEqual(hook._FLIGHT_RECORDER_MAX_LEN, hook._FLIGHT_RECORDER_TRIM_TO)

    def test_select_character_85_and_250_rpc_bursts_retain_select_character_id(self):
        for prior_boot, burst_len in ((15, 85), (120, 250)):
            with self.subTest(prior_boot=prior_boot, burst_len=burst_len):
                self.hook._FLIGHT_RECORDER = []
                self.hook._FLIGHT_SEQ = 0
                self.hook._CONSUMED_FLIGHT_ERR_SEQ = 0
                pre_snap, post_snap, res = self._run_select_character_burst(
                    burst_count=burst_len,
                    prior_boot_calls=prior_boot,
                )
                self.assertTrue(res["action_ok"], res)
                macho_calls = res["flight_recorder"]["macho_calls"]
                self.assertEqual(len(macho_calls), burst_len)
                self.assertEqual(macho_calls[0]["service"], "charUnboundMgr")
                self.assertEqual(macho_calls[0]["method"], "SelectCharacterID")
                self.assertEqual(macho_calls[-1]["method"], "PostLoginRpc_%d" % (burst_len - 1))

                ok, fail_chk, fail_msg = playtester.evaluate_scenario_checks(
                    {
                        "rpc_sent": ["charUnboundMgr.SelectCharacterID"],
                        "expect_session_field": "charid==90000001",
                        "no_error_reply": True,
                    },
                    pre_snap,
                    post_snap,
                    res,
                )
                self.assertTrue(ok, f"launch_login SelectCharacterID check failed: {fail_chk}: {fail_msg}")

    def test_oversized_step_burst_and_backing_ring_buffer_stay_bounded(self):
        hook = self.hook
        cap = hook._MAX_STEP_MACHO_CALLS
        burst_len = cap + 120
        _, _, res = self._run_select_character_burst(burst_count=burst_len, prior_boot_calls=0)
        macho_calls = res["flight_recorder"]["macho_calls"]
        self.assertEqual(len(macho_calls), cap)
        # Retains the most recent `cap` calls in chronological order without unbounded IPC growth.
        self.assertEqual(macho_calls[0]["seq"], burst_len - cap + 1)
        self.assertEqual(macho_calls[-1]["seq"], burst_len)
        self.assertEqual(macho_calls[-1]["method"], "PostLoginRpc_%d" % (burst_len - 1))

        # Drive backing ring buffer past _FLIGHT_RECORDER_MAX_LEN and verify trim hysteresis.
        hook._FLIGHT_RECORDER = []
        hook._FLIGHT_SEQ = 0
        total_records = hook._FLIGHT_RECORDER_MAX_LEN + 250
        for idx in range(1, total_records + 1):
            hook._record_flight("macho", "svc", "Call_%d" % idx, "()", "OK", 0.5)
            self.assertLessEqual(len(hook._FLIGHT_RECORDER), hook._FLIGHT_RECORDER_MAX_LEN)
        self.assertGreaterEqual(len(hook._FLIGHT_RECORDER), hook._FLIGHT_RECORDER_TRIM_TO)
        self.assertEqual(hook._FLIGHT_RECORDER[-1]["seq"], total_records)
        self.assertEqual(
            hook._FLIGHT_RECORDER[0]["seq"],
            total_records - len(hook._FLIGHT_RECORDER) + 1,
        )

    def test_bootstrap_and_get_flight_recorder_dispatch_preserve_large_bursts_and_bound_overflow(self):
        hook = self.hook
        cap = hook._MAX_STEP_MACHO_CALLS

        srv = object.__new__(hook.PlaytesterRpcServer)
        srv.cfg = {"user": "demo", "password": "demo-secret", "char_id": 90000001}
        srv.sm = types.SimpleNamespace(services={})
        srv.running = True

        # 220 startup RPCs starting with GetCharacterSelectionData -> fully retained by both endpoints.
        hook._record_flight("macho", "charUnboundMgr", "GetCharacterSelectionData", "()", "OK", 2.0)
        for idx in range(1, 220):
            hook._record_flight("macho", "bootSvc", "StartupCall_%d" % idx, "()", "OK", 1.0)

        with mock.patch.object(hook, "_install_flight_recorder_hooks"), \
             mock.patch.object(hook, "_install_warp_telemetry"), \
             mock.patch.object(hook, "_ensure_windowed_mode"), \
             mock.patch.object(hook, "_get_state_snapshot", return_value={"active_view": "charsel", "session": {"charid": 90000001}}), \
             mock.patch.object(
                 hook,
                 "_collect_hook_guard_telemetry",
                 return_value={
                     "guard_hits": [],
                     "guard_summary": {"guard_hits_count": 0},
                     "cumulative_summary": {"guard_hits_count": 0},
                 },
             ), \
             mock.patch.object(hook.H, "_wait_for_session", return_value=90000001):
            boot_resp = srv._dispatch({"method": "bootstrap_session", "params": {}})
            fr_resp = srv._dispatch({"method": "get_flight_recorder", "params": {"since_seq": 0}})

        boot_calls = boot_resp["flight_recorder"]["macho_calls"]
        fr_calls = fr_resp["macho_calls"]
        self.assertEqual(len(boot_calls), 220)
        self.assertEqual(boot_calls[0]["method"], "GetCharacterSelectionData")
        self.assertEqual(len(fr_calls), 220)
        self.assertEqual(fr_calls[0]["method"], "GetCharacterSelectionData")

        # Overflow past _MAX_STEP_MACHO_CALLS -> both endpoints cap cleanly at _MAX_STEP_MACHO_CALLS.
        for idx in range(220, cap + 75):
            hook._record_flight("macho", "bootSvc", "StartupCall_%d" % idx, "()", "OK", 1.0)

        with mock.patch.object(hook, "_install_flight_recorder_hooks"), \
             mock.patch.object(hook, "_install_warp_telemetry"), \
             mock.patch.object(hook, "_ensure_windowed_mode"), \
             mock.patch.object(hook, "_get_state_snapshot", return_value={"active_view": "charsel", "session": {"charid": 90000001}}), \
             mock.patch.object(
                 hook,
                 "_collect_hook_guard_telemetry",
                 return_value={
                     "guard_hits": [],
                     "guard_summary": {"guard_hits_count": 0},
                     "cumulative_summary": {"guard_hits_count": 0},
                 },
             ), \
             mock.patch.object(hook.H, "_wait_for_session", return_value=90000001):
            boot_over = srv._dispatch({"method": "bootstrap_session", "params": {}})
            fr_over = srv._dispatch({"method": "get_flight_recorder", "params": {"since_seq": 0}})
            fr_since = srv._dispatch({"method": "get_flight_recorder", "params": {"since_seq": cap + 70}})

        self.assertEqual(len(boot_over["flight_recorder"]["macho_calls"]), cap)
        self.assertEqual(len(fr_over["macho_calls"]), cap)
        self.assertEqual(len(fr_since["macho_calls"]), 5)
        self.assertEqual(fr_since["macho_calls"][0]["seq"], cap + 71)
        self.assertEqual(fr_since["macho_calls"][-1]["seq"], cap + 75)

    def test_evomu_playtester_hook_is_strictly_py27_ast_compatible(self):
        path = HARNESS_DIR / "evomu_playtester_hook.py"
        src = path.read_text(encoding="utf-8")
        tree = ast.parse(src, filename=str(path))
        forbidden = []
        for node in ast.walk(tree):
            if isinstance(node, ast.JoinedStr):
                forbidden.append(f"f-string at line {node.lineno}")
            elif isinstance(node, ast.Nonlocal):
                forbidden.append(f"nonlocal at line {node.lineno}")
            elif isinstance(node, ast.AnnAssign):
                forbidden.append(f"type annotation at line {node.lineno}")
            elif isinstance(node, (ast.AsyncFunctionDef, ast.AsyncFor, ast.AsyncWith, ast.Await)):
                forbidden.append(f"async/await at line {node.lineno}")
            elif isinstance(node, ast.YieldFrom):
                forbidden.append(f"yield from at line {node.lineno}")
            elif isinstance(node, ast.Raise) and node.cause is not None:
                forbidden.append(f"raise-from at line {node.lineno}")
            elif isinstance(node, ast.FunctionDef):
                if node.returns is not None:
                    forbidden.append(f"return annotation at line {node.lineno}")
                for arg in list(node.args.args) + list(node.args.kwonlyargs):
                    if arg.annotation is not None:
                        forbidden.append(f"arg annotation at line {node.lineno}")
                if node.args.kwonlyargs:
                    forbidden.append(f"kwonly args at line {node.lineno}")
            elif hasattr(ast, "NamedExpr") and isinstance(node, ast.NamedExpr):
                forbidden.append(f"walrus operator at line {node.lineno}")
            elif isinstance(node, ast.Assign):
                for tgt in node.targets:
                    if any(isinstance(sub, ast.Starred) for sub in ast.walk(tgt)):
                        forbidden.append(f"starred unpack assignment at line {node.lineno}")
        self.assertEqual(forbidden, [], f"Py3-only syntax in {path.name}: {forbidden[:10]}")


if __name__ == "__main__":
    unittest.main()
