#!/usr/bin/env python3
"""Unit tests for Issue #1201 Step 1: parallel worker sharding, isolation, and playtester safety guards."""

import importlib.machinery
import importlib.util
import json
import os
import signal
import socket
import subprocess
import sys
import tempfile
import textwrap
import types
import unittest
from pathlib import Path
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
REPO_ROOT = os.path.abspath(os.path.join(HERE, "..", ".."))
RUN_JOURNEYS_PATH = os.path.join(HERE, "run_journeys")

if HERE not in sys.path:
    sys.path.insert(0, HERE)

import playtester  # noqa: E402


def _load_run_journeys():
    loader = importlib.machinery.SourceFileLoader(
        "evomu_run_journeys_parallel_test", RUN_JOURNEYS_PATH
    )
    spec = importlib.util.spec_from_loader("evomu_run_journeys_parallel_test", loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


class _NonJsonKeyVal:
    """Synthetic EVE KeyVal-like object that stdlib json.dumps rejects without default=str."""

    def __init__(self, event_id, title):
        self.event_id = event_id
        self.title = title

    def __str__(self):
        return "<KeyVal: {eventID: %d, title: %r}>" % (self.event_id, self.title)


class ParallelWorkerShardingAndIsolationTests(unittest.TestCase):
    def setUp(self):
        self.rj = _load_run_journeys()
        self.tmp = tempfile.mkdtemp(prefix="evomu_parallel_w5a_")

    def tearDown(self):
        import shutil

        shutil.rmtree(self.tmp, ignore_errors=True)

    def test_partition_journeys_balanced_deterministic_and_clamped(self):
        journeys = [{"id": "j_%02d" % i, "title": "Journey %d" % i} for i in range(1, 8)]

        shards_3 = self.rj.partition_journeys_for_workers(journeys, 3)
        self.assertEqual(len(shards_3), 3)
        self.assertEqual([len(s) for s in shards_3], [3, 2, 2])
        # Deterministic across repeated calls
        self.assertEqual(shards_3, self.rj.partition_journeys_for_workers(journeys, 3))
        flat_ids = [j["id"] for s in shards_3 for j in s]
        self.assertEqual(sorted(flat_ids), sorted(j["id"] for j in journeys))
        self.assertEqual(len(set(flat_ids)), len(journeys))

        # 29 journeys across 4 workers -> balanced 8, 7, 7, 7
        journeys_29 = [{"id": "j_%02d" % i} for i in range(29)]
        shards_4 = self.rj.partition_journeys_for_workers(journeys_29, 4)
        self.assertEqual([len(s) for s in shards_4], [8, 7, 7, 7])
        self.assertEqual(
            len({j["id"] for s in shards_4 for j in s}),
            29,
        )

        # N > len(journeys) clamps cleanly to len(journeys) non-empty shards
        two = [{"id": "launch_login"}, {"id": "station_ui"}]
        shards_clamped = self.rj.partition_journeys_for_workers(two, 6)
        self.assertEqual(len(shards_clamped), 2)
        self.assertEqual([[j["id"] for j in s] for s in shards_clamped], [["launch_login"], ["station_ui"]])

        # Empty input -> empty shard list
        self.assertEqual(self.rj.partition_journeys_for_workers([], 4), [])

        # Invalid worker count raises ValueError
        with self.assertRaises(ValueError):
            self.rj.partition_journeys_for_workers(two, 0)

    def test_allocate_worker_port_sets_are_pairwise_disjoint_and_valid(self):
        port_sets = self.rj.allocate_worker_port_sets(4, host="127.0.0.1")
        self.assertEqual(len(port_sets), 4)
        all_ports = []
        for pset in port_sets:
            self.assertEqual(set(pset.keys()), set(self.rj.WORKER_PORT_KEYS))
            for k in self.rj.WORKER_PORT_KEYS:
                port = pset[k]
                self.assertIsInstance(port, int)
                self.assertGreater(port, 0)
                self.assertLessEqual(port, 65535)
                all_ports.append(port)
        # All 4 * 5 = 20 ports across all workers and services must be strictly unique
        self.assertEqual(len(all_ports), 20)
        self.assertEqual(len(set(all_ports)), 20)

        # Parse helper accepts valid 5-port tuple and rejects duplicates / bad arity
        csv_ports = ",".join(str(port_sets[0][k]) for k in self.rj.WORKER_PORT_KEYS)
        self.assertEqual(self.rj._parse_allocated_ports(csv_ports), port_sets[0])
        with self.assertRaises(ValueError):
            self.rj._parse_allocated_ports("10001,10002,10003")
        with self.assertRaises(ValueError):
            self.rj._parse_allocated_ports("10001,10001,10003,10004,10005")

    def test_build_worker_plan_and_command_env_full_isolation(self):
        journeys = [
            {"id": "launch_login", "title": "Launch"},
            {"id": "station_ui", "title": "Station"},
            {"id": "undock_navigate", "title": "Undock"},
            {"id": "market_trade", "title": "Market"},
            {"id": "mining_loop", "title": "Mining"},
        ]
        out_dir = os.path.join(self.tmp, "run_out")
        specs = self.rj.build_worker_plan(
            out_dir=out_dir,
            journey_list=journeys,
            workers=3,
            host="127.0.0.1",
        )
        self.assertEqual(len(specs), 3)

        # All isolation paths, DB paths, stage_roots, settings profiles, and ports are unique
        out_dirs = [s["out_dir"] for s in specs]
        db_paths = [s["db_path"] for s in specs]
        stage_roots = [s["stage_root"] for s in specs]
        profiles = [s["settings_profile"] for s in specs]
        all_ports = [p for s in specs for p in s["ports"].values()]

        self.assertEqual(len(set(out_dirs)), 3)
        self.assertEqual(len(set(db_paths)), 3)
        self.assertEqual(len(set(stage_roots)), 3)
        self.assertEqual(profiles, ["evomu_w1", "evomu_w2", "evomu_w3"])
        self.assertEqual(len(set(all_ports)), 15)
        for s in specs:
            self.assertTrue(s["db_path"].endswith("harness_world.sqlite"))
            self.assertTrue(s["db_path"].startswith(s["out_dir"]))

        # Explicit parent stage_root creates per-worker subdirectories under it
        custom_stage = os.path.join(self.tmp, "custom_stage")
        specs_custom = self.rj.build_worker_plan(
            out_dir=out_dir,
            journey_list=journeys,
            workers=2,
            stage_root=custom_stage,
        )
        self.assertEqual(
            [s["stage_root"] for s in specs_custom],
            [
                os.path.join(os.path.abspath(custom_stage), "worker_1"),
                os.path.join(os.path.abspath(custom_stage), "worker_2"),
            ],
        )

        # Verify worker subprocess argv & env preserve --silent, EVOMU_PARALLEL_WORKER=1,
        # EVOMU_DISABLE_SERVER_GUARDS=1, EVOMU_BACKGROUND_MODE=order_out on darwin,
        # absolute --client-app/--server-bin paths, and shard args.
        fake_args = types.SimpleNamespace(
            journeys=os.path.join(self.tmp, "journeys.json"),
            host="127.0.0.1",
            client_app="relative/EVE.app",
            client_login="demo:demo-secret",
            auto_select_character=90000001,
            client_wait=120.0,
            server_bin="relative/target/debug/eve-server",
            launch_real_client=True,
            skip_real_client=False,
            bridge_harness_test=False,
            silent=True,
        )
        cmd, env = self.rj.build_worker_command_and_env(
            fake_args,
            specs[1],
            base_env={"PATH": "/usr/bin"},
            platform_name="darwin",
        )
        self.assertEqual(env.get("EVOMU_PARALLEL_WORKER"), "1")
        self.assertEqual(env.get("EVOMU_DISABLE_SERVER_GUARDS"), "1")
        self.assertEqual(env.get("EVOMU_BACKGROUND_MODE"), "order_out")
        self.assertEqual(env.get("EVOMU_STAGE_CACHE_DIR"), specs[1]["stage_root"])
        self.assertEqual(env.get("EVOMU_SETTINGS_PROFILE"), "evomu_w2")
        self.assertIn("--workers", cmd)
        self.assertEqual(cmd[cmd.index("--workers") + 1], "1")
        self.assertEqual(cmd[cmd.index("--worker-id") + 1], "worker_2")
        self.assertEqual(cmd[cmd.index("--stage-root") + 1], specs[1]["stage_root"])
        self.assertEqual(cmd[cmd.index("--settings-profile") + 1], "evomu_w2")
        self.assertEqual(cmd[cmd.index("--only") + 1], ",".join(specs[1]["journey_ids"]))
        self.assertEqual(cmd[cmd.index("--client-app") + 1], os.path.abspath("relative/EVE.app"))
        self.assertEqual(
            cmd[cmd.index("--server-bin") + 1], os.path.abspath("relative/target/debug/eve-server")
        )
        self.assertIn("--silent", cmd)
        self.assertIn("--launch-real-client", cmd)
        self.assertIn("--server-bin", cmd)
        self.assertIn("--allocated-ports", cmd)

    def test_launch_real_client_profile_and_parallel_env_vs_single_worker_compat(self):
        stage_dir = os.path.join(self.tmp, "w2_stage", "client_build_3698585")
        exe_path = os.path.join(stage_dir, "bin64", "exefile")
        os.makedirs(os.path.dirname(exe_path), exist_ok=True)
        with open(exe_path, "w", encoding="utf-8") as ef:
            ef.write("#!/bin/sh\n")

        captured = []

        class _DummyProc:
            pid = 9191

        def _fake_popen(cmd, **kw):
            captured.append((list(cmd), dict(kw.get("env") or {})))
            return _DummyProc()

        with mock.patch.object(self.rj, "stage_real_client", return_value=(stage_dir, exe_path)), \
                mock.patch.object(self.rj, "_pids_matching", return_value=set()), \
                mock.patch.object(self.rj.subprocess, "Popen", side_effect=_fake_popen), \
                mock.patch.dict(
                    os.environ,
                    {"EVOMU_PARALLEL_WORKER": "1", "EVOMU_SETTINGS_PROFILE": "stale_prof"},
                    clear=True,
                ):
            # Single-worker mode: no /settingsprofile, and clears inherited EVOMU_PARALLEL_WORKER/PROFILE
            p_single = self.rj.launch_real_client(
                client_app=os.path.join(self.tmp, "EVE.app"),
                host="127.0.0.1",
                macho_port=26100,
                login="demo:demo-secret",
                log_path=os.path.join(self.tmp, "single.log"),
                parallel_worker=False,
            )
            self.assertFalse(p_single.evomu_parallel_worker)
            cmd_single, env_single = captured[0]
            self.assertFalse(any(arg.startswith("/settingsprofile=") for arg in cmd_single))
            self.assertNotIn("EVOMU_PARALLEL_WORKER", env_single)
            self.assertNotIn("EVOMU_SETTINGS_PROFILE", env_single)
            self.assertEqual(env_single.get("EVOMU_DISABLE_SERVER_GUARDS"), "1")

            # Parallel worker mode with explicit settings_profile
            with mock.patch.object(self.rj.sys, "platform", "darwin"):
                p_par = self.rj.launch_real_client(
                    client_app=os.path.join(self.tmp, "EVE.app"),
                    host="127.0.0.1",
                    macho_port=26200,
                    login="demo:demo-secret",
                    log_path=os.path.join(self.tmp, "w2.log"),
                    settings_profile="evomu_w2",
                    parallel_worker=True,
                )
            self.assertTrue(p_par.evomu_parallel_worker)
            cmd_par, env_par = captured[1]
            self.assertIn("/settingsprofile=evomu_w2", cmd_par)
            self.assertEqual(env_par.get("EVOMU_PARALLEL_WORKER"), "1")
            self.assertEqual(env_par.get("EVOMU_SETTINGS_PROFILE"), "evomu_w2")
            self.assertEqual(env_par.get("EVOMU_BACKGROUND_MODE"), "order_out")
            self.assertEqual(env_par.get("EVOMU_DISABLE_SERVER_GUARDS"), "1")

            # Clean up global _SPAWNED list for test hygiene
            for p in (p_single, p_par):
                if p in self.rj._SPAWNED:
                    self.rj._SPAWNED.remove(p)

    def test_kill_real_client_in_parallel_mode_never_kills_sibling_crashmon(self):
        # Include ERE metacharacters (`.`, `+`) in stage_dir and a prefix port (`/port:2600` vs `/port:26000`)
        stage_dir = "/tmp/w1.run+1/stage/client_build_1"
        logs_dir = "/tmp/w1.run+1/client_logs"
        proc = types.SimpleNamespace(
            pid=55555,
            evomu_instance="/port:2600",
            evomu_stage_dir=stage_dir,
            evomu_client_logs_dir=logs_dir,
            evomu_parallel_worker=True,
            evomu_preexisting_crashmon=set(),
            wait=lambda timeout=10: 0,
        )
        killed = []
        seen_patterns = []
        expected_port_pat = self.rj._port_flag_pgrep_pattern("/port:2600")
        expected_stage_pat = self.rj._path_pgrep_pattern(stage_dir)
        self.assertIn(r"\.", expected_stage_pat)
        self.assertIn(r"\+", expected_stage_pat)
        self.assertIn("([[:space:]]|$)", expected_port_pat)
        self.assertTrue(expected_stage_pat.endswith("(/|[[:space:]]|$)"))

        # Simulate command-line matching via Python regex equivalent to POSIX ERE `pgrep -f`
        proc_cmdlines = {
            7001: "%s/bin64/exefile /server:127.0.0.1 /port:2600 /tools=evomu" % stage_dir,
            7002: "/tmp/w2/stage/client_build_1/bin64/exefile /server:127.0.0.1 /port:26000 /tools=evomu",
            7003: "%s0/bin64/exefile /server:127.0.0.1 /port:2600 /tools=evomu" % stage_dir,
            8001: "eve_crashmon --database=%s/crashes" % stage_dir,
            8002: "eve_crashmon --database=/tmp/w2/stage/crashes",
            8003: "eve_crashmon --database=%s0/crashes" % stage_dir,
        }

        import re as _re

        def _fake_pids(pattern):
            seen_patterns.append(pattern)
            py_pat = pattern.replace("[[:space:]]", r"\s")
            rx = _re.compile(py_pat)
            return set(
                pid
                for pid, cmdline in proc_cmdlines.items()
                if pid not in killed and rx.search(cmdline)
            )

        with mock.patch.object(self.rj.os, "killpg", side_effect=lambda *_a: None), \
                mock.patch.object(self.rj.os, "kill", side_effect=lambda pid, _sig: killed.append(pid)), \
                mock.patch.object(self.rj, "_pids_matching", side_effect=_fake_pids), \
                mock.patch.object(self.rj.time, "sleep", return_value=None):
            self.rj.kill_real_client(proc, "/tmp/EVE.app")

        self.assertIn(expected_port_pat, seen_patterns)
        self.assertIn(expected_stage_pat, seen_patterns)
        self.assertIn(7001, killed)
        self.assertIn(8001, killed)
        # Sibling worker's /port:26000 (7002), prefix-colliding client_build_10 (7003/8003), and crashmon (8002) untouched!
        self.assertNotIn(7002, killed)
        self.assertNotIn(7003, killed)
        self.assertNotIn(8002, killed)
        self.assertNotIn(8003, killed)

    def test_aggregate_destiny_classifications_mixed_docked_inspace_and_stale_failure(self):
        # Shard 1: docked-only (first_tick=None, last_tick=None, passed=True)
        docked_cls = {
            "files": ["/tmp/w1/client_1.log"],
            "ticks_seen": 0,
            "first_tick": None,
            "last_tick": None,
            "destiny_update_batches": 0,
            "actions_total": 0,
            "history_dumps_seen": 0,
            "history_entries_total": 0,
            "stale_at_action": 0,
            "stale_at_history": 0,
            "discarded_old_states": 0,
            "desync_warnings": 0,
            "malformed_lines": 0,
            "malformed_details": [],
            "per_entity": {},
            "stale_action_events": [],
            "stale_history_events": [],
            "expect": "parity",
            "passed": True,
            "reason": "parity ok (stale-at-action=0)",
        }
        # Shard 2: clean in-space shard (int ticks + entity 100001)
        space_ok_cls = {
            "files": ["/tmp/w2/client_1.log"],
            "ticks_seen": 10,
            "first_tick": 200,
            "last_tick": 450,
            "destiny_update_batches": 4,
            "actions_total": 12,
            "history_dumps_seen": 1,
            "history_entries_total": 5,
            "stale_at_action": 0,
            "stale_at_history": 1,
            "discarded_old_states": 0,
            "desync_warnings": 0,
            "malformed_lines": 1,
            "malformed_details": [{"file": "w2", "line": 9, "reason": "bad hdr", "text": "x"}],
            "per_entity": {
                "100001": {
                    "actions": 12,
                    "stale_at_action": 0,
                    "history_entries": 5,
                    "stale_at_history": 1,
                    "actions_by_name": {"GotoDirection": 7, "SetState": 5},
                }
            },
            "stale_action_events": [],
            "stale_history_events": [{"file": "w2", "line": 12, "action": "SetState", "stamp": 190}],
            "expect": "parity",
            "passed": True,
            "reason": "parity ok (stale-at-action=0)",
        }
        # Shard 3: failing in-space shard (stale_at_action=2, earlier first_tick=120, later last_tick=500)
        space_stale_cls = {
            "files": ["/tmp/w3/client_1.log", "/tmp/w2/client_1.log"],
            "ticks_seen": 15,
            "first_tick": 120,
            "last_tick": 500,
            "destiny_update_batches": 6,
            "actions_total": 20,
            "history_dumps_seen": 2,
            "history_entries_total": 8,
            "stale_at_action": 2,
            "stale_at_history": 3,
            "discarded_old_states": 1,
            "desync_warnings": 1,
            "malformed_lines": 2,
            "malformed_details": [{"file": "w3", "line": 44, "reason": "bad act", "text": "y"}],
            "per_entity": {
                "100001": {
                    "actions": 8,
                    "stale_at_action": 1,
                    "history_entries": 3,
                    "stale_at_history": 1,
                    "actions_by_name": {"GotoDirection": 3, "Orbit": 5},
                },
                "100002": {
                    "actions": 12,
                    "stale_at_action": 1,
                    "history_entries": 5,
                    "stale_at_history": 2,
                    "actions_by_name": {"WarpTo": 12},
                },
            },
            "stale_action_events": [
                {"file": "w3", "line": 50, "action": "Orbit", "stamp": 118},
                {"file": "w3", "line": 60, "action": "WarpTo", "stamp": 498},
            ],
            "stale_history_events": [{"file": "w3", "line": 70, "action": "Orbit", "stamp": 115}],
            "expect": "parity",
            "passed": False,
            "reason": "stale-at-action=2 > 0",
        }

        agg = self.rj._aggregate_destiny_classifications(
            [
                {"destiny_log_classification": docked_cls},
                {"destiny_log_classification": space_ok_cls},
                {"destiny_log_classification": space_stale_cls},
            ]
        )
        self.assertIsNotNone(agg)
        self.assertEqual(agg["files"], ["/tmp/w1/client_1.log", "/tmp/w2/client_1.log", "/tmp/w3/client_1.log"])
        self.assertEqual(agg["ticks_seen"], 25)
        self.assertEqual(agg["first_tick"], 120)
        self.assertEqual(agg["last_tick"], 500)
        self.assertEqual(agg["destiny_update_batches"], 10)
        self.assertEqual(agg["actions_total"], 32)
        self.assertEqual(agg["history_dumps_seen"], 3)
        self.assertEqual(agg["history_entries_total"], 13)
        self.assertEqual(agg["stale_at_action"], 2)
        self.assertEqual(agg["stale_at_history"], 4)
        self.assertEqual(agg["discarded_old_states"], 1)
        self.assertEqual(agg["desync_warnings"], 1)
        self.assertEqual(agg["malformed_lines"], 3)
        self.assertEqual(len(agg["malformed_details"]), 2)
        self.assertEqual(len(agg["stale_action_events"]), 2)
        self.assertEqual(len(agg["stale_history_events"]), 2)
        # per_entity merges both workers cleanly without dropping worker 2..3
        self.assertEqual(list(agg["per_entity"].keys()), ["100001", "100002"])
        self.assertEqual(agg["per_entity"]["100001"]["actions"], 20)
        self.assertEqual(agg["per_entity"]["100001"]["stale_at_action"], 1)
        self.assertEqual(agg["per_entity"]["100001"]["history_entries"], 8)
        self.assertEqual(agg["per_entity"]["100001"]["stale_at_history"], 2)
        self.assertEqual(
            agg["per_entity"]["100001"]["actions_by_name"],
            {"GotoDirection": 10, "Orbit": 5, "SetState": 5},
        )
        self.assertEqual(agg["per_entity"]["100002"]["actions"], 12)
        # Passing worker 1 must NEVER mask failing worker 3
        self.assertEqual(agg["expect"], "parity")
        self.assertFalse(agg["passed"])
        self.assertEqual(agg["reason"], "stale-at-action=2 > 0")

        # All-docked shards keep first_tick=None, last_tick=None and passed=True
        agg_docked = self.rj._aggregate_destiny_classifications(
            [{"destiny_log_classification": docked_cls}, {"destiny_log_classification": dict(docked_cls)}]
        )
        self.assertIsNone(agg_docked["first_tick"])
        self.assertIsNone(agg_docked["last_tick"])
        self.assertTrue(agg_docked["passed"])
        self.assertEqual(agg_docked["reason"], "parity ok (stale-at-action=0)")

        # Non-stale failure on worker 2 is not masked by passing worker 1
        fail_empty = dict(docked_cls, passed=False, reason="no destiny ticks parsed")
        agg_nonstale_fail = self.rj._aggregate_destiny_classifications(
            [{"destiny_log_classification": docked_cls}, {"destiny_log_classification": fail_empty}]
        )
        self.assertFalse(agg_nonstale_fail["passed"])
        self.assertIn("no destiny ticks parsed", agg_nonstale_fail["reason"])

    def test_terminate_worker_procs_concurrently_fanout_escalation_and_scoped_fallback(self):
        events = []

        class _FakeWorkerProc:
            def __init__(self, pid, stubborn=False):
                self.pid = pid
                self._stubborn = stubborn
                self._rc = None

            def poll(self):
                return self._rc

            def wait(self, timeout=None):
                if self._rc is not None:
                    return self._rc
                raise subprocess.TimeoutExpired("worker", timeout or 0)

        p1 = _FakeWorkerProc(61001, stubborn=False)
        p2 = _FakeWorkerProc(61002, stubborn=True)
        w1_spec = {
            "worker_id": "worker_1",
            "out_dir": "/tmp/run/workers/worker_1",
            "stage_root": "/tmp/run/stage/worker_1",
            "ports": {"macho_port": 31001},
        }
        w2_spec = {
            "worker_id": "worker_2",
            "out_dir": "/tmp/run/workers/worker_2",
            "stage_root": "/tmp/run/stage/worker_2",
            "ports": {"macho_port": 31002},
        }

        def _fake_killpg(pid, sig):
            events.append((sig, pid))
            if sig == signal.SIGTERM and pid == 61001:
                p1._rc = -15
            elif sig == signal.SIGKILL and pid == 61002:
                p2._rc = -9

        orphan_killed = []
        orphan_cmdlines = {
            9001: "/tmp/run/stage/worker_1/client_build_1/bin64/exefile /port:31001",
            9002: "/tmp/run/stage/worker_2/client_build_1/bin64/exefile /port:31002",
            9003: "eve_crashmon --dir=/tmp/run/workers/worker_2/client_logs",
            9010: "eve_crashmon --dir=/tmp/run/stage/worker_10/crashes",
            9099: "/tmp/other_run/workers/worker_9/stage/bin64/exefile /port:310020",
        }
        import re as _re

        def _fake_pids(pattern):
            rx = _re.compile(pattern.replace("[[:space:]]", r"\s"))
            return set(pid for pid, cmd in orphan_cmdlines.items() if pid not in orphan_killed and rx.search(cmd))

        self.rj._SPAWNED.extend([p1, p2])
        with mock.patch.object(self.rj.os, "killpg", side_effect=_fake_killpg), \
                mock.patch.object(self.rj.os, "kill", side_effect=lambda pid, _s: orphan_killed.append(pid)), \
                mock.patch.object(self.rj, "_pids_matching", side_effect=_fake_pids):
            self.rj._terminate_worker_procs_concurrently([(w1_spec, p1), (w2_spec, p2)], grace_sec=0.05)

        # SIGTERM must be fanned out to BOTH workers before any SIGKILL escalation
        self.assertEqual(events[:2], [(signal.SIGTERM, 61001), (signal.SIGTERM, 61002)])
        self.assertEqual(events[2:], [(signal.SIGKILL, 61002)])
        self.assertNotIn(p1, self.rj._SPAWNED)
        self.assertNotIn(p2, self.rj._SPAWNED)
        # Fallback grandchild cleanup kills scoped orphans 9001, 9002, 9003 but NEVER worker_10 (9010) or /port:310020 (9099)
        self.assertEqual(sorted(orphan_killed), [9001, 9002, 9003])

    def test_ipc_coordinator_c2_retry_only_on_transport_error(self):
        ipc = self.rj.IpcCoordinator("127.0.0.1", 26000, os.path.join(self.tmp, "c2_retry.log"), {})
        try:
            ensure_calls = []

            def _fake_ensure_c2(force=False):
                ensure_calls.append(force)

            ipc._ensure_c2 = _fake_ensure_c2

            # Server RPC error (non-transport RuntimeError) must NOT tear down / retry Client 2
            ipc._run_c2_cmd = lambda _c, _r: (_ for _ in ()).throw(
                RuntimeError("EvoMu RPC Error [InviteExpired]: expired")
            )
            with self.assertRaises(RuntimeError):
                ipc._handle_cmd({"cmd": "c2_accept_fleet", "fleet_id": 123})
            self.assertEqual(ensure_calls, [False])

            # Transport EOFError still forces a single reconnect & retry
            ensure_calls.clear()
            attempts = [0]

            def _eof_once(_c, _r):
                attempts[0] += 1
                if attempts[0] == 1:
                    raise EOFError("Connection closed")
                return {"ok": True}

            ipc._run_c2_cmd = _eof_once
            res = ipc._handle_cmd({"cmd": "c2_accept_fleet", "fleet_id": 123})
            self.assertEqual(res, {"ok": True})
            self.assertEqual(ensure_calls, [False, True])
        finally:
            ipc.close()

    def test_merge_worker_results_ordering_exit_codes_sim_dedup_and_default_str(self):
        journeys = [
            {"id": "launch_login", "title": "Launch"},
            {"id": "station_ui", "title": "Station"},
            {"id": "undock_navigate", "title": "Undock"},
            {"id": "market_trade", "title": "Market"},
        ]
        out_dir = os.path.join(self.tmp, "merged_ok")
        specs = self.rj.build_worker_plan(out_dir=out_dir, journey_list=journeys, workers=2)

        def _mk_jentry(jid, passed=True, extra_metrics=None, sim_id="rj-gm-1", sim_sec=12.0):
            return {
                "passed": passed,
                "title": jid,
                "bridge_verified": passed,
                "real_client_verified": passed,
                "client_app_present": True,
                "log_errors": [],
                "traceback": None if passed else "AssertionError: boom",
                "rpcs_sent": [{"service": "machoNet", "method": "GetTime", "status": "ok"}],
                "metrics": extra_metrics or {"ok": passed},
                "screenshot": None,
                "client_log_excerpt": ["ok"],
                "server_log_excerpt": ["ok"],
                "evidence": "ok",
                "client_guards_off": True,
                "guard_hits_count": 0,
                "guard_hits_by_guard": {},
                "client_only_guard_hits": 0,
                "client_only_guard_hits_by_guard": {},
                "sim_time_injected_sec": sim_sec,
                "sim_time_injection_count": 1,
                "sim_time_injections": [
                    {"injection_id": sim_id, "seconds": sim_sec, "journey_id": jid}
                ],
            }

        # Worker 1 owns [launch_login, undock_navigate]; Worker 2 owns [station_ui, market_trade]
        # Deliberately include a non-JSON-serializable object in metrics to test default=str hardening!
        w1_res = {
            "journeys": {
                "launch_login": _mk_jentry("launch_login", extra_metrics={"kv": _NonJsonKeyVal(700001, "Fleet")}),
                "undock_navigate": _mk_jentry("undock_navigate", sim_id="rj-gm-2", sim_sec=30.0),
            },
            "server_log": specs[0]["server_log"],
            "client_logs": [os.path.join(specs[0]["out_dir"], "client_1.log")],
            "concurrent_clients_tested": 1,
            "log_errors": [],
            "unattributed_log_errors": [],
            "stale_errors": [],
            "driver_errors": [],
            "client_guards_off": True,
            "guard_hits_count": 0,
            "guard_hits_by_guard": {},
            "client_only_guard_hits": 0,
            "client_only_guard_hits_by_guard": {},
            "sim_time_injections": [
                {"injection_id": "rj-gm-1", "seconds": 12.0, "journey_id": "launch_login"},
                {"injection_id": "rj-gm-2", "seconds": 30.0, "journey_id": "undock_navigate"},
            ],
        }
        w2_res = {
            "journeys": {
                "station_ui": _mk_jentry("station_ui", sim_id="rj-gm-1", sim_sec=15.0),
                "market_trade": _mk_jentry("market_trade", sim_id="rj-gm-2", sim_sec=20.0),
            },
            "server_log": specs[1]["server_log"],
            "client_logs": [os.path.join(specs[1]["out_dir"], "client_1.log")],
            "concurrent_clients_tested": 2,
            "log_errors": [],
            "unattributed_log_errors": [],
            "stale_errors": [],
            "driver_errors": [],
            "client_guards_off": True,
            "guard_hits_count": 0,
            "guard_hits_by_guard": {},
            "client_only_guard_hits": 0,
            "client_only_guard_hits_by_guard": {},
            "sim_time_injections": [
                {"injection_id": "rj-gm-1", "seconds": 15.0, "journey_id": "station_ui"},
                {"injection_id": "rj-gm-2", "seconds": 20.0, "journey_id": "market_trade"},
            ],
        }

        # Supply worker_runs out of order (worker_2 first) -> merged journeys must still preserve journey_list order!
        merged, rc = self.rj.merge_worker_results(
            out_dir=out_dir,
            journey_list=journeys,
            worker_specs=specs,
            worker_runs=[
                {"worker_id": "worker_2", "returncode": 0, "result": w2_res, "error": ""},
                {"worker_id": "worker_1", "returncode": 0, "result": w1_res, "error": ""},
            ],
            client_app_path=self.tmp,
            build_info={"build": "3698585", "version": "24.02"},
            requested_workers=2,
        )
        self.assertEqual(rc, 0)
        self.assertEqual(list(merged["journeys"].keys()), [j["id"] for j in journeys])
        self.assertTrue(merged["client_guards_off"])
        self.assertEqual(merged["concurrent_clients_tested"], 2)
        self.assertEqual(merged["parallel_workers"]["total_authenticated_clients"], 3)
        # Distinct workers' rj-gm-1 / rj-gm-2 must NOT collide during merge dedup: 12 + 30 + 15 + 20 = 77s
        self.assertEqual(merged["sim_time_injection_count"], 4)
        self.assertAlmostEqual(merged["total_sim_time_injected_sec"], 77.0)
        # Verify result.json serialized cleanly on disk with default=str
        disk_res = json.loads(Path(out_dir, "result.json").read_text(encoding="utf-8"))
        self.assertIn("Fleet", disk_res["journeys"]["launch_login"]["metrics"]["kv"])

        # Case 2: One worker has a failed journey -> exit code 1, passing journeys preserved
        w2_fail = json.loads(json.dumps(w2_res))
        w2_fail["journeys"]["market_trade"]["passed"] = False
        out_fail = os.path.join(self.tmp, "merged_fail")
        merged_fail, rc_fail = self.rj.merge_worker_results(
            out_dir=out_fail,
            journey_list=journeys,
            worker_specs=specs,
            worker_runs=[
                {"worker_id": "worker_1", "returncode": 0, "result": w1_res, "error": ""},
                {"worker_id": "worker_2", "returncode": 1, "result": w2_fail, "error": ""},
            ],
            client_app_path=self.tmp,
            build_info={"build": "3698585", "version": "24.02"},
            requested_workers=2,
        )
        self.assertEqual(rc_fail, 1)
        self.assertTrue(merged_fail["journeys"]["launch_login"]["passed"])
        self.assertTrue(merged_fail["journeys"]["station_ui"]["passed"])
        self.assertFalse(merged_fail["journeys"]["market_trade"]["passed"])

        # Case 3: One worker reports log_errors (rc=2) -> merged exit code is 2
        w2_logerr = json.loads(json.dumps(w2_res))
        w2_logerr["log_errors"] = ["EXCEPTION in market_trade"]
        out_logerr = os.path.join(self.tmp, "merged_logerr")
        merged_le, rc_le = self.rj.merge_worker_results(
            out_dir=out_logerr,
            journey_list=journeys,
            worker_specs=specs,
            worker_runs=[
                {"worker_id": "worker_1", "returncode": 0, "result": w1_res, "error": ""},
                {"worker_id": "worker_2", "returncode": 2, "result": w2_logerr, "error": ""},
            ],
            client_app_path=self.tmp,
            build_info={"build": "3698585", "version": "24.02"},
            requested_workers=2,
        )
        self.assertEqual(rc_le, 2)
        self.assertEqual(merged_le["log_errors"], ["EXCEPTION in market_trade"])

        # Case 4: One worker crashes without result.json -> its journeys fail closed, sibling results preserved
        out_crash = os.path.join(self.tmp, "merged_crash")
        merged_cr, rc_cr = self.rj.merge_worker_results(
            out_dir=out_crash,
            journey_list=journeys,
            worker_specs=specs,
            worker_runs=[
                {"worker_id": "worker_1", "returncode": 0, "result": w1_res, "error": ""},
                {"worker_id": "worker_2", "returncode": -9, "result": None, "error": "worker_2 killed"},
            ],
            client_app_path=self.tmp,
            build_info={"build": "3698585", "version": "24.02"},
            requested_workers=2,
        )
        self.assertEqual(rc_cr, 1)
        self.assertFalse(merged_cr["client_guards_off"])
        self.assertTrue(merged_cr["journeys"]["launch_login"]["passed"])
        self.assertFalse(merged_cr["journeys"]["station_ui"]["passed"])
        self.assertFalse(merged_cr["journeys"]["market_trade"]["passed"])
        self.assertTrue(merged_cr["driver_errors"])

    def test_finalize_journey_run_serializes_non_json_values_via_default_str(self):
        srv_log = os.path.join(self.tmp, "srv.log")
        cli_log = os.path.join(self.tmp, "cli.log")
        Path(srv_log).write_text("INFO clean\n", encoding="utf-8")
        Path(cli_log).write_text("[EVOMU_JOURNEY_START] id=mail_notifications\n[EVOMU_JOURNEY_END] id=mail_notifications\n", encoding="utf-8")

        res, rc = self.rj.finalize_journey_run(
            out_dir=self.tmp,
            journey_list=[{"id": "mail_notifications", "title": "Mail"}],
            server_log_path=srv_log,
            client_logs=[cli_log],
            client_app_path=self.tmp,
            build_info={"build": "3698585", "version": "24.02"},
            concurrent_clients_tested=1,
            should_launch_real_client=True,
            real_outcomes={
                "mail_notifications": {
                    "passed": True,
                    "bridge_verified": True,
                    "real_client_verified": True,
                    "metrics": {"calendar_event": _NonJsonKeyVal(700001, "Fleet Briefing")},
                    "client_guards_off": True,
                    "guard_hits": [],
                }
            },
            bridge_outcomes={},
        )
        self.assertEqual(rc, 0)
        written = json.loads(Path(self.tmp, "result.json").read_text(encoding="utf-8"))
        self.assertIn("Fleet Briefing", written["journeys"]["mail_notifications"]["metrics"]["calendar_event"])
        self.assertTrue(res["journeys"]["mail_notifications"]["passed"])

    def test_run_parallel_workers_end_to_end_subprocesses_and_cleanup(self):
        fake_worker_script = os.path.join(self.tmp, "fake_worker.py")
        Path(fake_worker_script).write_text(
            textwrap.dedent(
                """\
                import argparse, json, os, sys, time
                ap = argparse.ArgumentParser()
                ap.add_argument("--out", required=True)
                ap.add_argument("--only", default="")
                ap.add_argument("--worker-id", default="")
                ap.add_argument("--stage-root", default="")
                ap.add_argument("--settings-profile", default="")
                ap.add_argument("--allocated-ports", default="")
                ap.add_argument("--silent", action="store_true")
                args, _ = ap.parse_known_args()
                os.makedirs(args.out, exist_ok=True)
                jids = [j for j in args.only.split(",") if j]
                fail_jid = os.environ.get("TEST_FAIL_JOURNEY", "")
                journeys = {}
                for jid in jids:
                    ok = (jid != fail_jid)
                    journeys[jid] = {
                        "passed": ok,
                        "title": jid,
                        "bridge_verified": ok,
                        "real_client_verified": ok,
                        "client_app_present": True,
                        "log_errors": [],
                        "traceback": None if ok else "forced failure",
                        "rpcs_sent": [],
                        "metrics": {
                            "worker_id": args.worker_id,
                            "stage_root": args.stage_root,
                            "settings_profile": args.settings_profile,
                            "allocated_ports": args.allocated_ports,
                            "parallel_env": os.environ.get("EVOMU_PARALLEL_WORKER", ""),
                            "guards_off_env": os.environ.get("EVOMU_DISABLE_SERVER_GUARDS", ""),
                            "silent": args.silent,
                        },
                        "screenshot": None,
                        "client_log_excerpt": [],
                        "server_log_excerpt": [],
                        "evidence": "ok" if ok else "forced failure",
                        "client_guards_off": True,
                        "guard_hits_count": 0,
                        "guard_hits_by_guard": {},
                        "client_only_guard_hits": 0,
                        "client_only_guard_hits_by_guard": {},
                        "sim_time_injected_sec": 0.0,
                        "sim_time_injection_count": 0,
                        "sim_time_injections": [],
                    }
                srv_log = os.path.join(args.out, "server.log")
                with open(srv_log, "w", encoding="utf-8") as sf:
                    sf.write("INFO worker=%s\\n" % args.worker_id)
                res = {
                    "journeys": journeys,
                    "server_log": srv_log,
                    "client_logs": [],
                    "concurrent_clients_tested": 1,
                    "log_errors": [],
                    "unattributed_log_errors": [],
                    "stale_errors": [],
                    "driver_errors": [],
                    "client_guards_off": True,
                    "guard_hits_count": 0,
                    "guard_hits_by_guard": {},
                    "client_only_guard_hits": 0,
                    "client_only_guard_hits_by_guard": {},
                    "sim_time_injections": [],
                }
                with open(os.path.join(args.out, "result.json"), "w", encoding="utf-8") as rf:
                    json.dump(res, rf, indent=2)
                sys.exit(0 if all(v["passed"] for v in journeys.values()) else 1)
                """
            ),
            encoding="utf-8",
        )

        journeys = [{"id": "j1"}, {"id": "j2"}, {"id": "j3"}, {"id": "j4"}, {"id": "j5"}]
        journeys_file = os.path.join(self.tmp, "journeys.json")
        Path(journeys_file).write_text(json.dumps({"journeys": journeys}), encoding="utf-8")

        fake_args = types.SimpleNamespace(
            journeys=journeys_file,
            host="127.0.0.1",
            client_app=self.tmp,
            client_login="demo:demo-secret",
            auto_select_character=90000001,
            client_wait=30.0,
            server_bin="",
            launch_real_client=False,
            skip_real_client=False,
            bridge_harness_test=False,
            silent=True,
            workers=3,
        )

        out_ok = os.path.join(self.tmp, "e2e_ok")
        specs = self.rj.build_worker_plan(out_dir=out_ok, journey_list=journeys, workers=3)
        res_ok, rc_ok = self.rj.run_parallel_workers(
            args=fake_args,
            out_dir=out_ok,
            journey_list=journeys,
            worker_specs=specs,
            build_info={"build": "3698585", "version": "24.02"},
            script_path=fake_worker_script,
        )
        self.assertEqual(rc_ok, 0)
        self.assertEqual(list(res_ok["journeys"].keys()), ["j1", "j2", "j3", "j4", "j5"])
        self.assertTrue(res_ok["client_guards_off"])
        # Verify every worker saw EVOMU_PARALLEL_WORKER=1, distinct stage_root, settings_profile, and ports
        seen_ports = set()
        seen_profiles = set()
        seen_stages = set()
        for jid, jentry in res_ok["journeys"].items():
            m = jentry["metrics"]
            self.assertEqual(m["parallel_env"], "1", jid)
            self.assertEqual(m["guards_off_env"], "1", jid)
            self.assertTrue(m["silent"], jid)
            seen_profiles.add(m["settings_profile"])
            seen_stages.add(m["stage_root"])
            for p in m["allocated_ports"].split(","):
                seen_ports.add((m["worker_id"], int(p)))
        self.assertEqual(seen_profiles, {"evomu_w1", "evomu_w2", "evomu_w3"})
        self.assertEqual(len(seen_stages), 3)
        # All 15 port numbers across the 3 workers are distinct
        self.assertEqual(len({p for _, p in seen_ports}), 15)

        # Now force one journey to fail -> sibling shards still pass, overall exit code == 1
        out_fail = os.path.join(self.tmp, "e2e_fail")
        specs_fail = self.rj.build_worker_plan(out_dir=out_fail, journey_list=journeys, workers=3)
        with mock.patch.dict(os.environ, {"TEST_FAIL_JOURNEY": "j4"}):
            res_fail, rc_fail = self.rj.run_parallel_workers(
                args=fake_args,
                out_dir=out_fail,
                journey_list=journeys,
                worker_specs=specs_fail,
                build_info={"build": "3698585", "version": "24.02"},
                script_path=fake_worker_script,
            )
        self.assertEqual(rc_fail, 1)
        self.assertFalse(res_fail["journeys"]["j4"]["passed"])
        for ok_id in ("j1", "j2", "j3", "j5"):
            self.assertTrue(res_fail["journeys"][ok_id]["passed"], ok_id)

    def test_run_parallel_workers_cleans_up_children_on_interrupt(self):
        # Worker 1 sleeps until SIGTERM and writes a PID file; Worker 2 triggers an error/interrupt in wait()
        sleeper_script = os.path.join(self.tmp, "sleep_worker.py")
        Path(sleeper_script).write_text(
            textwrap.dedent(
                """\
                import argparse, os, time
                ap = argparse.ArgumentParser()
                ap.add_argument("--out", required=True)
                args, _ = ap.parse_known_args()
                os.makedirs(args.out, exist_ok=True)
                with open(os.path.join(args.out, "pid.txt"), "w", encoding="utf-8") as pf:
                    pf.write(str(os.getpid()))
                time.sleep(60)
                """
            ),
            encoding="utf-8",
        )
        journeys = [{"id": "j1"}, {"id": "j2"}]
        journeys_file = os.path.join(self.tmp, "j_int.json")
        Path(journeys_file).write_text(json.dumps({"journeys": journeys}), encoding="utf-8")
        out_dir = os.path.join(self.tmp, "e2e_int")
        specs = self.rj.build_worker_plan(out_dir=out_dir, journey_list=journeys, workers=2)
        fake_args = types.SimpleNamespace(
            journeys=journeys_file,
            host="127.0.0.1",
            client_app=self.tmp,
            client_login="demo:demo-secret",
            auto_select_character=90000001,
            client_wait=30.0,
            server_bin="",
            launch_real_client=False,
            skip_real_client=False,
            bridge_harness_test=False,
            silent=True,
            workers=2,
        )

        spawned_procs = []
        orig_popen = self.rj.subprocess.Popen

        def _tracking_popen(*a, **kw):
            p = orig_popen(*a, **kw)
            cmd_arg = a[0] if a else kw.get("args", ())
            if isinstance(cmd_arg, (list, tuple)) and sleeper_script in cmd_arg:
                orig_wait = p.wait

                def _interrupt_wait(*wa, **wkw):
                    if not wa and not wkw:
                        raise KeyboardInterrupt("simulated coordinator interrupt")
                    return orig_wait(*wa, **wkw)

                p.wait = _interrupt_wait
                spawned_procs.append(p)
            return p

        with mock.patch.object(self.rj.subprocess, "Popen", side_effect=_tracking_popen):
            with self.assertRaises(KeyboardInterrupt):
                self.rj.run_parallel_workers(
                    args=fake_args,
                    out_dir=out_dir,
                    journey_list=journeys,
                    worker_specs=specs,
                    build_info={"build": "3698585", "version": "24.02"},
                    script_path=sleeper_script,
                )

        self.assertEqual(len(spawned_procs), 2)
        for p in spawned_procs:
            self.assertIsNotNone(p.poll(), "worker subprocess must be terminated and reaped on interrupt")
            self.assertNotIn(p, self.rj._SPAWNED)

    def test_run_parallel_workers_unlinks_stale_result_json_on_worker_crash(self):
        # BF-02: Reusing an --out directory containing stale passing result.json must NOT leak stale passes
        # when a worker crashes before writing a fresh result.json.
        crash_on_w1_script = os.path.join(self.tmp, "crash_w1_worker.py")
        Path(crash_on_w1_script).write_text(
            textwrap.dedent(
                """\
                import argparse, json, os, sys
                ap = argparse.ArgumentParser()
                ap.add_argument("--out", required=True)
                ap.add_argument("--only", default="")
                ap.add_argument("--worker-id", default="")
                args, _ = ap.parse_known_args()
                if args.worker_id == "worker_1":
                    sys.stderr.write("simulated early crash before result.json\\n")
                    sys.exit(1)
                os.makedirs(args.out, exist_ok=True)
                jids = [j for j in args.only.split(",") if j]
                journeys = {}
                for jid in jids:
                    journeys[jid] = {
                        "passed": True,
                        "title": jid,
                        "bridge_verified": True,
                        "real_client_verified": True,
                        "client_app_present": True,
                        "log_errors": [],
                        "traceback": None,
                        "rpcs_sent": [],
                        "metrics": {},
                        "screenshot": None,
                        "client_log_excerpt": [],
                        "server_log_excerpt": [],
                        "evidence": "ok",
                        "client_guards_off": True,
                        "guard_hits_count": 0,
                        "guard_hits_by_guard": {},
                        "client_only_guard_hits": 0,
                        "client_only_guard_hits_by_guard": {},
                        "sim_time_injected_sec": 0.0,
                        "sim_time_injection_count": 0,
                        "sim_time_injections": [],
                    }
                srv_log = os.path.join(args.out, "server.log")
                with open(srv_log, "w", encoding="utf-8") as sf:
                    sf.write("INFO ok\\n")
                with open(os.path.join(args.out, "result.json"), "w", encoding="utf-8") as rf:
                    json.dump(
                        {
                            "journeys": journeys,
                            "server_log": srv_log,
                            "client_logs": [],
                            "concurrent_clients_tested": 1,
                            "log_errors": [],
                            "unattributed_log_errors": [],
                            "stale_errors": [],
                            "driver_errors": [],
                            "client_guards_off": True,
                            "guard_hits_count": 0,
                            "guard_hits_by_guard": {},
                            "client_only_guard_hits": 0,
                            "client_only_guard_hits_by_guard": {},
                            "sim_time_injections": [],
                        },
                        rf,
                    )
                sys.exit(0)
                """
            ),
            encoding="utf-8",
        )
        journeys = [{"id": "j_stale_1"}, {"id": "j_ok_2"}]
        journeys_file = os.path.join(self.tmp, "j_stale.json")
        Path(journeys_file).write_text(json.dumps({"journeys": journeys}), encoding="utf-8")
        out_dir = os.path.join(self.tmp, "reused_out")
        specs = self.rj.build_worker_plan(out_dir=out_dir, journey_list=journeys, workers=2)
        # Pre-seed a stale passing result.json for worker_1 from a prior run
        os.makedirs(specs[0]["out_dir"], exist_ok=True)
        Path(specs[0]["result_json"]).write_text(
            json.dumps(
                {
                    "journeys": {
                        "j_stale_1": {
                            "passed": True,
                            "title": "j_stale_1",
                            "bridge_verified": True,
                            "real_client_verified": True,
                            "evidence": "STALE_PASS_FROM_PRIOR_RUN",
                        }
                    },
                    "client_guards_off": True,
                    "log_errors": [],
                    "driver_errors": [],
                }
            ),
            encoding="utf-8",
        )
        fake_args = types.SimpleNamespace(
            journeys=journeys_file,
            host="127.0.0.1",
            client_app=self.tmp,
            client_login="demo:demo-secret",
            auto_select_character=90000001,
            client_wait=30.0,
            server_bin="",
            launch_real_client=False,
            skip_real_client=False,
            bridge_harness_test=False,
            silent=True,
            workers=2,
        )
        res, rc = self.rj.run_parallel_workers(
            args=fake_args,
            out_dir=out_dir,
            journey_list=journeys,
            worker_specs=specs,
            build_info={"build": "3698585", "version": "24.02"},
            script_path=crash_on_w1_script,
        )
        self.assertEqual(rc, 1)
        self.assertFalse(os.path.exists(specs[0]["result_json"]))
        self.assertFalse(res["journeys"]["j_stale_1"]["passed"])
        self.assertNotIn("STALE_PASS_FROM_PRIOR_RUN", str(res["journeys"]["j_stale_1"].get("evidence", "")))
        self.assertTrue(res["journeys"]["j_ok_2"]["passed"])
        self.assertTrue(res["driver_errors"])
        self.assertFalse(res["client_guards_off"])

    def test_main_cli_validation_for_workers_flag(self):
        journeys_file = os.path.join(self.tmp, "j.json")
        Path(journeys_file).write_text(json.dumps({"journeys": [{"id": "launch_login"}]}), encoding="utf-8")
        out_dir = os.path.join(self.tmp, "cli_out")

        for bad_argv in (
            ["--out", out_dir, "--journeys", journeys_file, "--workers", "0"],
            ["--out", out_dir, "--journeys", journeys_file, "--workers", "2", "--bridge-port", "26002"],
            ["--out", out_dir, "--journeys", journeys_file, "--workers", "2", "--xmpp-port", "5222"],
            ["--out", out_dir, "--journeys", journeys_file, "--workers", "2", "--server-log", os.path.join(self.tmp, "s.log")],
            ["--out", out_dir, "--journeys", journeys_file, "--workers", "2", "--bridge-harness-test"],
            ["--out", out_dir, "--journeys", journeys_file, "--workers", "2", "--allocated-ports", "26101,26102,26103,26104,26105"],
            ["--out", out_dir, "--journeys", journeys_file, "--allocated-ports", "10001,10002"],
            ["--out", out_dir, "--journeys", journeys_file, "--allocated-ports", "10001,10001,10003,10004,10005"],
            ["--out", out_dir, "--journeys", journeys_file, "--allocated-ports", "notaport,2,3,4,5"],
        ):
            with self.assertRaises(SystemExit) as ctx:
                self.rj.main(bad_argv)
            self.assertEqual(ctx.exception.code, 2, bad_argv)


class PlaytesterParallelSafetyGuardTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="evomu_pt_parallel_guard_")
        self.dest_png = Path(self.tmp) / "shot.png"

    def tearDown(self):
        import shutil

        shutil.rmtree(self.tmp, ignore_errors=True)

    def test_is_parallel_worker_mode_env_and_explicit_override(self):
        self.assertFalse(playtester.is_parallel_worker_mode(env={}))
        self.assertFalse(playtester.is_parallel_worker_mode(env={"EVOMU_PARALLEL_WORKER": "0"}))
        self.assertFalse(playtester.is_parallel_worker_mode(env={"EVOMU_PARALLEL_WORKER": "false"}))
        for truthy in ("1", "true", "TRUE", "yes", "on"):
            self.assertTrue(
                playtester.is_parallel_worker_mode(env={"EVOMU_PARALLEL_WORKER": truthy}),
                truthy,
            )
        # Explicit parallel_safe overrides env in both directions
        self.assertTrue(playtester.is_parallel_worker_mode(parallel_safe=True, env={}))
        self.assertFalse(
            playtester.is_parallel_worker_mode(parallel_safe=False, env={"EVOMU_PARALLEL_WORKER": "1"})
        )

    def test_quartz_mouse_click_blocked_in_parallel_mode_and_allowed_in_single_worker(self):
        # Blocked via EVOMU_PARALLEL_WORKER=1 without calling subprocess.run
        with mock.patch.dict(os.environ, {"EVOMU_PARALLEL_WORKER": "1"}, clear=False), \
                mock.patch.object(playtester.subprocess, "run") as m_run:
            with self.assertRaises(playtester.ParallelSafetyError) as ctx:
                playtester.quartz_mouse_click(100, 200)
            self.assertIn("CGEventPost", str(ctx.exception))
            m_run.assert_not_called()

        # Blocked via explicit parallel_safe=True even when env is unset
        with mock.patch.dict(os.environ, {}, clear=True), \
                mock.patch.object(playtester.subprocess, "run") as m_run:
            with self.assertRaises(playtester.ParallelSafetyError):
                playtester.quartz_mouse_click(100, 200, parallel_safe=True)
            m_run.assert_not_called()

        # Single-worker mode retains backward compatibility
        ok_proc = types.SimpleNamespace(returncode=0)
        with mock.patch.dict(os.environ, {}, clear=True), \
                mock.patch.object(playtester.os.path, "exists", return_value=True), \
                mock.patch.object(playtester.subprocess, "run", return_value=ok_proc) as m_run:
            self.assertTrue(playtester.quartz_mouse_click(100, 200))
            self.assertEqual(m_run.call_count, 1)

    def test_capture_window_screenshot_blocks_rect_fallback_in_parallel_mode(self):
        fake_win = {"id": 4242, "x": 10, "y": 20, "width": 1280, "height": 800, "onscreen": True}
        seen_cmds = []

        def _fail_window_id_only(cmd, **_kw):
            seen_cmds.append(list(cmd))
            if "-R" in cmd:
                Path(cmd[-1]).write_bytes(b"\x89PNG\r\n\x1a\nRECT")
                return types.SimpleNamespace(returncode=0, stdout="", stderr="")
            return types.SimpleNamespace(returncode=1, stdout="", stderr="window_id_failed")

        # Parallel mode via env var: screencapture -l fails -> MUST raise ParallelSafetyError, NEVER run -R
        with mock.patch.dict(os.environ, {"EVOMU_PARALLEL_WORKER": "1"}, clear=False), \
                mock.patch.object(playtester, "find_exefile_window", return_value=fake_win), \
                mock.patch.object(playtester.subprocess, "run", side_effect=_fail_window_id_only):
            with self.assertRaises(playtester.ParallelSafetyError) as ctx:
                playtester.capture_window_screenshot(self.dest_png, client_pid=1234)
            self.assertIn("screencapture -R", str(ctx.exception))
            self.assertTrue(any("-l" in c for c in seen_cmds))
            self.assertFalse(any("-R" in c for c in seen_cmds))

        # Parallel mode via explicit parallel_safe=True (env unset): also blocks -R
        seen_cmds.clear()
        with mock.patch.dict(os.environ, {}, clear=True), \
                mock.patch.object(playtester, "find_exefile_window", return_value=fake_win), \
                mock.patch.object(playtester.subprocess, "run", side_effect=_fail_window_id_only):
            with self.assertRaises(playtester.ParallelSafetyError):
                playtester.capture_window_screenshot(
                    self.dest_png, client_pid=1234, parallel_safe=True
                )
            self.assertFalse(any("-R" in c for c in seen_cmds))

        # Single-worker mode retains backward-compatible screencapture -R fallback
        seen_cmds.clear()
        with mock.patch.dict(os.environ, {}, clear=True), \
                mock.patch.object(playtester, "find_exefile_window", return_value=fake_win), \
                mock.patch.object(playtester, "_downscale_screenshot_if_needed", return_value=None), \
                mock.patch.object(playtester.subprocess, "run", side_effect=_fail_window_id_only):
            res = playtester.capture_window_screenshot(self.dest_png, client_pid=1234)
            self.assertTrue(res["ok"])
            self.assertEqual(res["mode"], "window_rect")
            self.assertTrue(any("-R" in c for c in seen_cmds))

    def test_capture_window_screenshot_allows_trinity_and_window_id_in_parallel_mode(self):
        fake_win = {"id": 5151, "x": 0, "y": 0, "width": 1280, "height": 800, "onscreen": False}

        # 1. Trinity SaveRenderTarget via rpc_client succeeds in parallel mode (even without client_pid)
        class _FakeRpc:
            def call(self, method, params=None, timeout=8.0):
                self.last = (method, params)
                Path(params["path"]).write_bytes(b"\x89PNG\r\n\x1a\nTRINITY")
                return {"ok": True, "mode": "trinity_backbuffer"}

        rpc = _FakeRpc()
        with mock.patch.dict(os.environ, {"EVOMU_PARALLEL_WORKER": "1"}, clear=False), \
                mock.patch.object(playtester, "_downscale_screenshot_if_needed", return_value=None):
            res_trinity = playtester.capture_window_screenshot(
                self.dest_png,
                client_pid=None,
                rpc_client=rpc,
            )
            self.assertTrue(res_trinity["ok"])
            self.assertEqual(res_trinity["mode"], "trinity_backbuffer")

        # 2. Per-window `screencapture -l <CGWindowID>` succeeds in parallel mode when client_pid is given
        png2 = Path(self.tmp) / "shot_wid.png"

        def _ok_window_id(cmd, **_kw):
            self.assertIn("-l", cmd)
            self.assertNotIn("-R", cmd)
            Path(cmd[-1]).write_bytes(b"\x89PNG\r\n\x1a\nWID")
            return types.SimpleNamespace(returncode=0, stdout="", stderr="")

        with mock.patch.dict(os.environ, {"EVOMU_PARALLEL_WORKER": "1"}, clear=False), \
                mock.patch.object(playtester, "find_exefile_window", return_value=fake_win), \
                mock.patch.object(playtester, "_downscale_screenshot_if_needed", return_value=None), \
                mock.patch.object(playtester.subprocess, "run", side_effect=_ok_window_id):
            res_wid = playtester.capture_window_screenshot(png2, client_pid=2345)
            self.assertTrue(res_wid["ok"])
            self.assertEqual(res_wid["mode"], "window_id")

        # 3. Missing or zero client_pid without working rpc_client in parallel mode raises ParallelSafetyError
        with mock.patch.dict(os.environ, {"EVOMU_PARALLEL_WORKER": "1"}, clear=False), \
                mock.patch.object(playtester, "find_exefile_window") as m_find:
            with self.assertRaises(playtester.ParallelSafetyError):
                playtester.capture_window_screenshot(Path(self.tmp) / "no_pid.png", client_pid=None)
            with self.assertRaises(playtester.ParallelSafetyError):
                playtester.capture_window_screenshot(Path(self.tmp) / "zero_pid.png", client_pid=0)
            m_find.assert_not_called()

        # 4. bring_foreground=True and focus_exefile_window raise ParallelSafetyError in parallel mode
        with mock.patch.dict(os.environ, {"EVOMU_PARALLEL_WORKER": "1"}, clear=False), \
                mock.patch.object(playtester.subprocess, "run") as m_run:
            with self.assertRaises(playtester.ParallelSafetyError):
                playtester.capture_window_screenshot(
                    Path(self.tmp) / "fg.png", client_pid=2345, bring_foreground=True
                )
            with self.assertRaises(playtester.ParallelSafetyError):
                playtester.focus_exefile_window(2345)
            m_run.assert_not_called()

    def test_build_client_launch_and_runner_enforce_parallel_safety(self):
        root = Path(self.tmp)
        exe = root / "bin64" / "exefile"
        exe.parent.mkdir(parents=True, exist_ok=True)
        exe.write_text("#!/bin/sh\n", encoding="utf-8")
        cfg = root / "cfg.json"
        cfg.write_text("{}", encoding="utf-8")

        env_par, cmd_par = playtester.build_client_launch_env_and_cmd(
            exe,
            root,
            cfg,
            root / "logs",
            macho_port=26100,
            gateway_port=26105,
            rpc_port=26199,
            sso_token="tok",
            foreground=False,
            settings_profile="evomu_w3",
            parallel_safe=True,
            base_env={},
            platform_name="darwin",
        )
        self.assertEqual(env_par.get("EVOMU_PARALLEL_WORKER"), "1")
        self.assertEqual(env_par.get("EVOMU_BACKGROUND_MODE"), "order_out")
        self.assertEqual(env_par.get("EVOMU_SETTINGS_PROFILE"), "evomu_w3")
        self.assertIn("/settingsprofile=evomu_w3", cmd_par)

        # Inherited EVOMU_PARALLEL_WORKER / EVOMU_SETTINGS_PROFILE are cleared when disabled/empty
        env_single, cmd_single = playtester.build_client_launch_env_and_cmd(
            exe,
            root,
            cfg,
            root / "logs",
            macho_port=26100,
            gateway_port=26105,
            rpc_port=26199,
            sso_token="tok",
            foreground=False,
            settings_profile="",
            parallel_safe=False,
            base_env={"EVOMU_PARALLEL_WORKER": "1", "EVOMU_SETTINGS_PROFILE": "evomu_w9"},
            platform_name="darwin",
        )
        self.assertNotIn("EVOMU_PARALLEL_WORKER", env_single)
        self.assertNotIn("EVOMU_SETTINGS_PROFILE", env_single)
        self.assertFalse(any(a.startswith("/settingsprofile=") for a in cmd_single))

        # foreground=True in parallel mode raises ParallelSafetyError
        with self.assertRaises(playtester.ParallelSafetyError):
            playtester.build_client_launch_env_and_cmd(
                exe,
                root,
                cfg,
                root / "logs",
                macho_port=26100,
                gateway_port=26105,
                rpc_port=26199,
                sso_token="tok",
                foreground=True,
                parallel_safe=True,
                base_env={},
                platform_name="darwin",
            )

        # parse_args exposes --parallel-safe and --settings-profile with safe defaults
        default_args = playtester.parse_args([])
        self.assertFalse(default_args.parallel_safe)
        self.assertEqual(default_args.settings_profile, "")
        par_args = playtester.parse_args(["--parallel-safe", "--settings-profile", "evomu_w4"])
        self.assertTrue(par_args.parallel_safe)
        self.assertEqual(par_args.settings_profile, "evomu_w4")

        # PlaytesterRunner refuses --os-input-fallback in parallel-safe mode
        bad_args = playtester.parse_args(["--worktree", str(root), "--parallel-safe", "--os-input-fallback"])
        with self.assertRaises(playtester.ParallelSafetyError):
            playtester.PlaytesterRunner(bad_args)

        # ScenarioRunner._capture_failure_screenshot:
        # 1) BF-01: returns None cleanly when client_proc is None or already exited (e.g., start_client() failed)
        sr = object.__new__(playtester.ScenarioRunner)
        sr.args = types.SimpleNamespace(foreground=False, parallel_safe=True)
        sr.client_proc = None
        sr.rpc = None
        sr.screenshot_max_dim = 1024
        self.assertIsNone(sr._capture_failure_screenshot(root / "no_client_shot.png"))

        sr.client_proc = types.SimpleNamespace(pid=4321, poll=lambda: 1)
        self.assertIsNone(sr._capture_failure_screenshot(root / "exited_client_shot.png"))

        # 2) Still propagates ParallelSafetyError when foreground=True in parallel-safe mode
        sr.args = types.SimpleNamespace(foreground=True, parallel_safe=True)
        sr.client_proc = types.SimpleNamespace(pid=4321, poll=lambda: None)
        with self.assertRaises(playtester.ParallelSafetyError):
            sr._capture_failure_screenshot(root / "fail_shot.png")


if __name__ == "__main__":
    unittest.main()
