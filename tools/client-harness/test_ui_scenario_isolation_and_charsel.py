#!/usr/bin/env python3
"""Unit tests for UI scenario primary character DB resolution and EVE client settings isolation.

Covers:
1. Resolving the seeded primary character's actual name from scenario `harness_world.sqlite`
   (`SELECT name FROM characters WHERE character_id = ?`) with safe fallback when the DB or
   row is absent, and end-to-end flow through `_provision_extra_characters` and
   `charsel_listed_all_characters`.
2. Deterministic per-scenario EVE client `/settingsprofile=<name>` isolation for `--ui-scenarios`
   and `ScenarioRunner` so stale `core_char_*.dat` in `--continuous` soak's `settings/` or
   `settings_Default/` never leaks into `station_ui` or `undock_navigate`, while preserving
   `--continuous` soak behavior and failing closed on invalid/reserved/symlinked paths.
"""

from __future__ import annotations

import json
import os
import sqlite3
import sys
import tempfile
import types
import unittest
from pathlib import Path
from unittest import mock

HARNESS_DIR = Path(__file__).resolve().parent
if str(HARNESS_DIR) not in sys.path:
    sys.path.insert(0, str(HARNESS_DIR))

import playtester  # noqa: E402
import ui_scenario_scorecard as usc  # noqa: E402


def _create_world_db_with_characters(db_path: Path, rows) -> Path:
    db_path.parent.mkdir(parents=True, exist_ok=True)
    conn = sqlite3.connect(str(db_path))
    try:
        conn.execute(
            """
            CREATE TABLE IF NOT EXISTS characters (
                character_id INTEGER PRIMARY KEY,
                user_id INTEGER NOT NULL,
                name TEXT NOT NULL,
                corporation_id INTEGER NOT NULL DEFAULT 1000170,
                alliance_id INTEGER,
                station_id INTEGER DEFAULT 60003760,
                structure_id INTEGER,
                solar_system_id INTEGER NOT NULL DEFAULT 30000142,
                active_ship_id INTEGER NOT NULL DEFAULT 100000001,
                balance_cents INTEGER NOT NULL DEFAULT 100000000000,
                activity_status TEXT,
                version INTEGER NOT NULL DEFAULT 1,
                record_json TEXT NOT NULL DEFAULT '{}'
            )
            """
        )
        for char_id, user_id, name in rows:
            conn.execute(
                "INSERT INTO characters (character_id, user_id, name) VALUES (?, ?, ?)",
                (int(char_id), int(user_id), name),
            )
        conn.commit()
    finally:
        conn.close()
    return db_path


def _make_fake_stage_dir(root: Path, name: str = "staged_client") -> Path:
    stage_dir = root / name
    exe = stage_dir / "bin64" / "exefile"
    exe.parent.mkdir(parents=True, exist_ok=True)
    exe.write_text("#!/bin/sh\n", encoding="utf-8")
    return stage_dir


class TestPrimaryCharacterNameResolutionAndCharsel(unittest.TestCase):
    def test_seeded_sqlite_aura_capsuleer_resolves_and_evaluates_charsel(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            db_path = _create_world_db_with_characters(
                root / "world" / "harness_world.sqlite",
                [
                    (90000001, 1, "Aura Capsuleer"),
                    (90000002, 1, "Aura Two"),
                ],
            )
            self.assertEqual(
                playtester.resolve_seeded_character_name_from_db(db_path, 90000001),
                "Aura Capsuleer",
            )

            args = playtester.parse_args(
                [
                    "--worktree",
                    str(playtester.REPO_ROOT),
                    "--staged-app",
                    str(_make_fake_stage_dir(root)),
                    "--no-github-sync",
                ]
            )
            runner = playtester.ScenarioRunner(args, scenario_paths=[], out_dir=root / "out")
            runner.world_db_path = db_path
            runner._active_starting_state = {
                "account": "demo",
                "password": "demo-secret",
                "char_id": 90000001,
                "defer_char_select": True,
                "extra_characters": [{"name": "Aura Two"}],
            }

            primary_name = runner._resolve_primary_character_name()
            self.assertEqual(primary_name, "Aura Capsuleer")

            # Passing case with both primary and extra listed (deduped when expected includes primary)
            post_ok = {
                "charsel_state": {"active": True, "names": ["Aura Capsuleer", "Aura Two"], "slot_count": 2},
                "session": {},
            }
            for expected_chars in (["Aura Capsuleer", "Aura Two"], ["Aura Two"]):
                ok, chk, msg = playtester.evaluate_scenario_checks(
                    {"charsel_listed_all_characters": True},
                    {},
                    post_ok,
                    {"action_ok": True, "flight_recorder": {}},
                    context={
                        "primary_character_name": primary_name,
                        "expected_characters": expected_chars,
                    },
                )
                self.assertTrue(ok, f"expected pass for {expected_chars!r}: {chk}: {msg}")

            # Missing primary character must fail
            post_missing_primary = {
                "charsel_state": {"active": True, "names": ["Aura Two"], "slot_count": 1},
                "session": {},
            }
            ok_mp, chk_mp, msg_mp = playtester.evaluate_scenario_checks(
                {"charsel_listed_all_characters": True},
                {},
                post_missing_primary,
                {"action_ok": True, "flight_recorder": {}},
                context={"primary_character_name": primary_name, "expected_characters": ["Aura Two"]},
            )
            self.assertFalse(ok_mp)
            self.assertEqual(chk_mp, "charsel_listed_all_characters")
            self.assertIn("Aura Capsuleer", msg_mp)

            # Missing extra character must fail
            post_missing_extra = {
                "charsel_state": {"active": True, "names": ["Aura Capsuleer"], "slot_count": 1},
                "session": {},
            }
            ok_me, chk_me, msg_me = playtester.evaluate_scenario_checks(
                {"charsel_listed_all_characters": True},
                {},
                post_missing_extra,
                {"action_ok": True, "flight_recorder": {}},
                context={
                    "primary_character_name": primary_name,
                    "expected_characters": ["Aura Capsuleer", "Aura Two"],
                },
            )
            self.assertFalse(ok_me)
            self.assertEqual(chk_me, "charsel_listed_all_characters")
            self.assertIn("Aura Two", msg_me)

            # Wrong primary name (stale Demo Pilot instead of seeded Aura Capsuleer) must fail
            post_wrong_primary = {
                "charsel_state": {"active": True, "names": ["Demo Pilot", "Aura Two"], "slot_count": 2},
                "session": {},
            }
            ok_wp, chk_wp, msg_wp = playtester.evaluate_scenario_checks(
                {"charsel_listed_all_characters": True},
                {},
                post_wrong_primary,
                {"action_ok": True, "flight_recorder": {}},
                context={
                    "primary_character_name": primary_name,
                    "expected_characters": ["Aura Two"],
                },
            )
            self.assertFalse(ok_wp)
            self.assertEqual(chk_wp, "charsel_listed_all_characters")
            self.assertIn("Aura Capsuleer", msg_wp)

    def test_seeded_sqlite_demo_pilot_resolves_demo_pilot(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            db_path = _create_world_db_with_characters(
                root / "world" / "harness_world.sqlite",
                [(90000001, 1, "Demo Pilot")],
            )
            args = playtester.parse_args(
                [
                    "--worktree",
                    str(playtester.REPO_ROOT),
                    "--staged-app",
                    str(_make_fake_stage_dir(root)),
                    "--no-github-sync",
                ]
            )
            runner = playtester.ScenarioRunner(args, scenario_paths=[], out_dir=root / "out")
            runner.world_db_path = db_path
            runner._active_starting_state = {"account": "demo", "char_id": 90000001}

            self.assertEqual(runner._resolve_primary_character_name(), "Demo Pilot")

            ok, chk, msg = playtester.evaluate_scenario_checks(
                {"charsel_listed_all_characters": True},
                {},
                {"charsel_state": {"active": True, "names": ["Demo Pilot", "Aura Two"]}, "session": {}},
                {"action_ok": True, "flight_recorder": {}},
                context={
                    "primary_character_name": runner._resolve_primary_character_name(),
                    "expected_characters": ["Demo Pilot", "Aura Two"],
                },
            )
            self.assertTrue(ok, f"{chk}: {msg}")

    def test_missing_db_missing_table_and_missing_row_fallback_cleanly(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            missing_db = root / "does_not_exist.sqlite"
            self.assertIsNone(playtester.resolve_seeded_character_name_from_db(missing_db, 90000001))
            # Must never create an empty SQLite file as a side effect
            self.assertFalse(missing_db.exists())
            self.assertIsNone(playtester.resolve_seeded_character_name_from_db(None, 90000001))
            self.assertIsNone(playtester.resolve_seeded_character_name_from_db(missing_db, 0))
            self.assertIsNone(playtester.resolve_seeded_character_name_from_db(missing_db, -1))

            # SQLite DB without characters table
            no_table_db = root / "no_table.sqlite"
            conn = sqlite3.connect(str(no_table_db))
            conn.execute("CREATE TABLE other (id INTEGER PRIMARY KEY)")
            conn.commit()
            conn.close()
            self.assertIsNone(playtester.resolve_seeded_character_name_from_db(no_table_db, 90000001))

            # SQLite DB with characters table but missing char_id row & whitespace row
            missing_row_db = _create_world_db_with_characters(
                root / "missing_row.sqlite",
                [
                    (90000099, 2, "Other Pilot"),
                    (90000005, 1, "   "),
                ],
            )
            self.assertIsNone(playtester.resolve_seeded_character_name_from_db(missing_row_db, 90000001))
            self.assertIsNone(playtester.resolve_seeded_character_name_from_db(missing_row_db, 90000005))

            args = playtester.parse_args(
                [
                    "--worktree",
                    str(playtester.REPO_ROOT),
                    "--staged-app",
                    str(_make_fake_stage_dir(root)),
                    "--no-github-sync",
                ]
            )
            runner = playtester.ScenarioRunner(args, scenario_paths=[], out_dir=root / "out")

            # Fallback order when DB/row absent: starting_state.character_name -> Demo Pilot / Scenario <user>
            runner.world_db_path = missing_db
            runner._active_starting_state = {"account": "demo", "char_id": 90000001}
            self.assertEqual(runner._resolve_primary_character_name(), "Demo Pilot")

            runner._active_starting_state = {
                "account": "demo",
                "char_id": 90000001,
                "character_name": "Explicit Pilot",
            }
            self.assertEqual(runner._resolve_primary_character_name(), "Explicit Pilot")

            runner.world_db_path = missing_row_db
            runner._active_starting_state = {"account": "custom_acct", "char_id": 90000001}
            self.assertEqual(runner._resolve_primary_character_name(), "Scenario custom_acct")

    def test_run_single_scenario_launch_login_resolves_db_primary_name_end_to_end(self):
        scen = playtester.load_scenario_file(usc.SCENARIOS_DIR / "launch_login.json")
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            stage_dir = _make_fake_stage_dir(root)
            args = playtester.parse_args(
                [
                    "--worktree",
                    str(playtester.REPO_ROOT),
                    "--staged-app",
                    str(stage_dir),
                    "--ui-scenario",
                    "launch_login",
                    "--out",
                    str(root / "out"),
                    "--no-github-sync",
                ]
            )
            runner = playtester.ScenarioRunner(args)
            runner.eve_settings_root = root / "ccp_eve"

            def _fake_start_server(reset_db: bool = True) -> bool:
                _create_world_db_with_characters(
                    runner.world_db_path,
                    [(90000001, 1, "Aura Capsuleer")],
                )
                slog = runner.current_run_dir / "server.log"
                slog.write_text("eve-server listening\n", encoding="utf-8")
                return True

            class _FakeUnboundMgr:
                def GetCharactersToSelect(self):
                    return [
                        types.SimpleNamespace(characterName="  Aura Capsuleer  "),
                        types.SimpleNamespace(characterName="aura capsuleer"),
                    ]

                def CreateCharacterWithDoll(self, *_args):
                    return 90000002

            fake_bridge = types.ModuleType("evomu_bridge")

            def _install_hook(sm, host="127.0.0.1", port=26000):
                sm.RemoteSvc = lambda svc: _FakeUnboundMgr() if svc == "charUnboundMgr" else mock.MagicMock()
                return mock.MagicMock()

            fake_bridge.install_service_manager_hook = _install_hook

            def _make_rpc(listed_names):
                def _call(method, params=None, timeout=15.0):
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
                    if method == "get_state" or atype == "wait":
                        is_hangar = bool(
                            runner.current_run_dir.exists()
                            and getattr(_call, "entered_hangar", False)
                        )
                        if atype == "wait" and act.get("wait_ms") == 1500:
                            is_hangar = True
                        return {
                            "action_ok": True,
                            "post_state": {
                                "client_version": "V24.02",
                                "client_build": "3698585",
                                "active_view": "hangar" if is_hangar else "charsel",
                                "charsel_state": {"active": True, "names": list(listed_names), "slot_count": len(listed_names)},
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
                    return {"ok": True, "flight_recorder": {"macho_calls": []}}

                return _call

            def _fake_start_client():
                slog = runner.current_run_dir / "server.log"
                with slog.open("a", encoding="utf-8") as sf:
                    sf.write(
                        "accepted native machonet connection\n"
                        "dispatching rpc call user_id=Some(1) charUnboundMgr.GetCharacterSelectionData\n"
                    )
                runner._last_boot_result = {
                    "ok": True,
                    "active_view": "charsel",
                    "charsel_state": {"active": True, "names": ["Aura Capsuleer", "Aura Two"]},
                    "flight_recorder": {
                        "macho_calls": [
                            {"service": "charUnboundMgr", "method": "GetCharacterSelectionData", "status": "OK"}
                        ]
                    },
                }
                return True

            runner.start_server = _fake_start_server
            runner.stop_server = lambda: None
            runner.start_client = _fake_start_client
            runner.stop_client = lambda: None
            runner._capture_failure_screenshot = lambda _p: None
            runner.rpc = mock.Mock()
            runner.rpc.call.side_effect = _make_rpc(["Aura Capsuleer", "Aura Two"])

            with mock.patch.dict(sys.modules, {"evomu_bridge": fake_bridge}), \
                 mock.patch.object(runner, "_run_destiny_parity_check", return_value=None):
                entry_pass, _meta_pass = runner.run_single_scenario(scen)
            self.assertTrue(entry_pass["passed"], f"launch_login should pass: {entry_pass.get('failure')}")
            self.assertEqual(entry_pass["ui_steps_passed"], 3)
            self.assertEqual(runner._active_expected_characters, ["Aura Capsuleer", "Aura Two"])

            # Verify failing case when Aura Capsuleer is missing from charsel
            scen_short = json.loads(json.dumps(scen))
            scen_short["steps"][0]["wait_until"]["timeout_ms"] = 50
            scen_short["steps"][0]["wait_until"]["poll_interval_ms"] = 10
            runner.rpc.call.side_effect = _make_rpc(["Aura Two"])
            with mock.patch.dict(sys.modules, {"evomu_bridge": fake_bridge}), \
                 mock.patch.object(runner, "_run_destiny_parity_check", return_value=None):
                entry_fail, _ = runner.run_single_scenario(scen_short)
            self.assertFalse(entry_fail["passed"])
            self.assertIn("charsel_listed_all_characters", entry_fail["failure"]["reason"])
            self.assertIn("Aura Capsuleer", entry_fail["failure"]["reason"])


class TestUiScenarioEveSettingsIsolation(unittest.TestCase):
    def test_derive_ui_scenario_settings_profile_is_deterministic_and_distinct(self):
        p_station_1 = playtester.derive_ui_scenario_settings_profile(
            "station_ui", run_scope="/tmp/run_a/station_ui"
        )
        p_station_1_repeat = playtester.derive_ui_scenario_settings_profile(
            "station_ui", run_scope="/tmp/run_a/station_ui"
        )
        p_undock_1 = playtester.derive_ui_scenario_settings_profile(
            "undock_navigate", run_scope="/tmp/run_a/undock_navigate"
        )
        p_station_2 = playtester.derive_ui_scenario_settings_profile(
            "station_ui", run_scope="/tmp/run_b/station_ui"
        )

        self.assertEqual(p_station_1, p_station_1_repeat)
        self.assertNotEqual(p_station_1, p_undock_1)
        self.assertNotEqual(p_station_1, p_station_2)
        for prof in (p_station_1, p_undock_1, p_station_2):
            self.assertTrue(prof.startswith("evomu_ui_"))
            self.assertNotIn(prof.lower(), ("", "default"))
            self.assertEqual(
                playtester.validate_eve_settings_profile(prof, allow_empty=False, allow_default=False),
                prof,
            )

    def test_continuous_soak_behavior_preserved_unchanged(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            stage_dir = _make_fake_stage_dir(root)
            eve_root = root / "ccp_eve"
            default_settings = playtester.resolve_eve_settings_dir(
                stage_dir, "", settings_root=eve_root
            )
            default_settings.mkdir(parents=True, exist_ok=True)
            soak_char_dat = default_settings / "core_char_90000001.dat"
            soak_char_dat.write_bytes(b"continuous-soak-window-layout")

            default_named = playtester.resolve_eve_settings_dir(
                stage_dir, "Default", settings_root=eve_root
            )
            default_named.mkdir(parents=True, exist_ok=True)
            default_named_dat = default_named / "core_char_90000001.dat"
            default_named_dat.write_bytes(b"default-profile-char-dat")

            args = playtester.parse_args(
                [
                    "--worktree",
                    str(playtester.REPO_ROOT),
                    "--staged-app",
                    str(stage_dir),
                    "--continuous",
                    "--no-github-sync",
                ]
            )
            runner = playtester.PlaytesterRunner(args)
            runner.eve_settings_root = eve_root
            runner.current_run_dir = root / "cont_run"
            runner.current_run_dir.mkdir(parents=True)
            cfg = runner.current_run_dir / "inclient_cfg.json"
            cfg.write_text(json.dumps({"window_width": 1280, "window_height": 800}), encoding="utf-8")
            runner.stop_client = lambda: None
            runner._crashmon_pids = lambda: set()
            runner._host_gm_port_for_client = lambda ensure=False: 0
            runner.write_inclient_cfg = lambda: cfg
            runner.rpc = types.SimpleNamespace(
                ping=lambda: True,
                call=lambda *_a, **_kw: {"session": {"charid": 90000001}},
            )

            captured = []

            class _FakeProc:
                pid = 7001

                def poll(self):
                    return None

            def _fake_popen(cmd, **kw):
                captured.append((list(cmd), dict(kw.get("env") or {})))
                return _FakeProc()

            with mock.patch.object(playtester.sys, "platform", "darwin"), \
                 mock.patch.object(playtester, "mint_sso_jwt_via_server", return_value="jwt_cont"), \
                 mock.patch.object(playtester.subprocess, "Popen", side_effect=_fake_popen):
                self.assertTrue(runner.start_client())

            self.assertEqual(len(captured), 1)
            cmd, env = captured[0]
            self.assertFalse(any(arg.startswith("/settingsprofile=") for arg in cmd))
            self.assertNotIn("EVOMU_SETTINGS_PROFILE", env)
            self.assertTrue((default_settings / "core_public__.yaml").is_file())
            # Continuous soak's core_char_90000001.dat and settings_Default are preserved byte-for-byte
            self.assertEqual(soak_char_dat.read_bytes(), b"continuous-soak-window-layout")
            self.assertEqual(default_named_dat.read_bytes(), b"default-profile-char-dat")

    def test_stale_soak_and_default_core_char_dat_cannot_leak_into_ui_scenarios(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            stage_dir = _make_fake_stage_dir(root)
            eve_root = root / "ccp_eve"
            out_dir = root / "ui_out"

            # Pre-seed stale continuous soak settings/ AND settings_Default/ with open Market core_char_90000001.dat
            soak_dir = playtester.resolve_eve_settings_dir(stage_dir, "", settings_root=eve_root)
            soak_dir.mkdir(parents=True, exist_ok=True)
            soak_char_dat = soak_dir / "core_char_90000001.dat"
            soak_char_dat.write_bytes(b"stale-market-window-from-soak")
            soak_pub_yaml = soak_dir / "core_public__.yaml"
            soak_pub_yaml.write_text("soak-original-yaml\n", encoding="utf-8")

            default_dir = playtester.resolve_eve_settings_dir(stage_dir, "Default", settings_root=eve_root)
            default_dir.mkdir(parents=True, exist_ok=True)
            default_char_dat = default_dir / "core_char_90000001.dat"
            default_char_dat.write_bytes(b"stale-market-window-from-default")

            # Also pre-seed a stale file in station_ui's deterministic isolated profile (simulating prior hard crash)
            station_scen_dir = out_dir / "station_ui"
            expected_station_prof = playtester.derive_ui_scenario_settings_profile(
                "station_ui", run_scope=station_scen_dir
            )
            stale_station_settings = playtester.resolve_eve_settings_dir(
                stage_dir, expected_station_prof, settings_root=eve_root
            )
            stale_station_settings.mkdir(parents=True, exist_ok=True)
            (stale_station_settings / "core_char_90000001.dat").write_bytes(b"stale-crashed-run-char-dat")
            (stale_station_settings / "core_user_1.dat").write_bytes(b"stale-crashed-run-user-dat")

            args = playtester.parse_args(
                [
                    "--worktree",
                    str(playtester.REPO_ROOT),
                    "--staged-app",
                    str(stage_dir),
                    "--ui-scenario",
                    "station_ui",
                    "--ui-scenario",
                    "undock_navigate",
                    "--out",
                    str(out_dir),
                    "--no-github-sync",
                ]
            )
            runner = playtester.ScenarioRunner(args)
            runner.eve_settings_root = eve_root

            launched = []

            class _FakeProc:
                pid = 9999991
                returncode = None

                def poll(self):
                    return None

                def kill(self):
                    self.returncode = -9

                def wait(self, timeout=None):
                    return 0

            def _fake_popen(cmd, **kw):
                env = dict(kw.get("env") or {})
                prof = env.get("EVOMU_SETTINGS_PROFILE", "")
                iso_dir = playtester.resolve_eve_settings_dir(stage_dir, prof, settings_root=eve_root)
                files_at_launch = sorted(p.name for p in iso_dir.iterdir()) if iso_dir.is_dir() else []
                # Simulate EVE.app writing core_char_90000001.dat during scenario execution
                (iso_dir / "core_char_90000001.dat").write_bytes(f"written-by-{prof}".encode("utf-8"))
                launched.append(
                    {
                        "cmd": list(cmd),
                        "env": env,
                        "profile": prof,
                        "iso_dir": iso_dir,
                        "files_at_launch": files_at_launch,
                        "cfg_json": json.loads((runner.current_run_dir / "inclient_cfg.json").read_text(encoding="utf-8")),
                    }
                )
                return _FakeProc()

            def _minimal_scenario(sid: str):
                return {
                    "id": sid,
                    "title": f"Minimal {sid}",
                    "starting_state": {"account": "demo", "password": "demo-secret", "char_id": 90000001},
                    "steps": [
                        {
                            "id": "noop_wait",
                            "action": {"type": "wait", "wait_ms": 10},
                            "checks": {"no_client_exception": True, "no_error_reply": True},
                        }
                    ],
                }

            runner.start_server = lambda reset_db=True: True
            runner.stop_server = lambda: None
            runner._crashmon_pids = lambda: set()
            runner._host_gm_port_for_client = lambda ensure=False: 0
            runner._mint_scenario_sso_token = lambda: "jwt_scen"
            runner._capture_failure_screenshot = lambda _p: None
            runner.rpc = mock.Mock()
            runner.rpc.ping.return_value = True
            runner.rpc.call.return_value = {
                "ok": True,
                "action_ok": True,
                "post_state": {"active_view": "hangar", "session": {"charid": 90000001}},
                "flight_recorder": {
                    "macho_calls": [],
                    "scatters_observed": [],
                    "log_exceptions": [],
                    "quasar_errors": [],
                    "macho_exceptions": [],
                },
            }

            with mock.patch.object(playtester.sys, "platform", "darwin"), \
                 mock.patch.object(playtester.os, "killpg", return_value=None), \
                 mock.patch.object(playtester.subprocess, "Popen", side_effect=_fake_popen), \
                 mock.patch.object(runner, "_run_destiny_parity_check", return_value=None):
                e1, m1 = runner.run_single_scenario(_minimal_scenario("station_ui"))
                e2, m2 = runner.run_single_scenario(_minimal_scenario("undock_navigate"))

            self.assertTrue(e1["passed"], e1.get("failure"))
            self.assertTrue(e2["passed"], e2.get("failure"))
            self.assertEqual(len(launched), 2)

            rec_station, rec_undock = launched[0], launched[1]
            self.assertEqual(rec_station["profile"], expected_station_prof)
            self.assertEqual(m1["settings_profile"], rec_station["profile"])
            self.assertEqual(m2["settings_profile"], rec_undock["profile"])
            self.assertNotEqual(rec_station["profile"], rec_undock["profile"])

            for rec in (rec_station, rec_undock):
                prof = rec["profile"]
                self.assertIn(f"/settingsprofile={prof}", rec["cmd"])
                self.assertEqual(rec["env"].get("EVOMU_SETTINGS_PROFILE"), prof)
                self.assertEqual(rec["cfg_json"].get("settings_profile"), prof)
                # At client launch time, ONLY fresh core_public__.yaml existed (stale .dat wiped!)
                self.assertEqual(rec["files_at_launch"], ["core_public__.yaml"])
                # Auto-generated isolated settings dir was cleaned up on teardown!
                self.assertFalse(rec["iso_dir"].exists())

            # Continuous soak's settings/ and settings_Default/ were NEVER modified or deleted!
            self.assertEqual(soak_char_dat.read_bytes(), b"stale-market-window-from-soak")
            self.assertEqual(soak_pub_yaml.read_text(encoding="utf-8"), "soak-original-yaml\n")
            self.assertEqual(default_char_dat.read_bytes(), b"stale-market-window-from-default")

    def test_explicit_settings_profile_resets_between_scenarios_without_touching_default(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            stage_dir = _make_fake_stage_dir(root)
            eve_root = root / "ccp_eve"

            soak_dir = playtester.resolve_eve_settings_dir(stage_dir, "", settings_root=eve_root)
            soak_dir.mkdir(parents=True, exist_ok=True)
            (soak_dir / "core_char_90000001.dat").write_bytes(b"keep-soak")

            args = playtester.parse_args(
                [
                    "--worktree",
                    str(playtester.REPO_ROOT),
                    "--staged-app",
                    str(stage_dir),
                    "--ui-scenario",
                    "station_ui",
                    "--settings-profile",
                    "evomu_custom_ci",
                    "--out",
                    str(root / "out"),
                    "--no-github-sync",
                ]
            )
            runner = playtester.ScenarioRunner(args)
            runner.eve_settings_root = eve_root

            seen_files = []

            class _FakeProc:
                pid = 9999992
                returncode = None

                def poll(self):
                    return None

                def kill(self):
                    self.returncode = -9

                def wait(self, timeout=None):
                    return 0

            def _fake_popen(cmd, **kw):
                self.assertIn("/settingsprofile=evomu_custom_ci", cmd)
                iso_dir = playtester.resolve_eve_settings_dir(
                    stage_dir, "evomu_custom_ci", settings_root=eve_root
                )
                seen_files.append(sorted(p.name for p in iso_dir.iterdir()))
                (iso_dir / "core_char_90000001.dat").write_bytes(b"from-prior-scenario")
                return _FakeProc()

            runner.start_server = lambda reset_db=True: True
            runner.stop_server = lambda: None
            runner._crashmon_pids = lambda: set()
            runner._host_gm_port_for_client = lambda ensure=False: 0
            runner._mint_scenario_sso_token = lambda: "jwt_scen"
            runner._capture_failure_screenshot = lambda _p: None
            runner.rpc = mock.Mock()
            runner.rpc.ping.return_value = True
            runner.rpc.call.return_value = {
                "ok": True,
                "action_ok": True,
                "post_state": {"active_view": "hangar", "session": {"charid": 90000001}},
                "flight_recorder": {
                    "macho_calls": [],
                    "scatters_observed": [],
                    "log_exceptions": [],
                    "quasar_errors": [],
                    "macho_exceptions": [],
                },
            }

            scen_a = {
                "id": "station_ui",
                "title": "A",
                "starting_state": {"account": "demo", "char_id": 90000001},
                "steps": [{"id": "s1", "action": {"type": "wait", "wait_ms": 10}, "checks": {}}],
            }
            scen_b = {
                "id": "undock_navigate",
                "title": "B",
                "starting_state": {"account": "demo", "char_id": 90000001},
                "steps": [{"id": "s1", "action": {"type": "wait", "wait_ms": 10}, "checks": {}}],
            }

            with mock.patch.object(playtester.sys, "platform", "darwin"), \
                 mock.patch.object(playtester.os, "killpg", return_value=None), \
                 mock.patch.object(playtester.subprocess, "Popen", side_effect=_fake_popen), \
                 mock.patch.object(runner, "_run_destiny_parity_check", return_value=None):
                e1, _ = runner.run_single_scenario(scen_a)
                e2, _ = runner.run_single_scenario(scen_b)

            self.assertTrue(e1["passed"])
            self.assertTrue(e2["passed"])
            # Scenario 2 saw ONLY fresh core_public__.yaml (core_char_90000001.dat from Scenario 1 was reset!)
            self.assertEqual(seen_files, [["core_public__.yaml"], ["core_public__.yaml"]])
            self.assertEqual((soak_dir / "core_char_90000001.dat").read_bytes(), b"keep-soak")

    def test_fail_closed_validation_symlink_guard_and_non_darwin_wine_compatibility(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            stage_dir = _make_fake_stage_dir(root)
            eve_root = root / "ccp_eve"
            cfg = root / "inclient_cfg.json"
            cfg.write_text("{}", encoding="utf-8")

            # 1. Invalid / path-traversal settings profiles fail closed everywhere
            invalid_profiles = [
                "../settings",
                "foo/bar",
                "foo\\bar",
                "evomu..ui",
                "bad space",
                "-leading-dash",
                "_leading_underscore",
                "bad\x00null",
                "a" * 65,
            ]
            for bad in invalid_profiles:
                with self.assertRaises(ValueError, msg=f"validate should reject {bad!r}"):
                    playtester.validate_eve_settings_profile(bad, allow_empty=True, allow_default=True)
                with self.assertRaises(ValueError, msg=f"launch env/cmd should reject {bad!r}"):
                    playtester.build_client_launch_env_and_cmd(
                        stage_dir / "bin64" / "exefile",
                        stage_dir,
                        cfg,
                        root / "logs",
                        macho_port=26000,
                        gateway_port=26005,
                        rpc_port=26099,
                        sso_token="tok",
                        settings_profile=bad,
                        base_env={},
                    )
                with self.assertRaises(ValueError, msg=f"stage_playtester_client should reject {bad!r}"):
                    playtester.stage_playtester_client(
                        stage_dir,
                        cfg,
                        26099,
                        settings_profile=bad,
                        eve_settings_root=eve_root,
                    )
                with self.assertRaises(ValueError, msg=f"reset should reject {bad!r}"):
                    playtester.reset_isolated_eve_settings_dir(stage_dir, bad, settings_root=eve_root)
                with self.assertRaises(ValueError, msg=f"cleanup should reject {bad!r}"):
                    playtester.cleanup_isolated_eve_settings_dir(stage_dir, bad, settings_root=eve_root)

            # 2. Empty and reserved Default profiles cannot be reset, cleaned up, or used by ScenarioRunner
            for reserved in ("", "Default", "default", "DEFAULT"):
                with self.assertRaises(ValueError, msg=f"reset must refuse {reserved!r}"):
                    playtester.reset_isolated_eve_settings_dir(stage_dir, reserved, settings_root=eve_root)
                with self.assertRaises(ValueError, msg=f"cleanup must refuse {reserved!r}"):
                    playtester.cleanup_isolated_eve_settings_dir(stage_dir, reserved, settings_root=eve_root)
                with self.assertRaises(ValueError, msg=f"stage reset must refuse {reserved!r}"):
                    playtester.stage_playtester_client(
                        stage_dir,
                        cfg,
                        26099,
                        settings_profile=reserved,
                        eve_settings_root=eve_root,
                        reset_settings_profile=True,
                    )

            bad_scen_args = playtester.parse_args(
                [
                    "--worktree",
                    str(playtester.REPO_ROOT),
                    "--staged-app",
                    str(stage_dir),
                    "--ui-scenario",
                    "station_ui",
                    "--settings-profile",
                    "Default",
                    "--no-github-sync",
                ]
            )
            with self.assertRaises(ValueError):
                playtester.ScenarioRunner(bad_scen_args)

            # 3. Symlinked settings_<profile> pointing at continuous soak's settings/ fails closed
            soak_dir = playtester.resolve_eve_settings_dir(stage_dir, "", settings_root=eve_root)
            soak_dir.mkdir(parents=True, exist_ok=True)
            victim_dat = soak_dir / "core_char_90000001.dat"
            victim_dat.write_bytes(b"do-not-delete-via-symlink")
            symlink_settings = soak_dir.parent / "settings_evomu_ui_symlink_trap"
            os.symlink(str(soak_dir), str(symlink_settings))
            with self.assertRaises(ValueError):
                playtester.reset_isolated_eve_settings_dir(
                    stage_dir, "evomu_ui_symlink_trap", settings_root=eve_root
                )
            with self.assertRaises(ValueError):
                playtester.cleanup_isolated_eve_settings_dir(
                    stage_dir, "evomu_ui_symlink_trap", settings_root=eve_root
                )
            with self.assertRaises(ValueError):
                playtester.stage_playtester_client(
                    stage_dir,
                    cfg,
                    26099,
                    settings_profile="evomu_ui_symlink_trap",
                    eve_settings_root=eve_root,
                    reset_settings_profile=True,
                )
            self.assertEqual(victim_dat.read_bytes(), b"do-not-delete-via-symlink")

            # 4. Non-directory file at isolated settings path fails closed
            file_trap = soak_dir.parent / "settings_evomu_ui_file_trap"
            file_trap.write_text("not a dir", encoding="utf-8")
            with self.assertRaises(ValueError):
                playtester.reset_isolated_eve_settings_dir(
                    stage_dir, "evomu_ui_file_trap", settings_root=eve_root
                )
            with self.assertRaises(ValueError):
                playtester.cleanup_isolated_eve_settings_dir(
                    stage_dir, "evomu_ui_file_trap", settings_root=eve_root
                )

            # 5. Cleanup of non-existent valid isolated dir returns False cleanly
            self.assertFalse(
                playtester.cleanup_isolated_eve_settings_dir(
                    stage_dir, "evomu_ui_never_created", settings_root=eve_root
                )
            )

            # 6. Non-darwin (Linux/Wine) still emits /settingsprofile=<name> without writing ~/Library
            fake_home = root / "linux_home"
            fake_home.mkdir()
            with mock.patch.object(playtester.sys, "platform", "linux"), \
                 mock.patch.dict(os.environ, {"HOME": str(fake_home)}):
                playtester.stage_playtester_client(
                    stage_dir,
                    cfg,
                    26099,
                    settings_profile="evomu_ui_station_ui_1234abcd",
                    reset_settings_profile=True,
                )
                env_linux, cmd_linux = playtester.build_client_launch_env_and_cmd(
                    stage_dir / "bin64" / "exefile",
                    stage_dir,
                    cfg,
                    root / "logs",
                    macho_port=26000,
                    gateway_port=26005,
                    rpc_port=26099,
                    sso_token="tok",
                    settings_profile="evomu_ui_station_ui_1234abcd",
                    base_env={},
                    platform_name="linux",
                )
            self.assertIn("/settingsprofile=evomu_ui_station_ui_1234abcd", cmd_linux)
            self.assertEqual(env_linux.get("EVOMU_SETTINGS_PROFILE"), "evomu_ui_station_ui_1234abcd")
            self.assertFalse((fake_home / "Library").exists())

    def test_cleanup_runs_even_when_scenario_fails_mid_run(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            stage_dir = _make_fake_stage_dir(root)
            eve_root = root / "ccp_eve"
            out_dir = root / "out_fail"

            soak_dir = playtester.resolve_eve_settings_dir(stage_dir, "", settings_root=eve_root)
            soak_dir.mkdir(parents=True, exist_ok=True)
            soak_dat = soak_dir / "core_char_90000001.dat"
            soak_dat.write_bytes(b"preserve-soak-on-fail")

            args = playtester.parse_args(
                [
                    "--worktree",
                    str(playtester.REPO_ROOT),
                    "--staged-app",
                    str(stage_dir),
                    "--ui-scenario",
                    "station_ui",
                    "--out",
                    str(out_dir),
                    "--no-github-sync",
                ]
            )
            runner = playtester.ScenarioRunner(args)
            runner.eve_settings_root = eve_root
            runner.start_server = lambda reset_db=True: True
            runner.stop_server = lambda: None
            runner._crashmon_pids = lambda: set()
            runner._host_gm_port_for_client = lambda ensure=False: 0
            runner._mint_scenario_sso_token = lambda: "jwt_fail"
            runner._capture_failure_screenshot = lambda _p: None

            created_iso_dirs = []

            class _FailingProc:
                pid = 9999993
                returncode = 1

                def poll(self):
                    return 1

                def kill(self):
                    pass

                def wait(self, timeout=None):
                    return 1

            def _fake_popen(cmd, **kw):
                prof = (kw.get("env") or {}).get("EVOMU_SETTINGS_PROFILE", "")
                iso_dir = playtester.resolve_eve_settings_dir(stage_dir, prof, settings_root=eve_root)
                self.assertTrue(iso_dir.is_dir())
                created_iso_dirs.append(iso_dir)
                return _FailingProc()

            scen = {
                "id": "station_ui",
                "title": "Failing launch",
                "starting_state": {"account": "demo", "char_id": 90000001},
                "steps": [{"id": "s1", "action": {"type": "wait", "wait_ms": 10}, "checks": {}}],
            }
            with mock.patch.object(playtester.sys, "platform", "darwin"), \
                 mock.patch.object(playtester.os, "killpg", return_value=None), \
                 mock.patch.object(playtester.subprocess, "Popen", side_effect=_fake_popen), \
                 mock.patch.object(runner, "_run_destiny_parity_check", return_value=None):
                entry, _meta = runner.run_single_scenario(scen)

            self.assertFalse(entry["passed"])
            self.assertEqual(len(created_iso_dirs), 1)
            self.assertFalse(created_iso_dirs[0].exists())
            self.assertEqual(soak_dat.read_bytes(), b"preserve-soak-on-fail")

    def test_profile_slug_normalizes_spaces_and_rejects_invalid_inputs(self):
        with tempfile.TemporaryDirectory() as td:
            spaced = Path(td) / "App Support" / "EVE Build"
            spaced.mkdir(parents=True)
            slug = playtester.resolve_eve_profile_slug(spaced, server_host="127.0.0.1")
            self.assertNotIn(" ", slug)
            self.assertNotIn("/", slug)
            self.assertTrue(slug.endswith("_app_support_eve_build_127.0.0.1"))

            with self.assertRaises(ValueError):
                playtester.resolve_eve_profile_slug("", server_host="127.0.0.1")
            with self.assertRaises(ValueError):
                playtester.resolve_eve_profile_slug(None, server_host="127.0.0.1")
            with self.assertRaises(ValueError):
                playtester.resolve_eve_profile_slug(spaced, server_host="../evil")
            with self.assertRaises(ValueError):
                playtester.resolve_eve_settings_dir(spaced, "evomu_ui_ok", settings_root="")


if __name__ == "__main__":
    unittest.main()
