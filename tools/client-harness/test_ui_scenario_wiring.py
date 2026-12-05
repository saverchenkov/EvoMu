#!/usr/bin/env python3
"""Unit tests for Step 4 UI scenario catalog wiring and dual-layer RPC+UI scorecard.

Covers:
  - All 6 existing UI scenario JSON files under `tools/client-harness/scenarios/`
    exist, parse, pass `ScenarioRunner` validation, total exactly 358 steps, and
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
    def test_all_six_scenarios_exist_validate_and_total_358_steps(self):
        expected_map = {
            "launch_login": ("launch_login.json", "launch_login", 3, True),
            "station_ui": ("station_ui.json", "station_ui", 34, True),
            "undock_navigate": ("undock_navigate.json", "undock_navigate", 18, True),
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

        self.assertEqual(total_steps, 358)
        cat_res = usc.validate_catalog_files(loader=playtester.load_scenario_file)
        self.assertTrue(cat_res["ok"], cat_res["errors"])
        self.assertEqual(cat_res["scenario_count"], 6)
        self.assertEqual(cat_res["total_steps"], 358)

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
        self.assertEqual(migrated["coverage_summary"]["ui_steps_total"], 358)
        self.assertEqual(
            migrated["coverage_summary"]["formatted"],
            "rpc_passed: 18/29, ui_passed: 0/6 (0/358 steps)",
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
                "rpc_passed: 25/29, ui_passed: 0/6 (0/358 steps)",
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
                        "steps": _make_steps(18),
                        "ui_steps_total": 18,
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

            # RPC counts completely preserved; UI shows 5/6 and 291/358 steps (3+34+18+61+41+134)
            self.assertEqual(d2["coverage_summary"]["rpc_passed"], 25)
            self.assertEqual(d2["coverage_summary"]["ui_passed"], 5)
            self.assertEqual(d2["coverage_summary"]["ui_steps_passed"], 291)
            self.assertEqual(d2["coverage_summary"]["ui_steps_total"], 358)
            self.assertEqual(
                d2["coverage_summary"]["formatted"],
                "rpc_passed: 25/29, ui_passed: 5/6 (291/358 steps)",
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
            self.assertEqual(d2["coverage_summary"]["dual_verified_journeys"], 4)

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
            self.assertEqual(pve4["status"], "passed")
            self.assertIs(pve4["ui_scenario"], True)
            self.assertEqual(pve4["ui_steps_passed"], 108)
            self.assertEqual(pve4["ui_steps_total"], 108)
            self.assertEqual(pve4["ui_failure_screenshots"], [])
            self.assertEqual(d4["coverage_summary"]["ui_passed"], 6)
            self.assertEqual(d4["coverage_summary"]["ui_steps_passed"], 358)
            self.assertEqual(d4["coverage_summary"]["ui_steps_total"], 358)
            self.assertEqual(d4["coverage_summary"]["dual_verified_journeys"], 5)
            self.assertEqual(
                d4["coverage_summary"]["formatted"],
                "rpc_passed: 26/29, ui_passed: 6/6 (358/358 steps)",
            )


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
            self.assertEqual(ll["status"], "passed")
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
                "rpc_passed: 2/29, ui_passed: 1/6 (4/358 steps)",
            )

    def test_run_journeys_scorecard_helper_and_parallel_worker_cmd_exclusion(self):
        rj = _load_run_journeys_module()
        with tempfile.TemporaryDirectory() as td:
            sc_path = Path(td) / "supervisor_journeys.json"
            # Pre-seed UI pass for station_ui
            usc.update_scorecard_from_ui_result(
                sc_path,
                {
                    "client_version": "V24.02",
                    "client_build": 3698585,
                    "server_commit": "ui_sha_1111",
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
                git_sha="ui_sha_1111",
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
            self.assertIn("rpc_passed: 1/29, ui_passed: 1/6 (34/358 steps)", err_buf.getvalue())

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
            self.assertEqual(listed["total_steps"], 358)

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
            self.assertIn("rpc_passed: 0/29, ui_passed: 1/6 (3/358 steps)", out_merge.getvalue())

            out_sum = io.StringIO()
            with contextlib.redirect_stdout(out_sum):
                self.assertEqual(
                    usc.main(["--summarize", "--scorecard", str(sc_path), "--json"]),
                    0,
                )
            sum_obj = json.loads(out_sum.getvalue())
            self.assertEqual(sum_obj["ui_passed"], 1)
            self.assertEqual(sum_obj["ui_steps_passed"], 3)
            self.assertEqual(sum_obj["ui_steps_total"], 358)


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
