"""Unit tests for playtester harness hygiene fixes (TT-28 & TT-32, Refs #1525)."""

from __future__ import annotations

import ast
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path
from unittest import mock

REPO_ROOT = Path(__file__).resolve().parents[2]
HARNESS_DIR = REPO_ROOT / "tools" / "client-harness"
if str(HARNESS_DIR) not in sys.path:
    sys.path.insert(0, str(HARNESS_DIR))

import playtester  # noqa: E402


def _make_oracle(
    root: Path,
    *,
    async_write: bool = False,
    sync_github: bool = True,
    sync_script_timeout: float = playtester.PlaytesterBugOracle.SYNC_SCRIPT_TIMEOUT_SEC,
    max_session_unseq_entry_refs: int = playtester.PlaytesterBugOracle.MAX_SESSION_UNSEQ_ENTRY_REFS,
) -> playtester.PlaytesterBugOracle:
    wt = root / "wt"
    (wt / "tools").mkdir(parents=True, exist_ok=True)
    (wt / "tools" / "sync_bugs_to_github.py").write_text("# stub\n", encoding="utf-8")
    qdir = root / "queue"
    qdir.mkdir(parents=True, exist_ok=True)
    mem = playtester.PlaytesterMemory(root / "memory.json")
    return playtester.PlaytesterBugOracle(
        worktree_dir=wt,
        bug_queue_dir=qdir,
        memory=mem,
        sync_github=sync_github,
        async_write=async_write,
        sync_script_timeout=sync_script_timeout,
        max_session_unseq_entry_refs=max_session_unseq_entry_refs,
    )


def _make_scenario_runner(root: Path) -> playtester.ScenarioRunner:
    root.mkdir(parents=True, exist_ok=True)
    args = mock.MagicMock()
    args.worktree = str(root)
    args.scenario = []
    args.scenario_dir = None
    args.timeout = 60
    args.verbose = False
    args.foreground = False
    args.reset_db = False
    args.no_sync = True
    args.keep_client = False
    args.screenshot_max_dim = 1024
    args.ports = None
    args.allow_client_guards = False
    runner = playtester.ScenarioRunner.__new__(playtester.ScenarioRunner)
    runner.args = args
    runner.worktree_dir = root
    runner.current_run_dir = root
    runner.client_proc = None
    runner.rpc = mock.Mock()
    runner._default_target_char_id = lambda: 90000001
    runner._advance_clock_via_gm_bridge = lambda *a, **kw: None
    return runner


class PlaytesterHygieneTests(unittest.TestCase):
    def test_tt28_execute_wait_until_recovers_from_transient_poll_rpc_error(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            runner = _make_scenario_runner(Path(td))
            calls = {"n": 0}

            def _flaky_rpc(method, params=None, timeout=15.0):
                calls["n"] += 1
                if calls["n"] == 1:
                    raise ConnectionResetError("transient bridge reset")
                return {
                    "action_ok": True,
                    "post_state": {"active_view": "inflight", "session": {"charid": 90000001}},
                    "flight_recorder": {
                        "macho_calls": [],
                        "scatters_observed": [],
                        "log_exceptions": [],
                        "quasar_errors": [],
                        "macho_exceptions": [],
                    },
                }

            runner.rpc.call.side_effect = _flaky_rpc
            step = {
                "id": "wait_recover",
                "action": {"type": "wait", "wait_ms": 50},
                "wait_until": {
                    "timeout_ms": 2000,
                    "poll_interval_ms": 250,
                    "checks": {"state_checks": [{"field": "active_view", "equals": "inflight"}]},
                },
            }
            clock = {"t": 1000.0}

            def _advance():
                clock["t"] += 0.1
                return clock["t"]

            with mock.patch.object(playtester.time, "time", side_effect=_advance), mock.patch.object(
                playtester.time, "sleep"
            ) as mock_sleep, mock.patch.object(playtester, "log_warn") as mock_warn:
                res, post_state = runner._execute_wait_until(
                    step,
                    {"active_view": "hangar"},
                    {"recent_rpcs": []},
                    initial_res={"action_ok": True, "flight_recorder": {}},
                    initial_state={"active_view": "hangar"},
                )

            self.assertTrue(res.get("action_ok"))
            self.assertFalse(res.get("wait_until_timed_out", False))
            self.assertEqual(post_state.get("active_view"), "inflight")
            self.assertEqual(calls["n"], 2)
            self.assertEqual(len(res.get("wait_until_rpc_errors") or []), 1)
            self.assertIn("ConnectionResetError", res["wait_until_rpc_errors"][0])
            mock_sleep.assert_called_once()
            self.assertTrue(any("wait_until poll RPC failed" in str(c.args[0]) for c in mock_warn.call_args_list))

    def test_tt28_execute_wait_until_times_out_and_exits_fast_on_persistent_rpc_errors(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            runner = _make_scenario_runner(Path(td))
            runner.rpc.call.side_effect = TimeoutError("rpc socket timed out")
            step = {
                "id": "wait_rpc_timeout",
                "action": {"type": "wait", "wait_ms": 50},
                "wait_until": {
                    "timeout_ms": 300,
                    "poll_interval_ms": 250,
                    "checks": {"state_checks": [{"field": "active_view", "equals": "inflight"}]},
                },
            }
            clock = {"t": 2000.0}

            def _advance():
                clock["t"] += 0.2
                return clock["t"]

            with mock.patch.object(playtester.time, "time", side_effect=_advance), mock.patch.object(
                playtester.time, "sleep"
            ), mock.patch.object(playtester, "log_warn"):
                res, post_state = runner._execute_wait_until(
                    step,
                    {"active_view": "hangar"},
                    {"recent_rpcs": []},
                    initial_res={"action_ok": True, "action_error": "prior hint", "flight_recorder": {}},
                    initial_state={"active_view": "hangar"},
                )

            self.assertFalse(res.get("action_ok"))
            self.assertTrue(res.get("wait_until_timed_out"))
            self.assertIn("poll_rpc_error", str(res.get("action_error") or ""))
            self.assertIn("TimeoutError: rpc socket timed out", str(res.get("action_error") or ""))
            self.assertIn("(previous: prior hint)", str(res.get("action_error") or ""))
            self.assertGreaterEqual(len(res.get("wait_until_rpc_errors") or []), 1)
            self.assertEqual(post_state.get("active_view"), "hangar")

            # If client process has already exited, abort immediately instead of retrying until deadline.
            dead_proc = mock.Mock()
            dead_proc.poll.return_value = -9
            runner.client_proc = dead_proc
            runner.rpc.call.reset_mock()
            runner.rpc.call.side_effect = ConnectionRefusedError("client dead")
            step_long = dict(step)
            step_long["wait_until"] = {
                "timeout_ms": 60000,
                "poll_interval_ms": 250,
                "checks": {"state_checks": [{"field": "active_view", "equals": "inflight"}]},
            }
            with mock.patch.object(playtester.time, "sleep") as mock_sleep, mock.patch.object(
                playtester, "log_warn"
            ):
                res_dead, _ = runner._execute_wait_until(
                    step_long,
                    {"active_view": "hangar"},
                    {"recent_rpcs": []},
                    initial_res={"action_ok": True, "flight_recorder": {}},
                    initial_state={"active_view": "hangar"},
                )
            self.assertFalse(res_dead.get("action_ok"))
            self.assertFalse(res_dead.get("wait_until_timed_out", False))
            self.assertIn("client exited", str(res_dead.get("action_error") or ""))
            self.assertEqual(runner.rpc.call.call_count, 1)
            mock_sleep.assert_not_called()

    def test_tt28_run_sync_script_logs_nonzero_stderr_timeout_and_aligns_with_flush(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            oracle = _make_oracle(Path(td), async_write=False, sync_script_timeout=12.0)

            # 1. Non-zero exit code captures & logs stderr cleanly.
            fail_proc = subprocess.CompletedProcess(
                args=["python3", "sync_bugs_to_github.py"],
                returncode=1,
                stdout="partial stdout",
                stderr="[error] API rate limit exceeded\n",
            )
            with mock.patch.object(playtester.subprocess, "run", return_value=fail_proc) as mock_run, mock.patch.object(
                playtester, "log_warn"
            ) as mock_warn:
                ok = oracle._run_sync_script()
            self.assertFalse(ok)
            self.assertEqual(oracle.last_sync_returncode, 1)
            self.assertIn("API rate limit exceeded", str(oracle.last_sync_error or ""))
            self.assertEqual(mock_run.call_args.kwargs.get("timeout"), 12.0)
            self.assertTrue(
                any(
                    "exited with code 1" in str(c.args[0]) and "API rate limit exceeded" in str(c.args[0])
                    for c in mock_warn.call_args_list
                )
            )

            # 2. TimeoutExpired decodes bytes stderr cleanly.
            timeout_exc = subprocess.TimeoutExpired(
                cmd=["python3", "sync_bugs_to_github.py"],
                timeout=12.0,
                stderr=b"gh issue list hung on TLS handshake",
            )
            with mock.patch.object(playtester.subprocess, "run", side_effect=timeout_exc), mock.patch.object(
                playtester, "log_warn"
            ) as mock_warn_to:
                ok_to = oracle._run_sync_script()
            self.assertFalse(ok_to)
            self.assertEqual(oracle.last_sync_returncode, -1)
            self.assertIn("timed out after 12.0s", str(oracle.last_sync_error or ""))
            self.assertIn("TLS handshake", str(oracle.last_sync_error or ""))
            self.assertTrue(
                any("timed out after 12.0s" in str(c.args[0]) for c in mock_warn_to.call_args_list)
            )

            # 3. Zero return code clears last_sync_error.
            ok_proc = subprocess.CompletedProcess(args=["python3", "sync_bugs_to_github.py"], returncode=0, stdout="ok", stderr="")
            with mock.patch.object(playtester.subprocess, "run", return_value=ok_proc):
                self.assertTrue(oracle._run_sync_script())
            self.assertEqual(oracle.last_sync_returncode, 0)
            self.assertIsNone(oracle.last_sync_error)

            # 4. Flush timeout alignment: default flush exceeds sync script timeout, and flush logs on unfinished tasks.
            self.assertGreater(
                playtester.PlaytesterBugOracle.DEFAULT_FLUSH_TIMEOUT_SEC,
                playtester.PlaytesterBugOracle.SYNC_SCRIPT_TIMEOUT_SEC,
            )
            async_oracle = _make_oracle(Path(td) / "async", async_write=True, sync_script_timeout=1.0)
            gate = threading.Event()

            def _slow_sync(*args, **kwargs):
                gate.wait(timeout=2.0)
                return subprocess.CompletedProcess(args=args[0], returncode=0, stdout="", stderr="")

            with mock.patch.object(playtester.subprocess, "run", side_effect=_slow_sync), mock.patch.object(
                playtester, "log_warn"
            ) as mock_flush_warn:
                assert async_oracle._write_queue is not None
                async_oracle._write_queue.put((Path(td) / "async" / "queue" / "b.json", {"ok": True}, True))
                # Short explicit flush times out cleanly with warning.
                drained_short = async_oracle.flush(timeout=0.5)
                self.assertFalse(drained_short)
                self.assertTrue(
                    any("PlaytesterBugOracle.flush timed out" in str(c.args[0]) for c in mock_flush_warn.call_args_list)
                )
                gate.set()
                # Aligned default flush drains cleanly.
                self.assertTrue(async_oracle.flush())

    def test_tt28_session_unseq_entry_refs_and_ids_are_bounded_in_lockstep(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            cap = 8
            oracle = _make_oracle(Path(td), max_session_unseq_entry_refs=cap)
            self.assertGreater(playtester.PlaytesterBugOracle.MAX_SESSION_UNSEQ_ENTRY_REFS, 0)

            entries = [{"service": "invbroker", "method": f"Call{i}", "status": "OK"} for i in range(25)]
            # Feeding the same batch twice within the window must deduplicate active entries,
            # while pushing > cap unique entries keeps BOTH refs and ids strictly bounded.
            oracle.record_session_flight_calls(entries[:cap])
            self.assertEqual(oracle._session_server_request_count, cap)
            self.assertEqual(len(oracle._session_unseq_entry_refs), cap)
            self.assertEqual(len(oracle._session_unseq_entry_ids), cap)

            # Re-passing the same `cap` dict objects must NOT double-count.
            oracle.record_session_flight_calls(entries[:cap])
            self.assertEqual(oracle._session_server_request_count, cap)

            # Adding more unique unsequenced entries evicts oldest refs AND their IDs in lockstep.
            oracle.record_session_flight_calls(entries[cap:])
            self.assertEqual(oracle._session_server_request_count, 25)
            self.assertEqual(len(oracle._session_unseq_entry_refs), cap)
            self.assertEqual(len(oracle._session_unseq_entry_ids), cap)
            self.assertEqual(
                oracle._session_unseq_entry_ids,
                {id(e) for e in oracle._session_unseq_entry_refs},
            )
            self.assertNotIn(id(entries[0]), oracle._session_unseq_entry_ids)
            self.assertIn(id(entries[-1]), oracle._session_unseq_entry_ids)

            oracle.reset_session_telemetry()
            self.assertEqual(len(oracle._session_unseq_entry_refs), 0)
            self.assertEqual(len(oracle._session_unseq_entry_ids), 0)

    def test_tt32_no_dead_select_wait_ms_and_bootstrap_session_uses_timeout_ms(self) -> None:
        pt_path = HARNESS_DIR / "playtester.py"
        hook_path = HARNESS_DIR / "evomu_playtester_hook.py"
        pt_src = pt_path.read_text(encoding="utf-8")
        hook_src = hook_path.read_text(encoding="utf-8")

        self.assertNotIn("select_wait_ms", pt_src.lower())
        self.assertNotIn("select_wait_ms", hook_src.lower())

        # Verify via AST that every `rpc.call("bootstrap_session", {...})` passes `timeout_ms`
        # and does not pass any misspelled `select_Wait_ms` key.
        tree = ast.parse(pt_src, filename=str(pt_path))
        bootstrap_dict_keys: list[set[str]] = []
        for node in ast.walk(tree):
            if not isinstance(node, ast.Call):
                continue
            if not (isinstance(node.func, ast.Attribute) and node.func.attr == "call"):
                continue
            if (
                len(node.args) >= 2
                and isinstance(node.args[0], ast.Constant)
                and node.args[0].value == "bootstrap_session"
                and isinstance(node.args[1], ast.Dict)
            ):
                keys = {
                    str(k.value)
                    for k in node.args[1].keys
                    if isinstance(k, ast.Constant) and isinstance(k.value, str)
                }
                bootstrap_dict_keys.append(keys)

        self.assertGreaterEqual(len(bootstrap_dict_keys), 2)
        for keys in bootstrap_dict_keys:
            self.assertIn("timeout_ms", keys)
            self.assertNotIn("select_Wait_ms", keys)

        # Also verify shutdown `self.oracle.flush()` is not hardcoded to a shorter 10.0s timeout.
        self.assertNotIn("self.oracle.flush(timeout=10.0)", pt_src)
        self.assertIn('params.get("timeout_ms"', hook_src)


if __name__ == "__main__":
    unittest.main()
