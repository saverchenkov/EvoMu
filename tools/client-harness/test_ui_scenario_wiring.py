#!/usr/bin/env python3
"""Unit tests for Step 4 UI scenario catalog wiring and dual-layer RPC+UI scorecard.

Covers:
  - All 6 existing UI scenario JSON files under `tools/client-harness/scenarios/`
    exist, parse, pass `ScenarioRunner` validation, total exactly 359 steps, and
    only reference action types / check keys / window targets actually supported by
    `playtester.py` and `evomu_playtester_hook.py`.
  - Canonical catalog mapping (`UI_SCENARIO_CATALOG`, `JOURNEY_UI_SCENARIO_MAP`)
    and selector resolution (`resolve_ui_scenario_specs`, `--only`, `--ui-scenario`).
  - Dual-layer scorecard semantics (`rpc_passed` + `ui_passed` -> `passed`, `status`,
    `ui_scenario`), backwards compatibility with `final_gate.py` & `parity_status.py`,
    and clean migration of legacy v1 `supervisor_journeys.json` files.
  - Atomic write (`write_scorecard_atomic`) and non-clobbering RPC <-> UI merges,
    including failure screenshot capture/retention on fail and clearing on pass.
  - Fail-closed behavior on corrupt scorecard JSON, missing/corrupt scenario JSON,
    missing step records, truncated step counts, and non-zero exit codes.
  - End-to-end `ScenarioRunner` wiring (per-scenario isolated SQLite, ephemeral ports,
    hidden-window `order_out` defaults, filtered subset execution, failure screenshots)
    and `run_journeys` `--scorecard` integration (plus Python 3.9 AST compliance).
"""

from __future__ import annotations

import ast
import contextlib
from importlib.machinery import SourceFileLoader
import importlib.util
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

HARNESS_DIR = Path(__file__).resolve().parent
REPO_ROOT = HARNESS_DIR.parent.parent
if str(HARNESS_DIR) not in sys.path:
    sys.path.insert(0, str(HARNESS_DIR))

import playtester  # noqa: E402
import ui_scenario_scorecard as usc  # noqa: E402


def _load_run_journeys_module():
    path = str(HARNESS_DIR / "run_journeys")
    loader = SourceFileLoader("evomu_run_journeys_w7", path)
    spec = importlib.util.spec_from_loader(loader.name, loader)
    assert spec is not None
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


def _make_steps(count: int, fail_at: int = 0) -> list:
    steps = []
    for idx in range(1, count + 1):
        ok = (fail_at == 0) or (idx < fail_at)
        steps.append({"step_index": idx, "step_id": "step_%d" % idx, "passed": ok})
        if fail_at and idx == fail_at:
            break
    return steps


def _extract_hook_supported_actions(hook_path: Path) -> set:
    """Parse `evomu_playtester_hook.py` AST to collect all handled/aliased action names."""
    tree = ast.parse(hook_path.read_text(encoding="utf-8"), filename=str(hook_path))
    actions = set()
    for node in ast.walk(tree):
        if isinstance(node, ast.Compare) and isinstance(node.left, ast.Name):
            if node.left.id in ("atype", "raw_atype"):
                for comp in node.comparators:
                    if isinstance(comp, ast.Constant) and isinstance(comp.value, str):
                        actions.add(comp.value)
                    elif isinstance(comp, (ast.Tuple, ast.List, ast.Set)):
                        for elt in comp.elts:
                            if isinstance(elt, ast.Constant) and isinstance(elt.value, str):
                                actions.add(elt.value)
    return actions


class TestAllSixUIScenariosAndCatalog(unittest.TestCase):
    def test_all_six_scenarios_exist_validate_and_total_359_steps(self):
        expected_map = {
            "launch_login": ("launch_login.json", "launch_login", 3, True),
            "station_ui": ("station_ui.json", "station_ui", 34, True),
            "undock_navigate": ("undock_navigate.json", "undock_navigate", 19, True),
            "missions": ("agent_missions_lp_store.json", "agent_missions_lp_store", 61, True),
            "pve_combat": ("combat_aftermath.json", "combat_aftermath", 108, True),
            "window_sweep": ("window_sweep.json", "window_and_showinfo_sweep", 134, False),
        }
        self.assertEqual(len(usc.UI_SCENARIO_CATALOG), 6)
        self.assertEqual(
            set(usc.JOURNEY_UI_SCENARIO_MAP.keys()),
            set(expected_map.keys()),
        )
        self.assertEqual(playtester.UI_SCENARIO_CATALOG, usc.UI_SCENARIO_CATALOG)
        self.assertEqual(playtester.JOURNEY_UI_SCENARIO_MAP, usc.JOURNEY_UI_SCENARIO_MAP)

        # Every JSON file in scenarios/ must be accounted for in the catalog.
        disk_files = sorted(p.name for p in usc.SCENARIOS_DIR.glob("*.json"))
        catalog_files = sorted(spec.filename for spec in usc.UI_SCENARIO_CATALOG)
        self.assertEqual(disk_files, catalog_files)

        total_steps = 0
        for spec in usc.UI_SCENARIO_CATALOG:
            fname, scen_id, exp_steps, is_canon = expected_map[spec.key]
            self.assertEqual(spec.filename, fname)
            self.assertEqual(spec.scenario_id, scen_id)
            self.assertEqual(spec.expected_steps, exp_steps)
            self.assertEqual(spec.is_canonical_journey, is_canon)
            self.assertEqual(usc.JOURNEY_UI_SCENARIO_MAP[spec.key], fname)

            spath = spec.resolve_path()
            self.assertTrue(spath.is_file(), f"Missing scenario JSON: {spath}")
            loaded = playtester.load_scenario_file(spath)
            self.assertEqual(loaded["id"], scen_id)
            self.assertEqual(len(loaded["steps"]), exp_steps)
            step_ids = [s["id"] for s in loaded["steps"]]
            self.assertEqual(len(step_ids), len(set(step_ids)), f"Duplicate step IDs in {fname}")
            total_steps += len(loaded["steps"])

        self.assertEqual(total_steps, 359)
        cat_res = usc.validate_catalog_files(loader=playtester.load_scenario_file)
        self.assertTrue(cat_res["ok"], cat_res["errors"])
        self.assertEqual(cat_res["scenario_count"], 6)
        self.assertEqual(cat_res["total_steps"], 359)

    def test_every_action_and_check_in_all_six_scenarios_is_supported_by_runner_and_hook(self):
        hook_actions = _extract_hook_supported_actions(HARNESS_DIR / "evomu_playtester_hook.py")
        cmd_map, _ = playtester.load_hook_open_window_tables()
        hook_cmd_methods = set(cmd_map.values())

        observed_actions = set()
        observed_checks = set()
        for spec in usc.UI_SCENARIO_CATALOG:
            loaded = playtester.load_scenario_file(spec.resolve_path())
            for step in loaded["steps"]:
                act = step["action"]
                raw_type = str(act.get("type") or "").strip()
                canon_type = playtester._canonicalize_action_type(raw_type, bool(act.get("target")))
                observed_actions.add(canon_type)
                self.assertIn(
                    canon_type,
                    playtester._SCENARIO_ALLOWED_ACTIONS,
                    f"{spec.filename} step {step['id']}: {canon_type!r} not in _SCENARIO_ALLOWED_ACTIONS",
                )
                self.assertIn(
                    canon_type,
                    hook_actions,
                    f"{spec.filename} step {step['id']}: {canon_type!r} not handled in evomu_playtester_hook.py",
                )
                if canon_type == "open_window":
                    raw_tgt = str(act.get("target") or "").strip()
                    norm_tgt = playtester._normalize_window_target_key(raw_tgt)
                    self.assertTrue(
                        (norm_tgt in cmd_map) or (raw_tgt in hook_cmd_methods),
                        f"{spec.filename} step {step['id']}: unknown open_window target {raw_tgt!r}",
                    )
                for chk_k in (step.get("checks") or {}).keys():
                    observed_checks.add(chk_k)
                    self.assertIn(chk_k, playtester._SCENARIO_ALLOWED_CHECK_KEYS)
                for chk_k in ((step.get("wait_until") or {}).get("checks") or {}).keys():
                    observed_checks.add(chk_k)
                    self.assertIn(chk_k, playtester._SCENARIO_ALLOWED_CHECK_KEYS)

        self.assertGreaterEqual(len(observed_actions), 20)
        self.assertGreaterEqual(len(observed_checks), 20)

    def test_selector_resolution_handles_keys_ids_filenames_and_rejects_unknown(self):
        all_specs = usc.resolve_ui_scenario_specs()
        self.assertEqual([s.key for s, _ in all_specs], [s.key for s in usc.UI_SCENARIO_CATALOG])

        subset = usc.resolve_ui_scenario_specs(
            only=["combat_aftermath,station_ui.json", "window_and_showinfo_sweep", "missions"]
        )
        # Deterministic catalog ordering regardless of input order
        self.assertEqual(
            [s.key for s, _ in subset],
            ["station_ui", "missions", "pve_combat", "window_sweep"],
        )

        with self.assertRaises(ValueError):
            usc.resolve_ui_scenario_specs(only=["launch_login", "nonexistent_scenario"])


class TestDualLayerScorecardSemanticsAndLegacyMigration(unittest.TestCase):
    def test_combined_status_truth_table_is_fail_closed_and_backwards_compatible(self):
        cases = [
            # (rpc_passed, ui_passed, rpc_errs, ui_errs) -> (passed, status, ui_scenario)
            ((None, None, [], []), (False, "not_run", False)),
            ((True, None, [], []), (True, "rpc_only_pass", False)),
            ((False, None, [], []), (False, "rpc_fail", False)),
            ((True, None, ["err"], []), (False, "rpc_fail", False)),
            ((None, True, [], []), (True, "ui_only_pass", True)),
            ((None, False, [], []), (False, "ui_fail", False)),
            ((None, True, [], ["err"]), (False, "ui_fail", False)),
            ((True, True, [], []), (True, "passed", True)),
            ((True, False, [], []), (False, "ui_fail", False)),
            ((False, True, [], []), (False, "rpc_fail", True)),
            ((False, False, [], []), (False, "failed", False)),
            ((True, True, ["rpc_err"], []), (False, "rpc_fail", True)),
            ((True, True, [], ["ui_err"]), (False, "ui_fail", False)),
            ((True, True, ["rpc_err"], ["ui_err"]), (False, "failed", False)),
        ]
        for args_tuple, expected in cases:
            got = usc.compute_combined_status(*args_tuple)
            self.assertEqual(got, expected, f"Mismatch for {args_tuple!r}: got {got!r}")

    def test_legacy_v1_supervisor_journeys_migrates_cleanly_without_losing_data(self):
        legacy_sha = "585ec6e6116511fd688028eadb029deb6a25e2bb"
        legacy_scenarios = {}
        for idx, jid in enumerate(usc.CANONICAL_JOURNEY_IDS):
            is_pass = idx < 18
            legacy_scenarios[jid] = {
                "passed": is_pass,
                "real": True,
                "git_sha": legacy_sha,
                "client_version": "24.02",
                "client_build": 3698585,
                "ui_scenario": False,
                "log_errors": [] if is_pass else [f"Traceback in {jid}"],
                "result_dir": "/tmp/legacy_run",
                "worker_id": f"worker_{(idx % 3) + 1}",
                "client_guards_off": True,
                "guard_hits_count": 0,
                "evidence": f"rpcs=5 for {jid}",
            }
        legacy_doc = {
            "schema_version": 1,
            "stage": "interim_smoke",
            "git_sha": legacy_sha,
            "client_version": "24.02",
            "client_build": 3698585,
            "real": True,
            "client_guards_off": True,
            "recorded_at": "2026-12-04T23:54:21Z",
            "result_dir": "/tmp/legacy_run",
            "log_errors": [f"Traceback in {jid}" for jid in usc.CANONICAL_JOURNEY_IDS[18:]]
            + ["Global unattributed warning"],
            "smoke_required": list(usc.SMOKE_REQUIRED_JOURNEY_IDS),
            "baseline_summary": {
                "total_journeys": 29,
                "passed_count": 18,
                "failed_count": 11,
                "verified_closed_issues": [1707, 1708],
            },
            "scenarios": legacy_scenarios,
            "journeys": dict(legacy_scenarios),
        }
        migrated = usc.normalize_scorecard_doc(legacy_doc)
        self.assertEqual(migrated["coverage_summary"]["rpc_passed"], 18)
        self.assertEqual(migrated["coverage_summary"]["rpc_total"], 29)
        self.assertEqual(migrated["coverage_summary"]["ui_passed"], 0)
        self.assertEqual(migrated["coverage_summary"]["ui_total"], 6)
        self.assertEqual(migrated["coverage_summary"]["ui_steps_passed"], 0)
        self.assertEqual(migrated["coverage_summary"]["ui_steps_total"], 359)
        self.assertEqual(
            migrated["coverage_summary"]["formatted"],
            "rpc_passed: 18/29, ui_passed: 0/6 (0/359 steps)",
        )
        # Preserves custom baseline_summary fields and unattributed legacy top-level errors
        self.assertEqual(migrated["baseline_summary"]["verified_closed_issues"], [1707, 1708])
        self.assertIn("Global unattributed warning", migrated["rpc_run_log_errors"])
        self.assertIn("Global unattributed warning", migrated["log_errors"])

        ll = migrated["journeys"]["launch_login"]
        self.assertIs(ll["rpc_passed"], True)
        self.assertIsNone(ll["ui_passed"])
        self.assertIs(ll["passed"], True)
        self.assertEqual(ll["status"], "rpc_only_pass")
        self.assertIs(ll["ui_scenario"], False)
        self.assertEqual(ll["ui_scenario_file"], "launch_login.json")
        self.assertEqual(ll["ui_steps_total"], 3)
        self.assertEqual(ll["rpc_commit"], legacy_sha)
        self.assertEqual(ll["worker_id"], "worker_1")

    def test_backwards_compatibility_with_final_gate_and_parity_status_readers(self):
        scripts_dir = REPO_ROOT / ".agents" / "skills" / "evomu-adversarial-review" / "scripts"
        parity_dir = scripts_dir / "parity"
        if not (scripts_dir / "final_gate.py").is_file():
            self.skipTest("final_gate.py not available in checkout")

        for p in (str(scripts_dir), str(parity_dir)):
            if p not in sys.path:
                sys.path.insert(0, p)
        import final_gate  # type: ignore  # noqa: E402
        import parity_status  # type: ignore  # noqa: E402

        with tempfile.TemporaryDirectory() as td:
            repo_dir = Path(td) / "repo"
            repo_dir.mkdir(parents=True, exist_ok=True)
            (repo_dir / "README.md").write_text("test\n", encoding="utf-8")
            subprocess.run(["git", "init", "-q"], cwd=str(repo_dir), check=True)
            subprocess.run(["git", "config", "user.email", "test@example.com"], cwd=str(repo_dir), check=True)
            subprocess.run(["git", "config", "user.name", "Test"], cwd=str(repo_dir), check=True)
            subprocess.run(["git", "add", "README.md"], cwd=str(repo_dir), check=True)
            subprocess.run(["git", "commit", "-q", "-m", "init"], cwd=str(repo_dir), check=True)
            head_sha = usc.detect_git_head(repo_dir)
            self.assertTrue(head_sha)

            sc_path = Path(td) / "supervisor_journeys.json"
            rpc_res = {
                "client_version": "V24.02",
                "client_build": 3698585,
                "client_guards_off": True,
                "journeys": {
                    jid: {
                        "passed": True,
                        "real_client_verified": True,
                        "log_errors": [],
                        "evidence": f"rpc ok {jid}",
                    }
                    for jid in usc.SMOKE_REQUIRED_JOURNEY_IDS
                },
            }
            usc.update_scorecard_from_rpc_result(
                sc_path,
                rpc_res,
                result_dir=td,
                git_sha=head_sha,
                real=True,
            )

            # Interim smoke accepts RPC-only pass; full_z6 requires UI scenarios.
            fg_interim = final_gate.evaluate_supervisor_journeys(
                str(repo_dir),
                attestation_path=str(sc_path),
                start_ini_path="",
                required_stage="interim_smoke",
            )
            self.assertTrue(fg_interim["passed"], fg_interim)
            self.assertEqual(fg_interim["passed_count"], 7)

            fg_z6 = final_gate.evaluate_supervisor_journeys(
                str(repo_dir),
                attestation_path=str(sc_path),
                start_ini_path="",
                required_stage="full_z6",
            )
            self.assertFalse(fg_z6["passed"])

            # Now merge UI scenarios including standalone window_sweep -> final_gate & parity_status stay clean!
            ui_res = {
                "client_version": "V24.02",
                "client_build": 3698585,
                "server_commit": head_sha,
                "log_errors": [],
                "journeys": {
                    "launch_login": {
                        "passed": True,
                        "ui_scenario": True,
                        "log_errors": [],
                        "steps": _make_steps(3),
                        "ui_steps_total": 3,
                        "failure": None,
                        "evidence": "launch_login UI ok",
                    },
                    "window_and_showinfo_sweep": {
                        "passed": True,
                        "ui_scenario": True,
                        "log_errors": [],
                        "steps": _make_steps(134),
                        "ui_steps_total": 134,
                        "failure": None,
                        "evidence": "window_sweep UI ok",
                    },
                },
            }
            usc.update_scorecard_from_ui_result(
                sc_path,
                ui_res,
                result_dir=td,
                git_sha=head_sha,
                real=True,
            )

            fg_after = final_gate.evaluate_supervisor_journeys(
                str(repo_dir),
                attestation_path=str(sc_path),
                start_ini_path="",
                required_stage="interim_smoke",
            )
            self.assertTrue(fg_after["passed"], fg_after)

            sb = parity_status.load_supervisor_journey_scoreboard(
                journeys_path=str(sc_path),
                start_ini_path="",
            )
            self.assertEqual(len(sb["passed_journeys"]), 7)
            self.assertNotIn("window_sweep", sb["passed_journeys"])


class TestAtomicNonClobberingMergeAndScreenshots(unittest.TestCase):
    def test_atomic_write_uses_temp_file_and_preserves_existing_on_error(self):
        with tempfile.TemporaryDirectory() as td:
            target = Path(td) / "nested" / "supervisor_journeys.json"
            doc1 = usc.make_empty_scorecard()
            doc1["git_sha"] = "1111111"
            usc.write_scorecard_atomic(target, doc1)
            self.assertTrue(target.is_file())
            self.assertEqual(list(target.parent.glob("*.tmp")), [])
            self.assertEqual(json.loads(target.read_text(encoding="utf-8"))["git_sha"], "1111111")

            # Simulate mid-write failure before os.replace -> original file intact, no stray .tmp files!
            with mock.patch.object(os, "replace", side_effect=OSError("simulated disk error")):
                doc2 = dict(doc1, git_sha="2222222")
                with self.assertRaises(OSError):
                    usc.write_scorecard_atomic(target, doc2)
            self.assertEqual(list(target.parent.glob("*.tmp")), [])
            self.assertEqual(json.loads(target.read_text(encoding="utf-8"))["git_sha"], "1111111")

    def test_bidirectional_non_clobbering_merges_and_screenshot_lifecycle(self):
        with tempfile.TemporaryDirectory() as td:
            sc_path = Path(td) / "supervisor_journeys.json"

            # Step 1: RPC sweep runs all 29 journeys (25 pass, 4 fail)
            rpc_journeys = {}
            for idx, jid in enumerate(usc.CANONICAL_JOURNEY_IDS):
                ok = idx < 25
                rpc_journeys[jid] = {
                    "passed": ok,
                    "real_client_verified": ok,
                    "log_errors": [] if ok else [f"rpc err {jid}"],
                    "evidence": f"rpc_run_1 {jid}",
                }
            d1 = usc.update_scorecard_from_rpc_result(
                sc_path,
                {
                    "client_version": "V24.02",
                    "client_build": 3698585,
                    "journeys": rpc_journeys,
                },
                result_dir=f"{td}/rpc_1",
                git_sha="aaaaaaa1111111",
                recorded_at="2026-12-05T01:00:00Z",
                real=True,
            )
            self.assertEqual(d1["coverage_summary"]["rpc_passed"], 25)
            self.assertEqual(d1["coverage_summary"]["ui_passed"], 0)
            self.assertEqual(
                d1["coverage_summary"]["formatted"],
                "rpc_passed: 25/29, ui_passed: 0/6 (0/359 steps)",
            )

            # Step 2: UI sweep runs all 6 UI scenarios: 5 pass, pve_combat fails at step 42 with screenshot
            fail_shot = f"{td}/ui_1/combat_aftermath/failure_step_42_fire_gun_1.png"
            ui_run_1 = {
                "client_version": "V24.02",
                "client_build": 3698585,
                "server_commit": "bbbbbbb2222222",
                "log_errors": [],
                "journeys": {
                    "launch_login": {
                        "passed": True,
                        "ui_scenario": True,
                        "log_errors": [],
                        "steps": _make_steps(3),
                        "ui_steps_total": 3,
                        "failure": None,
                        "evidence": "launch ok",
                    },
                    "station_ui": {
                        "passed": True,
                        "ui_scenario": True,
                        "log_errors": [],
                        "steps": _make_steps(34),
                        "ui_steps_total": 34,
                        "failure": None,
                        "evidence": "station ok",
                    },
                    "undock_navigate": {
                        "passed": True,
                        "ui_scenario": True,
                        "log_errors": [],
                        "steps": _make_steps(19),
                        "ui_steps_total": 19,
                        "failure": None,
                        "evidence": "undock ok",
                    },
                    "agent_missions_lp_store": {
                        "passed": True,
                        "ui_scenario": True,
                        "log_errors": [],
                        "steps": _make_steps(61),
                        "ui_steps_total": 61,
                        "failure": None,
                        "evidence": "missions ok",
                    },
                    "combat_aftermath": {
                        "passed": False,
                        "ui_scenario": True,
                        "log_errors": [],
                        "steps": _make_steps(108, fail_at=42),
                        "ui_steps_total": 108,
                        "failure": {
                            "step_index": 42,
                            "step_id": "fire_gun_1",
                            "failed_check": "rpc_sent",
                            "reason": "missing dogmaIM.Activate",
                            "screenshot": fail_shot,
                        },
                        "evidence": "FAILED at fire_gun_1",
                    },
                    "window_and_showinfo_sweep": {
                        "passed": True,
                        "ui_scenario": True,
                        "log_errors": [],
                        "steps": _make_steps(134),
                        "ui_steps_total": 134,
                        "failure": None,
                        "evidence": "window sweep ok",
                    },
                },
            }
            d2 = usc.update_scorecard_from_ui_result(
                sc_path,
                ui_run_1,
                result_dir=f"{td}/ui_1",
                git_sha="bbbbbbb2222222",
                recorded_at="2026-12-05T02:00:00Z",
                expected_catalog_keys=[s.key for s in usc.UI_SCENARIO_CATALOG],
                returncode=1,
                real=True,
            )

            # RPC counts completely preserved; UI shows 5/6 and 292/359 steps (3+34+19+61+41+134)
            self.assertEqual(d2["coverage_summary"]["rpc_passed"], 25)
            self.assertEqual(d2["coverage_summary"]["ui_passed"], 5)
            self.assertEqual(d2["coverage_summary"]["ui_steps_passed"], 292)
            self.assertEqual(d2["coverage_summary"]["ui_steps_total"], 359)
            self.assertEqual(
                d2["coverage_summary"]["formatted"],
                "rpc_passed: 25/29, ui_passed: 5/6 (292/359 steps)",
            )
            # Combined pve_combat MUST fail closed because UI failed even though RPC passed!
            pve = d2["journeys"]["pve_combat"]
            self.assertIs(pve["rpc_passed"], True)
            self.assertEqual(pve["rpc_commit"], "aaaaaaa1111111")
            self.assertEqual(pve["rpc_last_run_at"], "2026-12-05T01:00:00Z")
            self.assertIs(pve["ui_passed"], False)
            self.assertEqual(pve["ui_commit"], "bbbbbbb2222222")
            self.assertEqual(pve["ui_last_run_at"], "2026-12-05T02:00:00Z")
            self.assertEqual(pve["ui_steps_passed"], 41)
            self.assertEqual(pve["ui_steps_total"], 108)
            self.assertEqual(pve["ui_failure_screenshots"], [fail_shot])
            self.assertIs(pve["passed"], False)
            self.assertEqual(pve["status"], "ui_fail")
            self.assertIs(pve["ui_scenario"], False)
            self.assertEqual(d2["coverage_summary"]["combined_journeys_passed"], 24)
            # UI ran at bbbbbbb2222222 while RPC ran at aaaaaaa1111111 -> rpc_stale, not same-commit dual_verified
            self.assertEqual(d2["journeys"]["launch_login"]["status"], "rpc_stale")
            self.assertEqual(d2["coverage_summary"]["dual_verified_journeys"], 0)

            # Standalone window_sweep is tracked in scenarios & ui_scenarios, not in the 29 journeys
            self.assertNotIn("window_sweep", d2["journeys"])
            self.assertEqual(len(d2["journeys"]), 29)
            self.assertIn("window_sweep", d2["scenarios"])
            self.assertIn("window_sweep", d2["ui_scenarios"])
            self.assertIs(d2["ui_scenarios"]["window_sweep"]["ui_passed"], True)
            self.assertEqual(d2["ui_scenarios"]["window_sweep"]["ui_steps_passed"], 134)

            # Step 3: Partial RPC re-run on pve_combat + mail_notifications must NOT clobber UI fields or window_sweep!
            d3 = usc.update_scorecard_from_rpc_result(
                sc_path,
                {
                    "client_version": "V24.02",
                    "client_build": 3698585,
                    "journeys": {
                        "pve_combat": {
                            "passed": True,
                            "real_client_verified": True,
                            "log_errors": [],
                            "evidence": "rpc_run_2 pve_combat",
                        },
                        "mail_notifications": {
                            "passed": True,
                            "real_client_verified": True,
                            "log_errors": [],
                            "evidence": "rpc_run_2 mail_notifications",
                        },
                    },
                },
                result_dir=f"{td}/rpc_2",
                git_sha="ccccccc3333333",
                recorded_at="2026-12-05T03:00:00Z",
                real=True,
            )
            self.assertEqual(d3["coverage_summary"]["rpc_passed"], 26)
            self.assertEqual(d3["coverage_summary"]["ui_passed"], 5)
            pve3 = d3["journeys"]["pve_combat"]
            self.assertIs(pve3["rpc_passed"], True)
            self.assertEqual(pve3["rpc_commit"], "ccccccc3333333")
            self.assertIs(pve3["ui_passed"], False)
            self.assertEqual(pve3["ui_commit"], "bbbbbbb2222222")
            self.assertEqual(pve3["ui_failure_screenshots"], [fail_shot])
            self.assertIs(pve3["passed"], False)
            self.assertIs(d3["ui_scenarios"]["window_sweep"]["ui_passed"], True)

            # Step 4: Re-run pve_combat UI scenario cleanly -> clears failure screenshots & flips combined passed=True!
            d4 = usc.update_scorecard_from_ui_result(
                sc_path,
                {
                    "client_version": "V24.02",
                    "client_build": 3698585,
                    "server_commit": "ddddddd4444444",
                    "log_errors": [],
                    "journeys": {
                        "combat_aftermath": {
                            "passed": True,
                            "ui_scenario": True,
                            "log_errors": [],
                            "steps": _make_steps(108),
                            "ui_steps_total": 108,
                            "failure": None,
                            "evidence": "combat_aftermath passed cleanly",
                        }
                    },
                },
                result_dir=f"{td}/ui_2",
                git_sha="ddddddd4444444",
                recorded_at="2026-12-05T04:00:00Z",
                expected_catalog_keys=["pve_combat"],
                returncode=0,
                real=True,
            )
            pve4 = d4["journeys"]["pve_combat"]
            self.assertIs(pve4["rpc_passed"], True)
            self.assertIs(pve4["ui_passed"], True)
            self.assertIs(pve4["passed"], True)
            # RPC was on ccccccc3333333 while UI was on ddddddd4444444 -> rpc_stale with ui_scenario=True!
            self.assertEqual(pve4["status"], "rpc_stale")
            self.assertIs(pve4["ui_scenario"], True)
            self.assertEqual(pve4["ui_steps_passed"], 108)
            self.assertEqual(pve4["ui_steps_total"], 108)
            self.assertEqual(pve4["ui_failure_screenshots"], [])
            self.assertEqual(d4["coverage_summary"]["ui_passed"], 6)
            self.assertEqual(d4["coverage_summary"]["ui_steps_passed"], 359)
            self.assertEqual(d4["coverage_summary"]["ui_steps_total"], 359)
            self.assertEqual(
                d4["coverage_summary"]["formatted"],
                "rpc_passed: 26/29, ui_passed: 6/6 (359/359 steps)",
            )

            # Step 5: Same-commit RPC pass on ddddddd4444444 aligns both layers -> status="passed" & dual_verified=1!
            d5 = usc.update_scorecard_from_rpc_result(
                sc_path,
                {
                    "client_version": "V24.02",
                    "client_build": 3698585,
                    "journeys": {
                        "pve_combat": {
                            "passed": True,
                            "real_client_verified": True,
                            "log_errors": [],
                            "evidence": "rpc_run_3 pve_combat",
                        }
                    },
                },
                result_dir=f"{td}/rpc_3",
                git_sha="ddddddd4444444",
                recorded_at="2026-12-05T05:00:00Z",
                real=True,
            )
            pve5 = d5["journeys"]["pve_combat"]
            self.assertEqual(pve5["status"], "passed")
            self.assertIs(pve5["ui_scenario"], True)
            self.assertEqual(d5["coverage_summary"]["dual_verified_journeys"], 1)


class TestFailClosedBehavior(unittest.TestCase):
    def test_corrupt_scorecard_json_fails_closed(self):
        with tempfile.TemporaryDirectory() as td:
            bad = Path(td) / "supervisor_journeys.json"
            bad.write_text("{corrupt json", encoding="utf-8")
            with self.assertRaises(usc.ScorecardError):
                usc.load_scorecard(bad)

            non_obj = Path(td) / "list_scorecard.json"
            non_obj.write_text("[1, 2, 3]", encoding="utf-8")
            with self.assertRaises(usc.ScorecardError):
                usc.load_scorecard(non_obj)

    def test_missing_or_truncated_ui_step_results_and_nonzero_rc_fail_closed(self):
        doc = usc.make_empty_scorecard()

        # Case 1: Expected scenario missing from result.json
        m1 = usc.merge_ui_results_into_scorecard(
            doc,
            {"journeys": {}, "server_commit": "abc1234", "log_errors": []},
            expected_catalog_keys=["launch_login", "station_ui"],
            returncode=1,
        )
        for k in ("launch_login", "station_ui"):
            self.assertIs(m1["journeys"][k]["ui_passed"], False)
            self.assertIs(m1["journeys"][k]["passed"], False)
            self.assertTrue(m1["journeys"][k]["ui_log_errors"])

        # Case 2: Claimed passed=True but steps=[] (missing step results) -> FAIL CLOSED
        m2 = usc.merge_ui_results_into_scorecard(
            doc,
            {
                "server_commit": "abc1234",
                "log_errors": [],
                "journeys": {
                    "launch_login": {
                        "passed": True,
                        "ui_scenario": True,
                        "log_errors": [],
                        "steps": [],
                        "failure": None,
                    }
                },
            },
            expected_catalog_keys=["launch_login"],
            returncode=0,
        )
        self.assertIs(m2["journeys"]["launch_login"]["ui_passed"], False)
        self.assertIs(m2["journeys"]["launch_login"]["passed"], False)
        self.assertIn("missing executed step records", " ".join(m2["journeys"]["launch_login"]["ui_log_errors"]))

        # Case 3: Claimed passed=True with truncated ui_steps_total=1 for 34-step station_ui -> FAIL CLOSED
        m3 = usc.merge_ui_results_into_scorecard(
            doc,
            {
                "server_commit": "abc1234",
                "log_errors": [],
                "journeys": {
                    "station_ui": {
                        "passed": True,
                        "ui_scenario": True,
                        "log_errors": [],
                        "steps": _make_steps(1),
                        "ui_steps_total": 1,
                        "failure": None,
                    }
                },
            },
            expected_catalog_keys=["station_ui"],
            returncode=0,
        )
        self.assertIs(m3["journeys"]["station_ui"]["ui_passed"], False)
        self.assertEqual(m3["journeys"]["station_ui"]["ui_steps_total"], 34)
        self.assertEqual(m3["journeys"]["station_ui"]["ui_steps_passed"], 1)
        self.assertIs(m3["journeys"]["station_ui"]["passed"], False)

        # Case 4: Non-zero process exit code even when individual journey claimed pass -> global error recorded
        m4 = usc.merge_ui_results_into_scorecard(
            doc,
            {
                "server_commit": "abc1234",
                "log_errors": [],
                "journeys": {
                    "launch_login": {
                        "passed": True,
                        "ui_scenario": True,
                        "log_errors": [],
                        "steps": _make_steps(3),
                        "ui_steps_total": 3,
                        "failure": None,
                    }
                },
            },
            expected_catalog_keys=["launch_login"],
            returncode=2,
        )
        self.assertTrue(m4["ui_run_log_errors"])
        self.assertTrue(m4["log_errors"])

    def test_scenario_runner_missing_and_corrupt_scenario_json_fail_closed_into_scorecard(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            out_dir = root / "out"
            sc_path = root / "supervisor_journeys.json"
            missing_file = root / "station_ui.json"
            corrupt_file = root / "combat_aftermath.json"
            corrupt_file.write_text("{not-valid-json", encoding="utf-8")

            args = playtester.parse_args([
                "--worktree", str(root),
                "--no-github-sync",
                "--out", str(out_dir),
                "--scorecard", str(sc_path),
            ])
            args.staged_app = str(root / "staged_app")
            runner = playtester.ScenarioRunner(
                args,
                scenario_paths=[missing_file, corrupt_file],
                out_dir=out_dir,
                scorecard_path=sc_path,
            )
            with mock.patch.object(playtester, "get_git_head", return_value="deadbeef1234"):
                rc = runner.run_scenarios()
            self.assertEqual(rc, 1)

            sc = usc.load_scorecard(sc_path)
            self.assertIs(sc["journeys"]["station_ui"]["ui_passed"], False)
            self.assertIs(sc["journeys"]["station_ui"]["passed"], False)
            self.assertIs(sc["journeys"]["pve_combat"]["ui_passed"], False)
            self.assertIs(sc["journeys"]["pve_combat"]["passed"], False)
            self.assertEqual(sc["journeys"]["station_ui"]["ui_steps_total"], 34)
            self.assertEqual(sc["journeys"]["pve_combat"]["ui_steps_total"], 108)


class TestScenarioRunnerUIWiringIsolationAndCLI(unittest.TestCase):
    def test_cli_flags_isolation_ephemeral_ports_and_order_out_defaults(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            sc_path = root / "supervisor_journeys.json"
            out_dir = root / "ui_out"

            args = playtester.parse_args([
                "--worktree", str(root),
                "--no-github-sync",
                "--ui-scenarios",
                "--only", "launch_login,window_sweep",
                "--update-scorecard", str(sc_path),
                "--out", str(out_dir),
            ])
            args.staged_app = str(root / "staged_app")
            # Hidden-window order_out mode & focus-free uicore dispatch remain default!
            self.assertFalse(args.foreground)
            self.assertFalse(args.os_input_fallback)
            self.assertEqual(args.scorecard_path, str(sc_path))

            runner = playtester.ScenarioRunner(args)
            self.assertTrue(runner.ui_suite_mode)
            self.assertTrue(runner.isolated_world)
            self.assertTrue(runner.use_ephemeral_ports)
            self.assertEqual(runner.expected_catalog_keys, ["launch_login", "window_sweep"])
            self.assertEqual(
                [p.name for p in runner.scenario_paths],
                ["launch_login.json", "window_sweep.json"],
            )
            # All 6 ephemeral ports must be distinct positive ports, and RPC bridge uses allocated port
            port_vals = list(runner.ports.values())
            self.assertEqual(len(port_vals), 6)
            self.assertEqual(len(set(port_vals)), 6)
            self.assertTrue(all(p > 0 for p in port_vals))
            self.assertEqual(runner.rpc.port, runner.ports["rpc"])

            # Explicit port override is respected while remaining 5 ports stay ephemeral
            args_override = playtester.parse_args([
                "--worktree", str(root),
                "--no-github-sync",
                "--ui-scenario", "missions",
                "--macho-port", "27777",
                "--out", str(out_dir),
            ])
            args_override.staged_app = str(root / "staged_app")
            runner_ov = playtester.ScenarioRunner(args_override)
            self.assertEqual(runner_ov.ports["macho"], 27777)
            self.assertEqual(len(set(runner_ov.ports.values())), 6)
            self.assertEqual([p.name for p in runner_ov.scenario_paths], ["agent_missions_lp_store.json"])

    def test_end_to_end_scenario_runner_subset_updates_scorecard_with_isolation_and_screenshots(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            sc_path = root / "supervisor_journeys.json"
            out_dir = root / "out_ui"
            # Pre-seed an RPC pass for both launch_login and station_ui
            usc.update_scorecard_from_rpc_result(
                sc_path,
                {
                    "client_version": "V24.02",
                    "client_build": 3698585,
                    "journeys": {
                        "launch_login": {
                            "passed": True,
                            "real_client_verified": True,
                            "log_errors": [],
                            "evidence": "prior rpc launch_login pass",
                        },
                        "station_ui": {
                            "passed": True,
                            "real_client_verified": True,
                            "log_errors": [],
                            "evidence": "prior rpc station_ui pass",
                        },
                    },
                },
                result_dir=str(root / "rpc_out"),
                git_sha="1111111aaaaaaa",
                real=True,
            )

            args = playtester.parse_args([
                "--worktree", str(root),
                "--no-github-sync",
                "--ui-scenarios",
                "--only", "launch_login,station_ui",
                "--scorecard", str(sc_path),
                "--out", str(out_dir),
            ])
            args.staged_app = str(root / "staged_app")
            runner = playtester.ScenarioRunner(args)
            shared_playtester_db = root / ".playtester" / "world" / "harness_world.sqlite"
            seen_world_dbs = []
            seen_cfg_paths = []

            def _fake_start_server(reset_db=True):
                seen_world_dbs.append(runner.world_db_path)
                cfg = runner.write_server_config()
                seen_cfg_paths.append(cfg)
                slog = runner.current_run_dir / "server.log"
                slog.write_text("eve-server boot complete\n", encoding="utf-8")
                return True

            def _fake_start_client():
                slog = runner.current_run_dir / "server.log"
                with slog.open("a", encoding="utf-8") as sf:
                    sf.write(
                        "accepted native machonet connection\ndispatching rpc call user_id=Some(1) charUnboundMgr\n"
                    )
                runner._last_boot_result = {
                    "ok": True,
                    "state": {
                        "client_version": "V24.02",
                        "client_build": "3698585",
                        "active_view": "charsel",
                        "charsel_state": {"active": True, "names": ["Demo Pilot", "Aura Two"]},
                        "session": {"charid": None, "stationid": None, "shipid": None},
                    },
                    "flight_recorder": {
                        "macho_calls": [
                            {"service": "charUnboundMgr", "method": "GetCharacterSelectionData", "status": "OK"}
                        ],
                        "scatters_observed": [],
                        "log_exceptions": [],
                        "quasar_errors": [],
                        "macho_exceptions": [],
                        "guard_summary": {"client_guards_off": True},
                    },
                }
                return True

            def _fake_rpc_call(method, params=None, timeout=15.0):
                if runner.current_run_dir.name == "launch_login":
                    act = (params or {}).get("action") or {}
                    atype = act.get("type")
                    if atype == "select_character":
                        return {
                            "action_ok": True,
                            "post_state": {
                                "client_version": "V24.02",
                                "client_build": "3698585",
                                "active_view": "hangar",
                                "session": {"charid": 90000001, "stationid": 60003760, "shipid": 100000001},
                                "wallet_state": {"isk_balance": 125000000.0},
                                "skills_state": {"total_trained_skills": 54},
                            },
                            "flight_recorder": {
                                "macho_calls": [
                                    {"service": "charUnboundMgr", "method": "SelectCharacterID", "status": "OK"}
                                ],
                                "scatters_observed": [],
                                "log_exceptions": [],
                                "quasar_errors": [],
                                "macho_exceptions": [],
                            },
                        }
                    return {
                        "action_ok": True,
                        "post_state": {
                            "client_version": "V24.02",
                            "client_build": "3698585",
                            "active_view": "hangar" if runner._active_expected_characters and method == "execute_action" else "charsel",
                            "charsel_state": {"active": True, "names": ["Demo Pilot", "Aura Two"]},
                            "session": {"charid": 90000001, "stationid": 60003760, "shipid": 100000001},
                            "wallet_state": {"isk_balance": 125000000.0},
                            "skills_state": {"total_trained_skills": 54},
                        },
                        "flight_recorder": {
                            "macho_calls": [
                                {"service": "charUnboundMgr", "method": "GetCharacterSelectionData", "status": "OK"}
                            ],
                            "scatters_observed": [],
                            "log_exceptions": [],
                            "quasar_errors": [],
                            "macho_exceptions": [],
                        },
                    }
                # station_ui: step 1 passes (open_shiphangar), step 2 fails (close_shiphangar leaves hangar open!)
                act = (params or {}).get("action") or {}
                if act.get("type") == "open_window":
                    return {
                        "action_ok": True,
                        "post_state": {
                            "client_version": "V24.02",
                            "client_build": "3698585",
                            "open_windows": [
                                {"window_id": "hangar", "populated_count": 3, "has_loading": False, "has_error": False}
                            ],
                        },
                        "flight_recorder": {
                            "macho_calls": [{"service": "invbroker", "method": "List", "status": "OK"}],
                            "scatters_observed": [],
                            "log_exceptions": [],
                            "quasar_errors": [],
                            "macho_exceptions": [],
                        },
                    }
                return {
                    "action_ok": True,
                    "post_state": {
                        "client_version": "V24.02",
                        "client_build": "3698585",
                        # Intentionally leave hangar window open to fail close_shiphangar
                        "open_windows": [{"window_id": "hangar", "populated_count": 3}],
                    },
                    "flight_recorder": {
                        "macho_calls": [],
                        "scatters_observed": [],
                        "log_exceptions": [],
                        "quasar_errors": [],
                        "macho_exceptions": [],
                    },
                }

            def _fake_capture(dest_path: Path):
                dest_path.parent.mkdir(parents=True, exist_ok=True)
                dest_path.write_bytes(b"\x89PNG\r\n\x1a\nfake")
                return str(dest_path)

            fake_rpc = mock.Mock()
            fake_rpc.call.side_effect = _fake_rpc_call
            runner.rpc = fake_rpc
            runner.start_server = _fake_start_server
            runner.stop_server = lambda: None
            runner.start_client = _fake_start_client
            runner.stop_client = lambda: None
            runner._provision_extra_characters = lambda extra: ["Aura Two"]
            runner._capture_failure_screenshot = _fake_capture

            # Patch launch_login step 1 wait_for_charsel vs step 3 active_view cleanly:
            call_seq = {"n": 0}
            orig_rpc = _fake_rpc_call

            def _seq_rpc(method, params=None, timeout=15.0):
                if runner.current_run_dir.name == "launch_login" and method == "execute_action":
                    call_seq["n"] += 1
                    res = orig_rpc(method, params, timeout)
                    if call_seq["n"] == 1:
                        res["post_state"]["active_view"] = "charsel"
                    else:
                        res["post_state"]["active_view"] = "hangar"
                    return res
                return orig_rpc(method, params, timeout)

            fake_rpc.call.side_effect = _seq_rpc

            with mock.patch.object(playtester, "get_git_head", return_value="2222222bbbbbbb"), \
                 mock.patch.object(runner, "_run_destiny_parity_check", return_value=None):
                rc = runner.run_scenarios()

            self.assertEqual(rc, 1)
            # Isolated world DBs & server configs inside per-scenario out_dir, never shared .playtester/world/
            self.assertEqual(len(seen_world_dbs), 2)
            self.assertNotEqual(seen_world_dbs[0], seen_world_dbs[1])
            for dbp in seen_world_dbs:
                self.assertNotEqual(dbp, shared_playtester_db)
                self.assertTrue(str(dbp).startswith(str(out_dir)))
            for cfgp in seen_cfg_paths:
                self.assertTrue(str(cfgp).startswith(str(out_dir)))
            self.assertFalse(shared_playtester_db.exists())

            # Inspect result.json and updated supervisor_journeys.json
            res_disk = json.loads((out_dir / "result.json").read_text(encoding="utf-8"))
            self.assertEqual(res_disk["scorecard_path"], str(sc_path))
            self.assertEqual(res_disk["ui_scenario_summary"]["ui_passed"], 1)
            self.assertEqual(res_disk["ui_scenario_summary"]["ui_total"], 2)
            self.assertEqual(res_disk["ui_scenario_summary"]["ui_steps_passed"], 4)
            self.assertEqual(res_disk["ui_scenario_summary"]["ui_steps_total"], 37)

            sc = usc.load_scorecard(sc_path)
            ll = sc["journeys"]["launch_login"]
            self.assertIs(ll["rpc_passed"], True)
            self.assertIs(ll["ui_passed"], True)
            self.assertIs(ll["passed"], True)
            # RPC was on 1111111aaaaaaa and UI on 2222222bbbbbbb -> fresh UI with rpc_stale
            self.assertEqual(ll["status"], "rpc_stale")
            self.assertIs(ll["ui_scenario"], True)
            self.assertEqual(ll["ui_steps_passed"], 3)
            self.assertEqual(ll["ui_steps_total"], 3)
            self.assertEqual(ll["ui_failure_screenshots"], [])

            st = sc["journeys"]["station_ui"]
            self.assertIs(st["rpc_passed"], True)  # preserved!
            self.assertEqual(st["rpc_commit"], "1111111aaaaaaa")  # preserved!
            self.assertIs(st["ui_passed"], False)
            self.assertEqual(st["ui_commit"], "2222222bbbbbbb")
            self.assertIs(st["passed"], False)  # fail-closed!
            self.assertEqual(st["status"], "ui_fail")
            self.assertEqual(st["ui_steps_passed"], 1)
            self.assertEqual(st["ui_steps_total"], 34)
            self.assertEqual(len(st["ui_failure_screenshots"]), 1)
            self.assertTrue(Path(st["ui_failure_screenshots"][0]).is_file())
            self.assertEqual(
                sc["coverage_summary"]["formatted"],
                "rpc_passed: 2/29, ui_passed: 1/6 (4/359 steps)",
            )

    def test_run_journeys_scorecard_helper_and_parallel_worker_cmd_exclusion(self):
        rj = _load_run_journeys_module()
        with tempfile.TemporaryDirectory() as td:
            sc_path = Path(td) / "supervisor_journeys.json"
            # Pre-seed UI pass for station_ui on the current HEAD commit so same-commit RPC aligns
            cur_sha = usc.detect_git_head(REPO_ROOT) or "ui_sha_1111"
            usc.update_scorecard_from_ui_result(
                sc_path,
                {
                    "client_version": "V24.02",
                    "client_build": 3698585,
                    "server_commit": cur_sha,
                    "log_errors": [],
                    "journeys": {
                        "station_ui": {
                            "passed": True,
                            "ui_scenario": True,
                            "log_errors": [],
                            "steps": _make_steps(34),
                            "ui_steps_total": 34,
                            "failure": None,
                            "evidence": "ui station ok",
                        }
                    },
                },
                result_dir=td,
                git_sha=cur_sha,
                real=True,
            )

            # Call run_journeys.record_rpc_scorecard -> preserves UI result while recording RPC result!
            err_buf = io.StringIO()
            with contextlib.redirect_stderr(err_buf):
                updated = rj.record_rpc_scorecard(
                    scorecard_path=str(sc_path),
                    result_obj={
                        "client_version": "V24.02",
                        "client_build": 3698585,
                        "git_sha": cur_sha,
                        "journeys": {
                            "station_ui": {
                                "passed": True,
                                "real_client_verified": True,
                                "log_errors": [],
                                "evidence": "rpc station ok",
                            }
                        },
                    },
                    out_dir=td,
                    journey_list=[{"id": "station_ui"}],
                    real=True,
                    exit_code=0,
                )
            self.assertIs(updated["journeys"]["station_ui"]["rpc_passed"], True)
            self.assertIs(updated["journeys"]["station_ui"]["ui_passed"], True)
            self.assertEqual(updated["journeys"]["station_ui"]["status"], "passed")
            self.assertIs(updated["journeys"]["station_ui"]["ui_scenario"], True)
            self.assertIn("rpc_passed: 1/29, ui_passed: 1/6 (34/359 steps)", err_buf.getvalue())

            # Parallel worker subprocess command must NEVER receive --scorecard (coordinator owns atomic writes)
            fake_args = mock.Mock(
                journeys=str(usc.DEFAULT_CLIENT_JOURNEYS_PATH),
                host="127.0.0.1",
                client_app="/tmp/EVE.app",
                client_login="demo:demo-secret",
                auto_select_character=90000001,
                client_wait=600.0,
                server_bin="",
                launch_real_client=True,
                skip_real_client=False,
                bridge_harness_test=False,
                silent=False,
                scorecard=str(sc_path),
            )
            spec = {
                "worker_id": "worker_1",
                "out_dir": str(Path(td) / "w1"),
                "stage_root": str(Path(td) / "stage_w1"),
                "settings_profile": "evomu_w1",
                "journey_ids": ["launch_login"],
                "ports": {
                    "macho_port": 31001,
                    "bridge_port": 31002,
                    "esi_port": 31003,
                    "quasar_grpc_port": 31004,
                    "xmpp_port": 31005,
                },
            }
            cmd, _ = rj.build_worker_command_and_env(fake_args, spec)
            for forbidden in ("--scorecard", "--record-journeys", "--update-scorecard"):
                self.assertNotIn(forbidden, cmd)

    def test_scorecard_module_cli_commands(self):
        with tempfile.TemporaryDirectory() as td:
            sc_path = Path(td) / "scorecard.json"
            ui_json = Path(td) / "ui_res.json"
            ui_json.write_text(
                json.dumps({
                    "client_version": "V24.02",
                    "client_build": 3698585,
                    "server_commit": "cli_sha_9999",
                    "log_errors": [],
                    "journeys": {
                        "launch_login": {
                            "passed": True,
                            "ui_scenario": True,
                            "log_errors": [],
                            "steps": _make_steps(3),
                            "ui_steps_total": 3,
                            "failure": None,
                        }
                    },
                }),
                encoding="utf-8",
            )

            out_list = io.StringIO()
            with contextlib.redirect_stdout(out_list):
                self.assertEqual(usc.main(["--list", "--json"]), 0)
            listed = json.loads(out_list.getvalue())
            self.assertEqual(len(listed["scenarios"]), 6)
            self.assertEqual(listed["total_steps"], 359)

            out_val = io.StringIO()
            with contextlib.redirect_stdout(out_val):
                self.assertEqual(usc.main(["--validate-scenarios", "--json"]), 0)
            self.assertTrue(json.loads(out_val.getvalue())["ok"])

            out_merge = io.StringIO()
            with contextlib.redirect_stdout(out_merge):
                self.assertEqual(
                    usc.main(["--merge-ui", str(ui_json), "--scorecard", str(sc_path)]),
                    0,
                )
            self.assertIn("rpc_passed: 0/29, ui_passed: 1/6 (3/359 steps)", out_merge.getvalue())

            out_sum = io.StringIO()
            with contextlib.redirect_stdout(out_sum):
                self.assertEqual(
                    usc.main(["--summarize", "--scorecard", str(sc_path), "--json"]),
                    0,
                )
            sum_obj = json.loads(out_sum.getvalue())
            self.assertEqual(sum_obj["ui_passed"], 1)
            self.assertEqual(sum_obj["ui_steps_passed"], 3)
            self.assertEqual(sum_obj["ui_steps_total"], 359)


class TestBFW701ProvenanceAndFullZ6Integrity(unittest.TestCase):
    """Direct regression tests for BF-W7-01 against `final_gate.evaluate_supervisor_journeys`."""

    @staticmethod
    def _init_two_commit_repo(repo_dir: Path) -> tuple:
        (repo_dir / "crates" / "eve-server" / "src").mkdir(parents=True, exist_ok=True)
        lib_rs = repo_dir / "crates" / "eve-server" / "src" / "lib.rs"
        lib_rs.write_text("pub fn version() -> u32 { 1 }\n", encoding="utf-8")
        subprocess.run(["git", "init", "-q"], cwd=str(repo_dir), check=True)
        subprocess.run(["git", "config", "user.email", "test@example.com"], cwd=str(repo_dir), check=True)
        subprocess.run(["git", "config", "user.name", "Test"], cwd=str(repo_dir), check=True)
        subprocess.run(["git", "add", "."], cwd=str(repo_dir), check=True)
        subprocess.run(["git", "commit", "-q", "-m", "v1"], cwd=str(repo_dir), check=True)
        old_sha = usc.detect_git_head(repo_dir)
        lib_rs.write_text("pub fn version() -> u32 { 2 }\n", encoding="utf-8")
        subprocess.run(["git", "add", "."], cwd=str(repo_dir), check=True)
        subprocess.run(["git", "commit", "-q", "-m", "v2"], cwd=str(repo_dir), check=True)
        head_sha = usc.detect_git_head(repo_dir)
        assert old_sha and head_sha and old_sha != head_sha
        return old_sha, head_sha

    @staticmethod
    def _all_29_ui_result(sha: str, build: object = 3698585, version: str = "V24.02") -> dict:
        journeys = {}
        for jid in usc.CANONICAL_JOURNEY_IDS:
            spec = usc.UI_SCENARIO_BY_KEY.get(jid)
            n_steps = spec.expected_steps if spec is not None else 2
            journeys[jid] = {
                "passed": True,
                "ui_scenario": True,
                "log_errors": [],
                "steps": _make_steps(n_steps),
                "ui_steps_total": n_steps,
                "failure": None,
                "evidence": f"ui ok {jid}",
            }
        return {
            "client_version": version,
            "client_build": build,
            "server_commit": sha,
            "log_errors": [],
            "journeys": journeys,
        }

    @staticmethod
    def _all_29_rpc_result(sha: str, build: object = 3698585, version: str = "V24.02") -> dict:
        return {
            "client_version": version,
            "client_build": build,
            "git_sha": sha,
            "client_guards_off": True,
            "journeys": {
                jid: {
                    "passed": True,
                    "real_client_verified": True,
                    "log_errors": [],
                    "evidence": f"rpc ok {jid}",
                }
                for jid in usc.CANONICAL_JOURNEY_IDS
            },
        }

    def test_rpc_merge_never_launders_stale_old_build_or_non_real_ui_into_full_z6(self):
        scripts_dir = REPO_ROOT / ".agents" / "skills" / "evomu-adversarial-review" / "scripts"
        parity_dir = scripts_dir / "parity"
        if not (scripts_dir / "final_gate.py").is_file():
            self.skipTest("final_gate.py not available in checkout")
        for p in (str(scripts_dir), str(parity_dir)):
            if p not in sys.path:
                sys.path.insert(0, p)
        import final_gate  # type: ignore  # noqa: E402

        with tempfile.TemporaryDirectory() as td:
            repo_dir = Path(td) / "repo"
            old_sha, head_sha = self._init_two_commit_repo(repo_dir)

            # (a) Stale-SHA UI (old_sha) + fresh RPC (head_sha): passes interim_smoke, FAILS full_z6!
            sc_a = Path(td) / "sc_stale_sha.json"
            usc.update_scorecard_from_ui_result(
                sc_a, self._all_29_ui_result(old_sha, 3698585), git_sha=old_sha, real=True
            )
            doc_a = usc.update_scorecard_from_rpc_result(
                sc_a, self._all_29_rpc_result(head_sha, 3698585), git_sha=head_sha, real=True
            )
            ll_a = doc_a["journeys"]["launch_login"]
            self.assertIs(ll_a["ui_passed"], True)
            self.assertEqual(ll_a["ui_commit"], old_sha)
            self.assertEqual(ll_a["rpc_commit"], head_sha)
            self.assertEqual(ll_a["status"], "ui_stale")
            self.assertIs(ll_a["passed"], True)
            self.assertIs(ll_a["ui_scenario"], False)

            fg_a_smoke = final_gate.evaluate_supervisor_journeys(
                str(repo_dir), attestation_path=str(sc_a), start_ini_path="", required_stage="interim_smoke"
            )
            self.assertTrue(fg_a_smoke["passed"], fg_a_smoke)
            fg_a_z6 = final_gate.evaluate_supervisor_journeys(
                str(repo_dir), attestation_path=str(sc_a), start_ini_path="", required_stage="full_z6"
            )
            self.assertFalse(fg_a_z6["passed"])
            self.assertEqual(fg_a_z6["reason"], "non_ui_scenarios")

            # (b) Old-build UI (3619879) + fresh RPC (3698585): passes interim_smoke, FAILS full_z6!
            sc_b = Path(td) / "sc_old_build.json"
            usc.update_scorecard_from_ui_result(
                sc_b, self._all_29_ui_result(head_sha, 3619879), git_sha=head_sha, real=True
            )
            doc_b = usc.update_scorecard_from_rpc_result(
                sc_b, self._all_29_rpc_result(head_sha, 3698585), git_sha=head_sha, real=True
            )
            ll_b = doc_b["journeys"]["launch_login"]
            self.assertEqual(ll_b["ui_client_build"], 3619879)
            self.assertEqual(ll_b["rpc_client_build"], 3698585)
            self.assertEqual(ll_b["status"], "ui_stale")
            self.assertIs(ll_b["ui_scenario"], False)
            fg_b_z6 = final_gate.evaluate_supervisor_journeys(
                str(repo_dir), attestation_path=str(sc_b), start_ini_path="", required_stage="full_z6"
            )
            self.assertFalse(fg_b_z6["passed"])
            self.assertEqual(fg_b_z6["reason"], "non_ui_scenarios")

            # (c) Synthetic non-real UI (ui_real=False) + fresh real RPC (rpc_real=True): FAILS full_z6!
            sc_c = Path(td) / "sc_non_real_ui.json"
            usc.update_scorecard_from_ui_result(
                sc_c, self._all_29_ui_result(head_sha, 3698585), git_sha=head_sha, real=False
            )
            doc_c = usc.update_scorecard_from_rpc_result(
                sc_c, self._all_29_rpc_result(head_sha, 3698585), git_sha=head_sha, real=True
            )
            ll_c = doc_c["journeys"]["launch_login"]
            self.assertIs(ll_c["ui_real"], False)
            self.assertIs(ll_c["rpc_real"], True)
            self.assertIs(ll_c["ui_scenario"], False)
            fg_c_z6 = final_gate.evaluate_supervisor_journeys(
                str(repo_dir), attestation_path=str(sc_c), start_ini_path="", required_stage="full_z6"
            )
            self.assertFalse(fg_c_z6["passed"])
            self.assertEqual(fg_c_z6["reason"], "non_ui_scenarios")

            # (d) Matching head_sha + matching 3698585 + ui_real=True + rpc_real=True: PASSES full_z6!
            sc_d = Path(td) / "sc_fresh_both.json"
            usc.update_scorecard_from_rpc_result(
                sc_d, self._all_29_rpc_result(head_sha, 3698585), git_sha=head_sha, real=True
            )
            doc_d = usc.update_scorecard_from_ui_result(
                sc_d, self._all_29_ui_result(head_sha, 3698585), git_sha=head_sha, real=True
            )
            self.assertEqual(doc_d["journeys"]["launch_login"]["status"], "passed")
            self.assertIs(doc_d["journeys"]["launch_login"]["ui_scenario"], True)
            self.assertEqual(doc_d["coverage_summary"]["dual_verified_journeys"], 29)
            fg_d_z6 = final_gate.evaluate_supervisor_journeys(
                str(repo_dir), attestation_path=str(sc_d), start_ini_path="", required_stage="full_z6"
            )
            self.assertTrue(fg_d_z6["passed"], fg_d_z6)
            self.assertEqual(fg_d_z6["passed_count"], 29)

            # (e) Symmetric: fresh real UI (head_sha, 3698585) over stale non-real RPC -> PASSES full_z6!
            sc_e = Path(td) / "sc_fresh_ui_stale_rpc.json"
            usc.update_scorecard_from_rpc_result(
                sc_e, self._all_29_rpc_result(old_sha, 3619879), git_sha=old_sha, real=False
            )
            doc_e = usc.update_scorecard_from_ui_result(
                sc_e, self._all_29_ui_result(head_sha, 3698585), git_sha=head_sha, real=True
            )
            ll_e = doc_e["journeys"]["launch_login"]
            self.assertEqual(ll_e["rpc_commit"], old_sha)
            self.assertEqual(ll_e["rpc_client_build"], 3619879)
            self.assertIs(ll_e["rpc_real"], False)
            self.assertEqual(ll_e["ui_commit"], head_sha)
            self.assertEqual(ll_e["ui_client_build"], 3698585)
            self.assertIs(ll_e["ui_real"], True)
            self.assertEqual(ll_e["status"], "rpc_stale")
            self.assertIs(ll_e["ui_scenario"], True)
            fg_e_z6 = final_gate.evaluate_supervisor_journeys(
                str(repo_dir), attestation_path=str(sc_e), start_ini_path="", required_stage="full_z6"
            )
            self.assertTrue(fg_e_z6["passed"], fg_e_z6)

            # (f) New run with missing/0/"unknown" client_build NEVER inherits stale prior 3698585!
            for bad_build in (0, "unknown", None):
                sc_f = Path(td) / f"sc_nobuild_{bad_build}.json"
                usc.update_scorecard_from_ui_result(
                    sc_f, self._all_29_ui_result(head_sha, 3698585), git_sha=head_sha, real=True
                )
                doc_f_rpc = usc.update_scorecard_from_rpc_result(
                    sc_f, self._all_29_rpc_result(head_sha, bad_build), git_sha=head_sha, real=True
                )
                self.assertIsNone(doc_f_rpc["client_build"])
                self.assertIsNone(doc_f_rpc["journeys"]["launch_login"]["client_build"])
                self.assertIsNone(doc_f_rpc["journeys"]["launch_login"]["rpc_client_build"])
                self.assertIs(doc_f_rpc["journeys"]["launch_login"]["ui_scenario"], False)
                fg_f = final_gate.evaluate_supervisor_journeys(
                    str(repo_dir), attestation_path=str(sc_f), start_ini_path="", required_stage="interim_smoke"
                )
                self.assertFalse(fg_f["passed"])
                self.assertEqual(fg_f["reason"], "stale_client_build")

                doc_f_ui = usc.update_scorecard_from_ui_result(
                    sc_f, self._all_29_ui_result(head_sha, bad_build), git_sha=head_sha, real=True
                )
                self.assertIsNone(doc_f_ui["client_build"])
                self.assertIsNone(doc_f_ui["journeys"]["launch_login"]["ui_client_build"])
                self.assertIs(doc_f_ui["journeys"]["launch_login"]["ui_scenario"], False)


class TestBFW702RunLevelErrorPreservation(unittest.TestCase):
    """Regression tests for BF-W7-02 (unattributed RPC log_errors & partial re-run preservation)."""

    def test_unattributed_top_level_rpc_log_errors_and_rc2_fail_closed(self):
        doc = usc.make_empty_scorecard()

        # (a) Top-level log_errors present while unattributed_log_errors omitted and returncode=None
        m1 = usc.merge_rpc_results_into_scorecard(
            doc,
            {
                "client_version": "V24.02",
                "client_build": 3698585,
                "log_errors": ["PANIC: unattributed server crash", "market err"],
                "journeys": {
                    "launch_login": {
                        "passed": True,
                        "real_client_verified": True,
                        "log_errors": [],
                    },
                    "market_trade": {
                        "passed": False,
                        "real_client_verified": False,
                        "log_errors": ["market err"],
                    },
                },
            },
            git_sha="aaa1111",
            real=True,
        )
        self.assertEqual(m1["rpc_run_log_errors"], ["PANIC: unattributed server crash"])
        self.assertIn("PANIC: unattributed server crash", m1["log_errors"])

        # (b) returncode == 2 with empty log_errors -> fail-closed synthetic error recorded
        m2 = usc.merge_rpc_results_into_scorecard(
            doc,
            {
                "client_version": "V24.02",
                "client_build": 3698585,
                "log_errors": [],
                "journeys": {
                    "launch_login": {
                        "passed": False,
                        "real_client_verified": False,
                        "log_errors": [],
                    }
                },
            },
            git_sha="aaa1111",
            real=True,
            returncode=2,
        )
        self.assertTrue(any("code 2" in e for e in m2["rpc_run_log_errors"]))
        self.assertTrue(any("code 2" in e for e in m2["log_errors"]))

    def test_partial_only_merges_preserve_prior_run_level_errors_until_full_clean_sweep(self):
        with tempfile.TemporaryDirectory() as td:
            sc_path = Path(td) / "supervisor_journeys.json"

            # 1. Dirty RPC sweep records unattributed global error
            d1 = usc.update_scorecard_from_rpc_result(
                sc_path,
                {
                    "client_version": "V24.02",
                    "client_build": 3698585,
                    "log_errors": ["Prior dirty RPC panic"],
                    "journeys": {
                        jid: {"passed": True, "real_client_verified": True, "log_errors": []}
                        for jid in usc.CANONICAL_JOURNEY_IDS
                    },
                },
                git_sha="aaa1111",
                real=True,
            )
            self.assertEqual(d1["rpc_run_log_errors"], ["Prior dirty RPC panic"])

            # 2. Partial `--only launch_login` clean RPC re-run MUST preserve prior global error!
            d2 = usc.update_scorecard_from_rpc_result(
                sc_path,
                {
                    "client_version": "V24.02",
                    "client_build": 3698585,
                    "log_errors": [],
                    "journeys": {
                        "launch_login": {"passed": True, "real_client_verified": True, "log_errors": []}
                    },
                },
                git_sha="bbb2222",
                real=True,
            )
            self.assertIn("Prior dirty RPC panic", d2["rpc_run_log_errors"])
            self.assertIn("Prior dirty RPC panic", d2["log_errors"])

            # 3. Full 29-journey clean RPC sweep clears prior rpc_run_log_errors!
            d3 = usc.update_scorecard_from_rpc_result(
                sc_path,
                {
                    "client_version": "V24.02",
                    "client_build": 3698585,
                    "log_errors": [],
                    "journeys": {
                        jid: {"passed": True, "real_client_verified": True, "log_errors": []}
                        for jid in usc.CANONICAL_JOURNEY_IDS
                    },
                },
                git_sha="ccc3333",
                real=True,
            )
            self.assertEqual(d3["rpc_run_log_errors"], [])
            self.assertEqual(d3["log_errors"], [])

            # 4. Same invariant for UI run-level errors: partial UI re-run preserves, full 6-scenario UI sweep clears!
            d4 = usc.update_scorecard_from_ui_result(
                sc_path,
                {
                    "client_version": "V24.02",
                    "client_build": 3698585,
                    "server_commit": "ccc3333",
                    "log_errors": ["Prior dirty UI crash"],
                    "journeys": {
                        "launch_login": {
                            "passed": True,
                            "ui_scenario": True,
                            "log_errors": [],
                            "steps": _make_steps(3),
                            "ui_steps_total": 3,
                            "failure": None,
                        }
                    },
                },
                git_sha="ccc3333",
                real=True,
            )
            self.assertEqual(d4["ui_run_log_errors"], ["Prior dirty UI crash"])

            d5 = usc.update_scorecard_from_ui_result(
                sc_path,
                {
                    "client_version": "V24.02",
                    "client_build": 3698585,
                    "server_commit": "ccc3333",
                    "log_errors": [],
                    "journeys": {
                        "station_ui": {
                            "passed": True,
                            "ui_scenario": True,
                            "log_errors": [],
                            "steps": _make_steps(34),
                            "ui_steps_total": 34,
                            "failure": None,
                        }
                    },
                },
                git_sha="ccc3333",
                real=True,
            )
            self.assertIn("Prior dirty UI crash", d5["ui_run_log_errors"])
            self.assertIn("Prior dirty UI crash", d5["log_errors"])

            full_ui_journeys = {
                spec.scenario_id: {
                    "passed": True,
                    "ui_scenario": True,
                    "log_errors": [],
                    "steps": _make_steps(spec.expected_steps),
                    "ui_steps_total": spec.expected_steps,
                    "failure": None,
                }
                for spec in usc.UI_SCENARIO_CATALOG
            }
            d6 = usc.update_scorecard_from_ui_result(
                sc_path,
                {
                    "client_version": "V24.02",
                    "client_build": 3698585,
                    "server_commit": "ccc3333",
                    "log_errors": [],
                    "journeys": full_ui_journeys,
                },
                git_sha="ccc3333",
                expected_catalog_keys=[s.key for s in usc.UI_SCENARIO_CATALOG],
                real=True,
            )
            self.assertEqual(d6["ui_run_log_errors"], [])
            self.assertEqual(d6["log_errors"], [])


class TestP2PolishRegressions(unittest.TestCase):
    """Regression tests for all 5 R1 P2 polish items."""

    def test_p2_1_result_json_persisted_before_corrupt_scorecard_raises(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            out_dir = root / "out"
            sc_path = root / "supervisor_journeys.json"
            sc_path.write_text("{corrupt scorecard", encoding="utf-8")
            missing_scen = root / "station_ui.json"

            args = playtester.parse_args([
                "--worktree", str(root),
                "--no-github-sync",
                "--out", str(out_dir),
                "--scorecard", str(sc_path),
            ])
            args.staged_app = str(root / "staged_app")
            runner = playtester.ScenarioRunner(
                args,
                scenario_paths=[missing_scen],
                out_dir=out_dir,
                scorecard_path=sc_path,
            )
            with mock.patch.object(playtester, "get_git_head", return_value="abc1234"):
                with self.assertRaises(usc.ScorecardError):
                    runner.run_scenarios()
            # Run artifact `<out>/result.json` was ALREADY safely written before scorecard failure!
            result_path = out_dir / "result.json"
            self.assertTrue(result_path.is_file())
            payload = json.loads(result_path.read_text(encoding="utf-8"))
            self.assertIn("station_ui", payload["journeys"])

    def test_p2_2_isolated_world_paths_restored_on_early_setup_exception(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            out_dir = root / "out"
            args = playtester.parse_args([
                "--worktree", str(root),
                "--no-github-sync",
                "--ui-scenarios",
                "--only", "launch_login",
                "--out", str(out_dir),
            ])
            args.staged_app = str(root / "staged_app")
            runner = playtester.ScenarioRunner(args)
            orig_world_dir = runner.world_dir
            orig_world_db = runner.world_db_path
            scen = playtester.load_scenario_file(usc.SCENARIOS_DIR / "launch_login.json")

            with mock.patch.object(runner, "_refresh_scenario_ports", side_effect=RuntimeError("port boom")):
                with self.assertRaises(RuntimeError):
                    runner.run_single_scenario(scen)
            self.assertEqual(runner.world_dir, orig_world_dir)
            self.assertEqual(runner.world_db_path, orig_world_db)

    def test_p2_3_merge_rpc_real_inference_requires_real_client_verified_true(self):
        doc = usc.make_empty_scorecard()
        # Bridge-only / unverified payload with passed=True & concurrent_clients_tested=2 MUST infer real=False
        m_unverified = usc.merge_rpc_results_into_scorecard(
            doc,
            {
                "client_version": "V24.02",
                "client_build": 3698585,
                "client_app_present": True,
                "concurrent_clients_tested": 2,
                "journeys": {
                    "launch_login": {
                        "passed": True,
                        "real_client_verified": False,
                        "log_errors": [],
                    },
                    "station_ui": {
                        "passed": True,
                        "log_errors": [],
                    },
                },
            },
            git_sha="aaa1111",
            real=None,
        )
        self.assertIs(m_unverified["real"], False)
        self.assertIs(m_unverified["journeys"]["launch_login"]["rpc_real"], False)
        self.assertIs(m_unverified["journeys"]["station_ui"]["rpc_real"], False)

        # Explicit real_client_verified=True infers real=True
        m_verified = usc.merge_rpc_results_into_scorecard(
            doc,
            {
                "client_version": "V24.02",
                "client_build": 3698585,
                "journeys": {
                    "launch_login": {
                        "passed": True,
                        "real_client_verified": True,
                        "log_errors": [],
                    }
                },
            },
            git_sha="aaa1111",
            real=None,
        )
        self.assertIs(m_verified["real"], True)
        self.assertIs(m_verified["journeys"]["launch_login"]["rpc_real"], True)

    def test_p2_4_empty_only_or_ui_scenario_filter_is_rejected(self):
        for empty_sel in ([""], [" , "], ["   "]):
            with self.assertRaises(ValueError):
                usc.resolve_ui_scenario_specs(only=empty_sel)

        with tempfile.TemporaryDirectory() as td:
            args = playtester.parse_args([
                "--worktree", td,
                "--no-github-sync",
                "--ui-scenarios",
                "--only", "",
            ])
            args.staged_app = str(Path(td) / "staged_app")
            with self.assertRaises(ValueError):
                playtester.ScenarioRunner(args)
            rc = playtester.main([
                "--worktree", td,
                "--no-github-sync",
                "--ui-scenarios",
                "--only", " , ",
            ])
            self.assertEqual(rc, 2)

    def test_p2_5_extra_failing_or_malformed_step_beyond_expected_count_fails_closed(self):
        doc = usc.make_empty_scorecard()

        # 3 passing steps + 1 failing 4th step on 3-step launch_login -> MUST fail closed!
        steps_with_4th_fail = _make_steps(3) + [{"step_index": 4, "step_id": "extra_step", "passed": False}]
        m_fail = usc.merge_ui_results_into_scorecard(
            doc,
            {
                "client_version": "V24.02",
                "client_build": 3698585,
                "server_commit": "aaa1111",
                "log_errors": [],
                "journeys": {
                    "launch_login": {
                        "passed": True,
                        "ui_scenario": True,
                        "log_errors": [],
                        "steps": steps_with_4th_fail,
                        "ui_steps_total": 3,
                        "failure": None,
                    }
                },
            },
            git_sha="aaa1111",
            real=True,
        )
        ll_f = m_fail["journeys"]["launch_login"]
        self.assertIs(ll_f["ui_passed"], False)
        self.assertIs(ll_f["passed"], False)
        self.assertEqual(ll_f["ui_steps_total"], 4)
        self.assertEqual(ll_f["ui_steps_passed"], 3)

        # Malformed non-dict step appended alongside 3 passing steps -> MUST fail closed!
        steps_with_bad_elt = _make_steps(3) + ["not-a-dict"]
        m_bad = usc.merge_ui_results_into_scorecard(
            doc,
            {
                "client_version": "V24.02",
                "client_build": 3698585,
                "server_commit": "aaa1111",
                "log_errors": [],
                "journeys": {
                    "launch_login": {
                        "passed": True,
                        "ui_scenario": True,
                        "log_errors": [],
                        "steps": steps_with_bad_elt,
                        "ui_steps_total": 3,
                        "failure": None,
                    }
                },
            },
            git_sha="aaa1111",
            real=True,
        )
        self.assertIs(m_bad["journeys"]["launch_login"]["ui_passed"], False)
        self.assertIs(m_bad["journeys"]["launch_login"]["passed"], False)


class TestBFW7R2ProvenanceAndOfflineMerge(unittest.TestCase):
    """Regression tests for BF-W7R2-01, BF-W7R2-02, and mixed-payload real_client_verified."""

    def test_bf_w7r2_01_partial_merge_never_launders_missing_build_or_sha_past_interim_smoke(self):
        scripts_dir = REPO_ROOT / ".agents" / "skills" / "evomu-adversarial-review" / "scripts"
        parity_dir = scripts_dir / "parity"
        if not (scripts_dir / "final_gate.py").is_file():
            self.skipTest("final_gate.py not available in checkout")
        for p in (str(scripts_dir), str(parity_dir)):
            if p not in sys.path:
                sys.path.insert(0, p)
        import final_gate as fg  # type: ignore  # noqa: E402

        with tempfile.TemporaryDirectory() as td:
            repo_dir = Path(td) / "repo"
            _old_sha, head_sha = TestBFW701ProvenanceAndFullZ6Integrity._init_two_commit_repo(repo_dir)
            smoke_ids = list(usc.SMOKE_REQUIRED_JOURNEY_IDS)
            self.assertEqual(len(smoke_ids), 7)

            # (a) Missing/zero/unknown client_build on 7 smoke journeys, then partial UI (window_sweep)
            #     AND partial RPC (gm_tools) merge with valid build & head_sha -> MUST fail interim_smoke!
            for bad_build in (0, "unknown", None):
                sc_path = Path(td) / f"sc_build_{bad_build}.json"
                d1 = usc.update_scorecard_from_rpc_result(
                    sc_path,
                    {
                        "client_version": "V24.02",
                        "client_build": bad_build,
                        "git_sha": head_sha,
                        "journeys": {
                            jid: {
                                "passed": True,
                                "real_client_verified": True,
                                "log_errors": [],
                            }
                            for jid in smoke_ids
                        },
                    },
                    git_sha=head_sha,
                    real=True,
                )
                for jid in smoke_ids:
                    ent = d1["journeys"][jid]
                    self.assertIs(ent["passed"], False, f"bad_build={bad_build!r} must fail closed")
                    self.assertEqual(ent["status"], "provenance_missing")
                    self.assertIs(ent["ui_scenario"], False)
                    self.assertIsNone(ent["client_build"])

                # Partial UI merge of window_sweep writes valid top-level client_build & git_sha
                d2 = usc.update_scorecard_from_ui_result(
                    sc_path,
                    {
                        "client_version": "V24.02",
                        "client_build": 3698585,
                        "server_commit": head_sha,
                        "log_errors": [],
                        "journeys": {
                            "window_sweep": {
                                "passed": True,
                                "ui_scenario": True,
                                "log_errors": [],
                                "steps": _make_steps(134),
                                "ui_steps_total": 134,
                                "failure": None,
                            }
                        },
                    },
                    git_sha=head_sha,
                    real=True,
                )
                self.assertEqual(d2["client_build"], 3698585)
                self.assertEqual(d2["git_sha"], head_sha)
                ev_ui = fg.evaluate_supervisor_journeys(
                    str(repo_dir),
                    attestation_path=str(sc_path),
                    start_ini_path="",
                    required_stage="interim_smoke",
                )
                self.assertIs(
                    ev_ui["passed"],
                    False,
                    f"Partial UI merge laundered bad_build={bad_build!r} past interim_smoke: {ev_ui}",
                )

                # Partial RPC merge of gm_tools also writes valid top-level client_build & git_sha
                d3 = usc.update_scorecard_from_rpc_result(
                    sc_path,
                    {
                        "client_version": "V24.02",
                        "client_build": 3698585,
                        "git_sha": head_sha,
                        "journeys": {
                            "gm_tools": {
                                "passed": True,
                                "real_client_verified": True,
                                "log_errors": [],
                            }
                        },
                    },
                    git_sha=head_sha,
                    real=True,
                )
                self.assertIs(d3["journeys"]["gm_tools"]["passed"], True)
                ev_rpc = fg.evaluate_supervisor_journeys(
                    str(repo_dir),
                    attestation_path=str(sc_path),
                    start_ini_path="",
                    required_stage="interim_smoke",
                )
                self.assertIs(
                    ev_rpc["passed"],
                    False,
                    f"Partial RPC merge laundered bad_build={bad_build!r} past interim_smoke: {ev_rpc}",
                )

            # (b) Missing / "unknown" git_sha on 7 smoke journeys, then partial merges -> MUST fail interim_smoke!
            for bad_sha in (None, "unknown"):
                sc_sha = Path(td) / f"sc_sha_{bad_sha}.json"
                d_sha = usc.update_scorecard_from_rpc_result(
                    sc_sha,
                    {
                        "client_version": "V24.02",
                        "client_build": 3698585,
                        "git_sha": bad_sha,
                        "journeys": {
                            jid: {
                                "passed": True,
                                "real_client_verified": True,
                                "log_errors": [],
                            }
                            for jid in smoke_ids
                        },
                    },
                    git_sha=bad_sha,
                    real=True,
                )
                for jid in smoke_ids:
                    ent = d_sha["journeys"][jid]
                    self.assertIs(ent["passed"], False)
                    self.assertEqual(ent["status"], "provenance_missing")
                    self.assertIsNone(ent["git_sha"])

                usc.update_scorecard_from_rpc_result(
                    sc_sha,
                    {
                        "client_version": "V24.02",
                        "client_build": 3698585,
                        "git_sha": head_sha,
                        "journeys": {
                            "gm_tools": {
                                "passed": True,
                                "real_client_verified": True,
                                "log_errors": [],
                            }
                        },
                    },
                    git_sha=head_sha,
                    real=True,
                )
                ev_sha = fg.evaluate_supervisor_journeys(
                    str(repo_dir),
                    attestation_path=str(sc_sha),
                    start_ini_path="",
                    required_stage="interim_smoke",
                )
                self.assertIs(
                    ev_sha["passed"],
                    False,
                    f"Partial merge laundered bad_sha={bad_sha!r} past interim_smoke: {ev_sha}",
                )

    def test_bf_w7r2_01_legacy_v1_migration_valid_vs_missing_provenance(self):
        # Legacy v1 WITH valid top-level git_sha + client_build migrates cleanly as passed
        v1_valid = {
            "schema_version": 1,
            "git_sha": "abc1234def",
            "client_version": "V24.02",
            "client_build": 3698585,
            "real": True,
            "log_errors": [],
            "journeys": {
                "launch_login": {"passed": True, "log_errors": [], "evidence": "ok"},
            },
        }
        norm_ok = usc.normalize_scorecard_doc(v1_valid)
        self.assertIs(norm_ok["journeys"]["launch_login"]["passed"], True)
        self.assertEqual(norm_ok["journeys"]["launch_login"]["status"], "rpc_only_pass")

        # Legacy v1 WITHOUT valid client_build OR git_sha fails closed
        for bad_doc in (
            {
                "schema_version": 1,
                "git_sha": "abc1234def",
                "client_version": "V24.02",
                "client_build": 0,
                "real": True,
                "log_errors": [],
                "journeys": {"launch_login": {"passed": True, "log_errors": []}},
            },
            {
                "schema_version": 1,
                "git_sha": None,
                "client_version": "V24.02",
                "client_build": 3698585,
                "real": True,
                "log_errors": [],
                "journeys": {"launch_login": {"passed": True, "log_errors": []}},
            },
        ):
            norm_bad = usc.normalize_scorecard_doc(bad_doc)
            self.assertIs(norm_bad["journeys"]["launch_login"]["passed"], False)
            self.assertEqual(norm_bad["journeys"]["launch_login"]["status"], "provenance_missing")

    def test_bf_w7r2_02_offline_merge_rejects_missing_git_sha_and_never_stamps_head(self):
        with tempfile.TemporaryDirectory() as td:
            td_path = Path(td)
            sc_path = td_path / "supervisor_journeys.json"
            rpc_json = td_path / "rpc_no_sha.json"
            ui_json = td_path / "ui_no_sha.json"
            rpc_payload = {
                "client_version": "V24.02",
                "client_build": 3698585,
                "journeys": {
                    "launch_login": {
                        "passed": True,
                        "real_client_verified": True,
                        "log_errors": [],
                    }
                },
            }
            ui_payload = {
                "client_version": "V24.02",
                "client_build": 3698585,
                "log_errors": [],
                "journeys": {
                    "launch_login": {
                        "passed": True,
                        "ui_scenario": True,
                        "log_errors": [],
                        "steps": _make_steps(3),
                        "ui_steps_total": 3,
                        "failure": None,
                    }
                },
            }
            rpc_json.write_text(json.dumps(rpc_payload), encoding="utf-8")
            ui_json.write_text(json.dumps(ui_payload), encoding="utf-8")

            # (a) CLI --merge-rpc without git_sha in payload or --git-sha exits non-zero & writes nothing
            stderr_buf = io.StringIO()
            with mock.patch("sys.stderr", stderr_buf):
                rc_rpc = usc.main(["--scorecard", str(sc_path), "--merge-rpc", str(rpc_json)])
            self.assertEqual(rc_rpc, 2)
            self.assertFalse(sc_path.exists())
            self.assertIn("--git-sha", stderr_buf.getvalue())

            # (b) CLI --merge-ui without server_commit/git_sha in payload or --git-sha exits non-zero & writes nothing
            stderr_buf2 = io.StringIO()
            with mock.patch("sys.stderr", stderr_buf2):
                rc_ui = usc.main(["--scorecard", str(sc_path), "--merge-ui", str(ui_json)])
            self.assertEqual(rc_ui, 2)
            self.assertFalse(sc_path.exists())
            self.assertIn("--git-sha", stderr_buf2.getvalue())

            # (c) Programmatic merges with no git_sha leave git_sha=None and fail closed (never stamp HEAD!)
            empty = usc.make_empty_scorecard()
            m_rpc = usc.merge_rpc_results_into_scorecard(empty, rpc_payload, real=True)
            self.assertIsNone(m_rpc["git_sha"])
            self.assertIsNone(m_rpc["rpc_commit"])
            self.assertIsNone(m_rpc["journeys"]["launch_login"]["git_sha"])
            self.assertIs(m_rpc["journeys"]["launch_login"]["passed"], False)
            self.assertEqual(m_rpc["journeys"]["launch_login"]["status"], "provenance_missing")

            m_ui = usc.merge_ui_results_into_scorecard(empty, ui_payload, real=True)
            self.assertIsNone(m_ui["git_sha"])
            self.assertIsNone(m_ui["ui_commit"])
            self.assertIsNone(m_ui["journeys"]["launch_login"]["git_sha"])
            self.assertIs(m_ui["journeys"]["launch_login"]["passed"], False)
            self.assertIs(m_ui["journeys"]["launch_login"]["ui_scenario"], False)
            self.assertEqual(m_ui["journeys"]["launch_login"]["status"], "provenance_missing")

    def test_bf_w7r2_02_run_journeys_records_and_forwards_git_sha(self):
        rj = _load_run_journeys_module()
        with tempfile.TemporaryDirectory() as td:
            td_path = Path(td)
            single_out = td_path / "single"
            single_out.mkdir()
            srv_log = single_out / "server.log"
            cli_log = single_out / "real_client_1.log"
            srv_log.write_text("", encoding="utf-8")
            cli_log.write_text("", encoding="utf-8")

            journey_list = [{"id": "launch_login", "title": "Launch & Login"}]
            res_single, rc_single = rj.finalize_journey_run(
                out_dir=str(single_out),
                journey_list=journey_list,
                server_log_path=str(srv_log),
                client_logs=[str(cli_log)],
                client_app_path="/nonexistent/EVE.app",
                build_info={"build": 3698585, "version": "V24.02"},
                concurrent_clients_tested=1,
                should_launch_real_client=True,
                real_outcomes={
                    "launch_login": {
                        "passed": True,
                        "real_client_verified": True,
                        "evidence": "ok",
                    }
                },
                bridge_outcomes={},
                git_sha="1111111aaaaaaa",
            )
            self.assertEqual(rc_single, 0)
            self.assertEqual(res_single["git_sha"], "1111111aaaaaaa")
            self.assertEqual(res_single["server_commit"], "1111111aaaaaaa")
            disk_single = json.loads((single_out / "result.json").read_text(encoding="utf-8"))
            self.assertEqual(disk_single["git_sha"], "1111111aaaaaaa")
            self.assertEqual(disk_single["server_commit"], "1111111aaaaaaa")

            # merge_worker_results also persists git_sha & server_commit in result.json
            par_out = td_path / "parallel"
            worker_specs = rj.build_worker_plan(
                out_dir=str(par_out),
                journey_list=journey_list,
                workers=1,
                host="127.0.0.1",
            )
            w1_spec = worker_specs[0]
            os.makedirs(w1_spec["out_dir"], exist_ok=True)
            Path(w1_spec["server_log"]).write_text("", encoding="utf-8")
            worker_runs = [
                {
                    "worker_id": w1_spec["worker_id"],
                    "returncode": 0,
                    "result": res_single,
                    "error": "",
                    "stdio_log": str(Path(w1_spec["out_dir"]) / "worker_stdio.log"),
                }
            ]
            res_par, rc_par = rj.merge_worker_results(
                out_dir=str(par_out),
                journey_list=journey_list,
                worker_specs=worker_specs,
                worker_runs=worker_runs,
                client_app_path="/nonexistent/EVE.app",
                build_info={"build": 3698585, "version": "V24.02"},
                requested_workers=2,
                git_sha="2222222bbbbbbb",
            )
            self.assertEqual(rc_par, 0)
            self.assertEqual(res_par["git_sha"], "2222222bbbbbbb")
            self.assertEqual(res_par["server_commit"], "2222222bbbbbbb")
            disk_par = json.loads((par_out / "result.json").read_text(encoding="utf-8"))
            self.assertEqual(disk_par["git_sha"], "2222222bbbbbbb")
            self.assertEqual(disk_par["server_commit"], "2222222bbbbbbb")

            # record_rpc_scorecard forwards explicit / payload git_sha (never current HEAD)
            sc_path = td_path / "supervisor_journeys.json"
            updated = rj.record_rpc_scorecard(
                scorecard_path=str(sc_path),
                result_obj=res_par,
                out_dir=str(par_out),
                journey_list=journey_list,
                real=True,
                exit_code=rc_par,
                git_sha="2222222bbbbbbb",
            )
            self.assertEqual(updated["git_sha"], "2222222bbbbbbb")
            self.assertEqual(updated["rpc_commit"], "2222222bbbbbbb")
            self.assertEqual(updated["journeys"]["launch_login"]["git_sha"], "2222222bbbbbbb")
            self.assertIs(updated["journeys"]["launch_login"]["passed"], True)

    def test_mixed_payload_real_client_verified_never_stamps_unverified_journey_real(self):
        doc = usc.make_empty_scorecard()
        merged = usc.merge_rpc_results_into_scorecard(
            doc,
            {
                "client_version": "V24.02",
                "client_build": 3698585,
                "git_sha": "aaa1111",
                "journeys": {
                    "launch_login": {
                        "passed": True,
                        "real_client_verified": True,
                        "log_errors": [],
                    },
                    "station_ui": {
                        # Omitted real_client_verified (None) in a mixed payload
                        "passed": True,
                        "log_errors": [],
                    },
                    "undock_navigate": {
                        "passed": True,
                        "real_client_verified": False,
                        "log_errors": [],
                    },
                },
            },
            git_sha="aaa1111",
            real=None,
        )
        ll = merged["journeys"]["launch_login"]
        st = merged["journeys"]["station_ui"]
        un = merged["journeys"]["undock_navigate"]
        self.assertIs(ll["rpc_real"], True)
        self.assertIs(ll["real"], True)
        self.assertIs(ll["passed"], True)
        self.assertIs(st["rpc_real"], False)
        self.assertIs(st["real"], False)
        self.assertIs(st["rpc_passed"], False)
        self.assertIs(st["passed"], False)
        self.assertTrue(any("real_client_verified=true" in e for e in st["rpc_log_errors"]))
        self.assertIs(un["rpc_real"], False)
        self.assertIs(un["real"], False)
        self.assertIs(un["rpc_passed"], False)
        self.assertIs(un["passed"], False)


class TestPython39ASTCompliance(unittest.TestCase):
    def test_all_modified_and_added_host_scripts_are_python_39_ast_compatible(self):
        targets = (
            HARNESS_DIR / "ui_scenario_scorecard.py",
            HARNESS_DIR / "playtester.py",
            HARNESS_DIR / "run_journeys",
            HARNESS_DIR / "test_ui_scenario_wiring.py",
        )
        for path in targets:
            src = path.read_text(encoding="utf-8")
            tree = ast.parse(src, filename=str(path), feature_version=(3, 9))
            # Check for PEP 604 `X | Y` inside annotations when file lacks future annotations
            has_future_ann = any(
                isinstance(node, ast.ImportFrom)
                and node.module == "__future__"
                and any(alias.name == "annotations" for alias in node.names)
                for node in tree.body[:20]
            )
            if not has_future_ann:
                for node in ast.walk(tree):
                    if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
                        anns = [node.returns] + [
                            a.annotation for a in (node.args.args + node.args.kwonlyargs)
                        ]
                        for ann in anns:
                            if ann is not None:
                                for sub in ast.walk(ann):
                                    self.assertFalse(
                                        isinstance(sub, ast.BinOp) and isinstance(sub.op, ast.BitOr),
                                        f"{path.name}: runtime PEP 604 union without future annotations",
                                    )

        # Also verify actual Python 3.9 interpreter execution if /usr/bin/python3 is 3.9+
        sys_py = Path("/usr/bin/python3")
        if sys_py.is_file():
            proc = subprocess.run(
                [
                    str(sys_py),
                    "-m",
                    "py_compile",
                    str(HARNESS_DIR / "ui_scenario_scorecard.py"),
                    str(HARNESS_DIR / "playtester.py"),
                    str(HARNESS_DIR / "run_journeys"),
                    str(HARNESS_DIR / "test_ui_scenario_wiring.py"),
                ],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)


if __name__ == "__main__":
    unittest.main()
