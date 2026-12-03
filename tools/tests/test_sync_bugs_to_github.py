from __future__ import annotations

import contextlib
import io
import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

TOOLS_DIR = Path(__file__).resolve().parents[1]
if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))

import sync_bugs_to_github as sync_mod


class FakeGitHubCLI:
    """In-memory `gh` subprocess mock tracking created issues and posted comments."""

    def __init__(self) -> None:
        self.created_issues = []
        self.comments = []
        self.reopened = []
        self.labels_created = []
        self._next_num = 100

    def _read_body_file(self, cmd: list[str]) -> str:
        idx = cmd.index("--body-file")
        with open(cmd[idx + 1], "r", encoding="utf-8") as fh:
            return fh.read()

    def _option_value(self, cmd: list[str], flag: str) -> str:
        idx = cmd.index(flag)
        return cmd[idx + 1]

    def __call__(self, cmd, **kwargs):  # type: ignore[no-untyped-def]
        if cmd[:3] == ["gh", "label", "create"]:
            self.labels_created.append(cmd[3])
            return subprocess.CompletedProcess(cmd, 0, stdout="", stderr="")

        if cmd[:3] == ["gh", "issue", "list"]:
            term = self._option_value(cmd, "--search")
            json_fields = (
                set(self._option_value(cmd, "--json").split(","))
                if "--json" in cmd
                else {"number", "title", "state"}
            )
            limit = int(self._option_value(cmd, "--limit")) if "--limit" in cmd else 20
            matches = []
            for issue in self.created_issues:
                # Match the quoted search fragment inside `--search` (`"..." in:body`).
                fragment = term.split('"')[1] if '"' in term else term
                if fragment in issue["body"]:
                    row = {
                        "number": issue["number"],
                        "title": issue["title"],
                        "state": issue["state"],
                    }
                    if "body" in json_fields:
                        row["body"] = issue["body"]
                    matches.append(row)
                    if len(matches) >= limit:
                        break
            return subprocess.CompletedProcess(cmd, 0, stdout=json.dumps(matches), stderr="")

        if cmd[:3] == ["gh", "issue", "create"]:
            self._next_num += 1
            num = self._next_num
            body = self._read_body_file(cmd)
            title = self._option_value(cmd, "--title")
            labels = self._option_value(cmd, "--label").split(",") if "--label" in cmd else []
            url = f"https://github.com/saverchenkov/EvoMu/issues/{num}"
            self.created_issues.append(
                {
                    "number": num,
                    "title": title,
                    "labels": labels,
                    "body": body,
                    "state": "OPEN",
                    "url": url,
                }
            )
            return subprocess.CompletedProcess(cmd, 0, stdout=url + "\n", stderr="")

        if cmd[:3] == ["gh", "issue", "comment"]:
            num = int(cmd[3])
            body = self._read_body_file(cmd)
            self.comments.append({"number": num, "body": body})
            return subprocess.CompletedProcess(cmd, 0, stdout="", stderr="")

        if cmd[:3] == ["gh", "issue", "reopen"]:
            num = int(cmd[3])
            self.reopened.append(num)
            for issue in self.created_issues:
                if issue["number"] == num:
                    issue["state"] = "OPEN"
            return subprocess.CompletedProcess(cmd, 0, stdout="", stderr="")

        raise AssertionError(f"Unexpected command invoked in test: {cmd}")


def _make_crash_bundle(
    *,
    stack_hash: int,
    trace: str,
    stack_key: str = "",
    flight_recorder: list | None = None,
    server_logs_before: list | None = None,
    server_logs_after: list | None = None,
    session: dict | None = None,
    extra: dict | None = None,
) -> dict:
    bundle = {
        "schema_version": 1,
        "report_source": "exception",
        "timestamp": "2026-11-18T12:00:00Z",
        "stack_hash": stack_hash,
        "stack_key": stack_key,
        "trace": trace,
        "session": (
            {
                "character_id": 2100000001,
                "character_name": "Playtester Alpha",
                "solar_system_id": 30000142,
                "solar_system_name": "Jita",
                "ship_type_name": "Rifter",
                "station_id": 60003760,
            }
            if session is None
            else session
        ),
        "flight_recorder": [] if flight_recorder is None else flight_recorder,
        "server_logs_before": [] if server_logs_before is None else server_logs_before,
        "server_logs_after": [] if server_logs_after is None else server_logs_after,
    }
    if extra:
        bundle.update(extra)
    return bundle


def _make_zero_gateway_bundles_1096_to_1118() -> list[dict]:
    """Builds 12 realistic `#1096..#1118`-style bundles where MachoNet worked but 0 gateway requests reached the server."""
    macho_calls = [
        {"offset_ms": -420, "service": "invbroker", "method": "GetInventory", "status": "OK", "duration_micros": 1100},
        {"offset_ms": -120, "service": "alert", "method": "SendClientStackTraceAlert", "status": "OK", "duration_micros": 400},
    ]
    macho_logs = [
        "2026-11-16T08:00:00Z INFO eve_server::router::dispatch: [invbroker] GetInventory ok",
    ]
    specs = [
        (
            1096,
            "skin_browser.py:55",
            'Traceback (most recent call last):\n  File "packages/cosmetics/skin_browser.py", line 55, in Open\n'
            '  File "packages/eve_public/quasar.py", line 58, in send_request\n'
            "ServerException: ServerException(status_code=500, status_message=invalid character on request) "
            'response_wrapper = dispatched { seconds: 1794158000 nanos: 100 } [Quasar descriptor note]',
        ),
        (
            1101,
            "nes_store.py:112",
            'Traceback (most recent call last):\n  File "packages/vgs/nes_store.py", line 112, in FetchOffers\n'
            "ServerException: ServerException(status_code=500, status_message=invalid character on request) "
            "response_wrapper = dispatched { seconds: 1794158005 nanos: 200 }",
        ),
        (
            1103,
            "quasar_catalog.py:90",
            'Traceback (most recent call last):\n  File "packages/eve_public/quasar.py", line 58, in _dispatch\n'
            "ServerException: ServerException(status_code=500, status_message=invalid character on request)",
        ),
        (
            1106,
            "ship_skins.py:210",
            'Traceback (most recent call last):\n  File "packages/cosmetics/ship_skins.py", line 210, in GetLicenses\n'
            '  File "packages/eve_public/quasar.py", line 91, in call\n'
            "RuntimeError: Could not fetch owned ship cosmetic licenses: ServerException(status_code=500)",
        ),
        (
            1107,
            "evermarks.py:42",
            'Traceback (most recent call last):\n  File "packages/lp/evermarks.py", line 42, in Balance\n'
            "ServerException: ServerException(status_code=500, status_message=invalid character on request)",
        ),
        (
            1108,
            "plex_vault.py:88",
            'Traceback (most recent call last):\n  File "packages/plex/plex_vault.py", line 88, in Refresh\n'
            '  File "packages/publicgateway/request_messenger.py", line 140, in Send\n'
            "GenericInternalServerError: Request: Get PLEX balance: 500 - InternalServerError - Request timed out.",
        ),
        (
            1109,
            "plex_market.py:19",
            'Traceback (most recent call last):\n  File "packages/plex/plex_market.py", line 19, in OpenWallet\n'
            "GenericInternalServerError: Request: Get PLEX balance: 500 - InternalServerError - Request timed out.",
        ),
        (
            1110,
            "mercenary_den.py:73",
            'Traceback (most recent call last):\n  File "packages/sov/mercenary_den.py", line 73, in Load\n'
            "ServerException: ServerException(status_code=500, status_message=invalid character on request)",
        ),
        (
            1111,
            "freelance_jobs.py:144",
            'Traceback (most recent call last):\n  File "packages/jobs/freelance_jobs.py", line 144, in List\n'
            "ServerException: ServerException(status_code=500, status_message=invalid character on request)",
        ),
        (
            1112,
            "air_opportunities.py:301",
            'Traceback (most recent call last):\n  File "packages/air/air_opportunities.py", line 301, in Fetch\n'
            "ServerException: ServerException(status_code=500, status_message=invalid character on request)",
        ),
        (
            1113,
            "daily_goals.py:64",
            'Traceback (most recent call last):\n  File "packages/campaigns/daily_goals.py", line 64, in Claim\n'
            "CampaignRequestError: Public gateway campaign request failed",
        ),
        (
            1118,
            "paragon_hub.py:215",
            'Traceback (most recent call last):\n  File "packages/paragon/paragon_hub.py", line 215, in QueryEmblems\n'
            "ServerException: ServerException(status_code=500, status_message=invalid character on request)",
        ),
    ]
    return [
        _make_crash_bundle(
            stack_hash=-(100000 + issue_id),
            stack_key=loc,
            trace=trace,
            flight_recorder=list(macho_calls),
            server_logs_before=list(macho_logs),
        )
        for issue_id, loc, trace in specs
    ]


class SyncBugsTriageDedupTests(unittest.TestCase):
    def test_twelve_zero_server_request_tracebacks_produce_one_issue_and_comment_tracebacks(self) -> None:
        bundles = [
            _make_crash_bundle(
                stack_hash=-(5000 + idx),
                stack_key=f"mod_{idx}.py:{10 + idx}",
                trace=(
                    f'Traceback (most recent call last):\n'
                    f'  File "eve/client/script/ui/mod_{idx}.py", line {10 + idx}, in Handler{idx}\n'
                    f"RuntimeError: distinct failure #{idx}"
                ),
                session={},
                extra={"server_request_count": 0},
            )
            for idx in range(12)
        ]

        fake_gh = FakeGitHubCLI()
        with mock.patch.object(sync_mod, "check_gh_installed", return_value=True), mock.patch.object(
            sync_mod.subprocess, "run", side_effect=fake_gh
        ):
            ensured: set[str] = set()
            issue_ids = [
                sync_mod.create_or_update_issue("saverchenkov/EvoMu", b, 1, ensured, dry_run=False)
                for b in bundles
            ]

        self.assertEqual(len(set(issue_ids)), 1)
        self.assertEqual(len(fake_gh.created_issues), 1)
        self.assertEqual(len(fake_gh.comments), 11)
        created = fake_gh.created_issues[0]
        self.assertTrue(created["title"].startswith("[Environment]"))
        self.assertIn("environment", created["labels"])
        self.assertIn("Session Server Requests:** `0`", created["body"])
        self.assertIn("distinct failure #0", created["body"])
        for idx in range(1, 12):
            self.assertIn(f"distinct failure #{idx}", fake_gh.comments[idx - 1]["body"])

    def test_empty_telemetry_without_explicit_count_collapses_crashes_as_zero_server_requests(self) -> None:
        b1 = _make_crash_bundle(
            stack_hash=-111,
            trace='Traceback (most recent call last):\n  File "a.py", line 1, in f\nKeyError: "x"',
            session={},
        )
        b2 = _make_crash_bundle(
            stack_hash=-222,
            trace='Traceback (most recent call last):\n  File "b.py", line 2, in g\nValueError: "y"',
            session={},
        )
        self.assertEqual(sync_mod._effective_bundle_hash(b1), sync_mod._effective_bundle_hash(b2))
        title, labels = sync_mod.build_issue_title_and_labels(b1)
        self.assertIn("Zero server requests", title)
        self.assertIn("environment", labels)

    def test_mismatched_client_and_server_build_produces_one_issue_and_comments(self) -> None:
        bundles = [
            _make_crash_bundle(
                stack_hash=-(7000 + idx),
                trace=(
                    f'Traceback (most recent call last):\n'
                    f'  File "eve/client/script/ui/view_{idx}.py", line {20 + idx}, in Open\n'
                    f"AttributeError: missing attr_{idx}"
                ),
                extra={
                    "handshake": {"client_build": 3698400, "server_build": 3698585},
                    "server_request_count": 0,
                },
            )
            for idx in range(5)
        ]

        fake_gh = FakeGitHubCLI()
        with mock.patch.object(sync_mod, "check_gh_installed", return_value=True), mock.patch.object(
            sync_mod.subprocess, "run", side_effect=fake_gh
        ):
            ensured: set[str] = set()
            for b in bundles:
                sync_mod.create_or_update_issue("saverchenkov/EvoMu", b, 1, ensured, dry_run=False)

        self.assertEqual(len(fake_gh.created_issues), 1)
        self.assertEqual(len(fake_gh.comments), 4)
        created = fake_gh.created_issues[0]
        self.assertEqual(
            created["title"],
            "[Environment] Client/server build mismatch (client=3698400, server=3698585)",
        )
        self.assertIn("environment", created["labels"])
        self.assertIn("Handshake Client Build:** `3698400`", created["body"])
        self.assertIn("Server Build:** `3698585`", created["body"])
        for idx in range(1, 5):
            self.assertIn(f"missing attr_{idx}", fake_gh.comments[idx - 1]["body"])

    def test_log_derived_build_mismatch_and_non_mismatch_negative_case(self) -> None:
        log_mismatch_bundle = _make_crash_bundle(
            stack_hash=-8123,
            trace='Traceback (most recent call last):\n  File "login.py", line 10, in Go\nRuntimeError: disconnected',
            server_logs_before=[
                "2026-11-18T12:00:00Z WARN eve_machonet::handshake: Handshake Failed - Boot Build Mismatch (Boot Build is 3698100 but should be at least 3698585)"
            ],
        )
        fault = sync_mod.classify_environment_fault(log_mismatch_bundle)
        self.assertIsNotNone(fault)
        assert fault is not None
        self.assertEqual(fault[0], "build_mismatch")
        self.assertEqual(fault[1], "env:build_mismatch:client=3698100:server=3698585")

        matching_bundle = _make_crash_bundle(
            stack_hash=-8124,
            trace='Traceback (most recent call last):\n  File "map.pyj", line 412, in Open\nTypeError: bad',
            flight_recorder=[{"service": "map", "method": "GetSystems", "status": "OK", "duration_micros": 100}],
            extra={"handshake": {"client_build": 3698585, "server_build": "3698585"}},
        )
        self.assertIsNone(sync_mod.classify_environment_fault(matching_bundle))

    def test_same_exception_from_client_crash_and_client_python_report_collapses(self) -> None:
        crash_bundle = _make_crash_bundle(
            stack_hash=-514675905,
            stack_key="",
            trace=(
                "EXCEPTION #26 logged at 11/16/2026 11:24:30 : unhandled exception\n\n"
                "Formatted exception info:\n"
                "RuntimeError: Cannot sleep for more than 24 hours. 86400 seconds is the maximum.\n\n"
                "Thrown at:\n"
                "<pre>/app/client/eve/client/script/ui/services/godma.py(1782) ActualStopEffect\n"
                "EXCEPTION END\n"
            ),
            flight_recorder=[{"service": "godma", "method": "GetState", "status": "OK", "duration_micros": 500}],
        )
        playtester_bundle = {
            "report_source": "f12_manual",
            "timestamp": "2026-11-16T11:24:30Z",
            "stack_hash": -7386150587313191239,
            "stack_key": "playtester:client-python:client_traceback",
            "step": 41995,
            "trace": (
                "logmodule.LogException Traceback (most recent call last):\n"
                '  File "C:\\client\\eve\\client\\script\\ui\\services\\godma.py", line 1782, in ActualStopEffect\n'
                "    blue.pyos.synchro.SleepWallclock(ms)\n"
                "RuntimeError: Cannot sleep for more than 24 hours. 86400 seconds is the maximum.\n"
            ),
            "manual_report": {
                "report_key": "playtester_step41995_abcd",
                "category_id": "client-python",
                "category_name": "client_traceback",
                "title": "python-error in godma.py:1782",
                "description": "Hit sleep error during step 41995",
            },
            "flight_recorder": [{"service": "godma", "method": "GetState", "status": "OK", "duration_micros": 500}],
            "session": {"character_id": 2100000001, "solar_system_name": "Jita"},
        }

        self.assertEqual(
            sync_mod._effective_bundle_hash(dict(crash_bundle)),
            sync_mod._effective_bundle_hash(dict(playtester_bundle)),
        )

        # Verify both arrival orders produce exactly 1 GitHub issue sequentially.
        for first, second in ((crash_bundle, playtester_bundle), (playtester_bundle, crash_bundle)):
            fake_gh = FakeGitHubCLI()
            with mock.patch.object(sync_mod, "check_gh_installed", return_value=True), mock.patch.object(
                sync_mod.subprocess, "run", side_effect=fake_gh
            ):
                ensured: set[str] = set()
                id1 = sync_mod.create_or_update_issue("saverchenkov/EvoMu", dict(first), 1, ensured, dry_run=False)
                id2 = sync_mod.create_or_update_issue("saverchenkov/EvoMu", dict(second), 2, ensured, dry_run=False)
            self.assertEqual(id1, id2)
            self.assertEqual(len(fake_gh.created_issues), 1)
            self.assertEqual(len(fake_gh.comments), 1)

        # Verify LogTraceback + CALLSTACK + wrapper frame (like #1140 + #1141) also collapses.
        log_tb_crash = _make_crash_bundle(
            stack_hash=-514675905,
            trace=(
                "STACKTRACE #6 logged at 11/16/2026 11:19:19 : Unexpectedly got shipID = None\n\n"
                "Traced at:\n"
                "/app/client/eve/client/script/ui/shared/fitting/clientDogmaLocation.py(275) _MakeShipActive\n"
                "/app/client/evomu_site.py(131) _wrapped\n"
            ),
            flight_recorder=[{"service": "dogmaIM", "method": "GetLocation", "status": "OK", "duration_micros": 300}],
        )
        log_tb_f12 = {
            "report_source": "f12_manual",
            "stack_hash": -7386150587313191999,
            "stack_key": "playtester:client-python:client_traceback",
            "step": 41970,
            "trace": (
                "log.LogTraceback args=('Unexpectedly got shipID = None',) kwargs={}\n"
                "None\n\n"
                "CALLSTACK:\n"
                '  File "C:/client/eve/client/script/ui/shared/fitting/clientDogmaLocation.py", line 275, in _MakeShipActive\n'
            ),
            "manual_report": {
                "report_key": "playtester_step41970_efgh",
                "category_id": "client-python",
                "category_name": "client_traceback",
                "title": "python-error in clientDogmaLocation.py:275",
            },
            "flight_recorder": [{"service": "dogmaIM", "method": "GetLocation", "status": "OK", "duration_micros": 300}],
            "session": {"character_id": 2100000001},
        }
        self.assertEqual(
            sync_mod._effective_bundle_hash(log_tb_crash),
            sync_mod._effective_bundle_hash(log_tb_f12),
        )

        # Verify batch dry-run collapses the pair into one created issue + one comment.
        with tempfile.TemporaryDirectory() as tmpdir:
            qdir = Path(tmpdir)
            (qdir / "01_f12.json").write_text(json.dumps(playtester_bundle), encoding="utf-8")
            (qdir / "02_crash.json").write_text(json.dumps(crash_bundle), encoding="utf-8")
            buf = io.StringIO()
            with contextlib.redirect_stdout(buf):
                rc = sync_mod.main(["--queue-dir", str(qdir), "--dry-run"])
            out = buf.getvalue()
            self.assertEqual(rc, 0)
            self.assertEqual(out.count("[dry-run] Would create issue with title:"), 1)
            self.assertEqual(out.count("[dry-run] Would post comment to #999999:"), 1)
            self.assertIn("[Client Crash] RuntimeError: Cannot sleep for more than 24 hours.", out)

    def test_replay_1096_to_1118_zero_gateway_requests_dry_run_yields_one_env_issue(self) -> None:
        bundles = _make_zero_gateway_bundles_1096_to_1118()
        self.assertEqual(len(bundles), 12)

        with tempfile.TemporaryDirectory() as tmpdir:
            qdir = Path(tmpdir)
            for idx, bundle in enumerate(bundles):
                (qdir / f"bundle_{idx:02d}.json").write_text(json.dumps(bundle), encoding="utf-8")

            buf = io.StringIO()
            with contextlib.redirect_stdout(buf):
                rc = sync_mod.main(["--queue-dir", str(qdir), "--dry-run"])
            out = buf.getvalue()

        self.assertEqual(rc, 0)
        self.assertEqual(out.count("[dry-run] Would create issue with title:"), 1)
        self.assertEqual(out.count("[dry-run] Would post comment to #999999:"), 11)
        self.assertIn(
            "[Environment] Zero gateway requests reached server (misconfigured gateway) (labels: bug,environment)",
            out,
        )
        self.assertIn("CampaignRequestError", out)
        self.assertIn("Get PLEX balance", out)
        self.assertIn("Processed 12/12 incident file(s)", out)

    def test_gateway_request_reaching_server_is_not_classified_as_zero_gateway_requests(self) -> None:
        server_seen_bundle = _make_crash_bundle(
            stack_hash=-99001,
            trace='Traceback (most recent call last):\n  File "packages/cosmetics/skin_browser.py", line 55, in Open\n'
            "ServerException: ServerException(status_code=500, status_message=server internal failure)",
            flight_recorder=[{"service": "invbroker", "method": "GetInventory", "status": "OK", "duration_micros": 100}],
            server_logs_before=[
                "2026-11-16T08:00:00Z WARN eve_server::quasar_grpc: Quasar gRPC public request returned non-200 status",
            ],
        )
        self.assertIsNone(sync_mod.classify_environment_fault(server_seen_bundle))

    def test_manual_ui_report_and_mollycoddled_uthread_regressions(self) -> None:
        # Matches `client_bug_reporting_suite.rs` manual fixture expectations.
        manual_ui = {
            "report_source": "f12_manual",
            "stack_hash": 987654321,
            "stack_key": "UI",
            "trace": "",
            "manual_report": {
                "report_key": "EBR-0001-ABCDEF",
                "category_id": "UI",
                "title": "Capacitor ring flickers",
                "client_build": 3698585,
            },
            "flight_recorder": [],
            "server_logs_before": [],
            "server_logs_after": [],
        }
        self.assertIsNone(sync_mod.classify_environment_fault(manual_ui))
        title, labels = sync_mod.build_issue_title_and_labels(manual_ui)
        self.assertEqual(title, "[Bug Report][UI] Capacitor ring flickers")
        self.assertEqual(labels, ["bug", "player-reported"])

        # Verify `_effective_bundle_hash` is strictly idempotent on MollycoddledUthread even without trace.
        molly = {"stack_hash": -1040548311, "stack_key": "MollycoddledUthread in foo.py", "trace": ""}
        h1 = sync_mod._effective_bundle_hash(molly)
        h2 = sync_mod._effective_bundle_hash(molly)
        self.assertEqual(h1, h2)
        self.assertNotEqual(h1, -1040548311)

    def test_bf1344_01_evomu_site_log_exception_prefers_throw_site_over_callstack(self) -> None:
        trace_a = (
            "log.general.LogException args=(RuntimeError('missing attribute: foo'),) kwargs={}\n"
            "Traceback (most recent call last):\n"
            '  File "eve/client/script/ui/inflight/scanner.py", line 412, in DoScan\n'
            "    self.ScanArea()\n"
            "RuntimeError: missing attribute: foo\n"
            "CALLSTACK:\n"
            '  File "carbon/common/lib/uthread2.py", line 111, in wrapper\n'
            "    res = {'k': 'val: with colon'}\n"
        )
        exc_class, msg, loc = sync_mod.parse_traceback_summary(trace_a, "")
        self.assertEqual(exc_class, "RuntimeError")
        self.assertEqual(msg, "missing attribute: foo")
        self.assertEqual(loc, "scanner.py:412 in DoScan")

        trace_b = (
            "log.general.LogException args=(RuntimeError('missing attribute: foo'),) kwargs={}\n"
            "Traceback (most recent call last):\n"
            '  File "eve/client/script/ui/shared/neocom/wallet.py", line 88, in OpenWallet\n'
            "    self.LoadBalance()\n"
            "RuntimeError: missing attribute: foo\n"
            "CALLSTACK:\n"
            '  File "carbon/common/lib/uthread2.py", line 111, in wrapper\n'
            "    res = {'k': 'val: with colon'}\n"
        )
        bundle_a = _make_crash_bundle(stack_hash=-6001, trace=trace_a)
        bundle_b = _make_crash_bundle(stack_hash=-6002, trace=trace_b)
        trace_a_alt_callstack = (
            "log.general.LogException args=(RuntimeError('missing attribute: foo'),) kwargs={}\n"
            "Traceback (most recent call last):\n"
            '  File "eve/client/script/ui/inflight/scanner.py", line 412, in DoScan\n'
            "    self.ScanArea()\n"
            "RuntimeError: missing attribute: foo\n"
            "CALLSTACK:\n"
            '  File "carbon/common/lib/other_caller.py", line 999, in OtherEntry\n'
            "    x = {'a': 1}\n"
        )
        bundle_a_alt = _make_crash_bundle(stack_hash=-6003, trace=trace_a_alt_callstack)
        self.assertEqual(
            sync_mod._effective_bundle_hash(bundle_a),
            sync_mod._effective_bundle_hash(bundle_a_alt),
        )
        self.assertNotEqual(
            sync_mod._effective_bundle_hash(bundle_a),
            sync_mod._effective_bundle_hash(bundle_b),
        )

    def test_bf1344_01_log_traceback_args_variants_and_callstack_fallback(self) -> None:
        trace_mod = (
            "logmodule.LogTraceback args=('channel open failed: timeout=30s',) kwargs={}\n"
            "CALLSTACK:\n"
            '  File "eve/client/script/ui/shared/neocom/wallet.py", line 88, in OpenWallet\n'
        )
        self.assertEqual(
            sync_mod.parse_traceback_summary(trace_mod, ""),
            ("LogTraceback", "channel open failed: timeout=30s", "wallet.py:88 in OpenWallet"),
        )

        trace_qual = (
            "service.CoreMixIn.LogTraceback args=('service crash: code 42', 'extra') kwargs={'verbose': True}\n"
            "CALLSTACK:\n"
            '  File "eve/client/script/ui/shared/agency.py", line 19, in Load\n'
        )
        self.assertEqual(
            sync_mod.parse_traceback_summary(trace_qual, ""),
            ("LogTraceback", "service crash: code 42 extra", "agency.py:19 in Load"),
        )

        trace_logexc = (
            "log.general.LogException args=('scan aborted: no probe',) kwargs={}\n"
            "NoneType: None\n"
            "CALLSTACK:\n"
            '  File "eve/client/script/ui/probe.py", line 55, in Launch\n'
        )
        self.assertEqual(
            sync_mod.parse_traceback_summary(trace_logexc, ""),
            ("LogException", "scan aborted: no probe", "probe.py:55 in Launch"),
        )

    def test_bf1344_01_pre_frame_spaces_and_pyj_pyc_wrappers(self) -> None:
        trace_pre = (
            "<pre>C:/Program Files (x86)/EVE Online (Dev)/eve/client/script/ui/my window.py(88) OnOpen\n"
            "<pre>C:/Program Files (x86)/EVE Online (Dev)/eve/common/lib/moniker.pyj(14) Call\n"
            "<pre>C:/Program Files (x86)/EVE Online (Dev)/evomu_site.pyc(120) _wrap\n"
            "KeyError: 'foo'\n"
        )
        self.assertEqual(
            sync_mod.parse_traceback_summary(trace_pre, ""),
            ("KeyError", "'foo'", "my window.py:88 in OnOpen"),
        )

        trace_pyj = (
            "<pre>/Applications/EVE Online.app/Contents/eve/client/script/ui/shipui.pyj(312) DoWarp\n"
            "<pre>/Applications/EVE Online.app/Contents/bluepyimpl.pyc(44) __call__\n"
            "RuntimeError: warp failed\n"
        )
        self.assertEqual(
            sync_mod.parse_traceback_summary(trace_pyj, ""),
            ("RuntimeError", "warp failed", "shipui.pyj:312 in DoWarp"),
        )

        # Exception line containing `<file>.py(N)` without `<pre>` must NOT be misclassified as a stack frame (GH1358-06).
        trace_exc_with_py_ref = (
            "Traceback (most recent call last):\n"
            '  File "eve/client/script/ui/handler.py", line 17, in Invoke\n'
            "RuntimeError: failed in /app/foo.py(42)\n"
        )
        self.assertEqual(
            sync_mod.parse_traceback_summary(trace_exc_with_py_ref, ""),
            ("RuntimeError", "failed in /app/foo.py(42)", "handler.py:17 in Invoke"),
        )

    def test_bf1344_02_noisy_server_logs_ignored_and_session_evidence_prevents_zero_server_requests(self) -> None:
        tb = 'Traceback (most recent call last):\n  File "eve/client/ui/test.py", line 12, in Run\nRuntimeError: boom'
        noisy_pre_auth = _make_crash_bundle(
            stack_hash=-7001,
            trace=tb,
            session={},
            server_logs_before=[f"INFO server_tick line {i}" for i in range(25)],
            server_logs_after=["INFO cleanup done"],
        )
        fault = sync_mod.classify_environment_fault(noisy_pre_auth)
        self.assertIsNotNone(fault)
        assert fault is not None
        self.assertEqual(fault[0], "zero_server_requests")

        # Authenticated session / ledger / destiny evidence proves client reached server even with 0 step RPCs.
        authenticated_cases = [
            {"session": {"character_id": 2100000001}},
            {"session": {"user_id": 1001}},
            {"session": {"userid": 1002}},
            {"session": {}, "extra": {"outbound_ledger": [{"service": "machoNet", "method": "GetTime"}]}},
            {"session": {}, "extra": {"destiny_stamps": [{"stamp": 42}]}},
        ]
        for idx, case in enumerate(authenticated_cases):
            extra = dict(case.get("extra") or {})
            extra["server_request_count"] = 0
            bundle = _make_crash_bundle(
                stack_hash=-(7100 + idx),
                trace=tb,
                session=case["session"],
                extra=extra,
            )
            self.assertIsNone(
                sync_mod.classify_environment_fault(bundle),
                f"Authenticated evidence case {case} was misclassified as env fault",
            )
            title, labels = sync_mod.build_issue_title_and_labels(bundle)
            self.assertTrue(title.startswith("[Client Crash]"), f"Unexpected title: {title}")
            self.assertNotIn("environment", labels)

    def test_bf1344_02_non_python_f12_manual_report_not_collapsed_as_zero_server_requests(self) -> None:
        manual_ui_bundle = _make_crash_bundle(
            stack_hash=0,
            trace="",
            session={},
            extra={
                "report_source": "f12_manual",
                "server_request_count": 0,
                "manual_report": {
                    "category_id": "UI",
                    "title": "Hangar overlay clips window header",
                    "description": "Visual overlap after resizing client window.",
                },
            },
        )
        self.assertIsNone(sync_mod.classify_environment_fault(manual_ui_bundle))
        title, labels = sync_mod.build_issue_title_and_labels(manual_ui_bundle)
        self.assertEqual(title, "[Bug Report][UI] Hangar overlay clips window header")
        self.assertIn("player-reported", labels)
        self.assertNotIn("environment", labels)

    def test_bf1344_03_build_mismatch_compatible_client_vs_stale_client(self) -> None:
        tb = 'Traceback (most recent call last):\n  File "eve/client/ui/map.py", line 9, in Open\nValueError: bad map'
        compatible = _make_crash_bundle(
            stack_hash=-8001,
            trace=tb,
            extra={
                "server_request_count": 5,
                "handshake": {
                    "client_boot_build": 3699000,
                    "server_boot_build": 3698585,
                },
            },
        )
        self.assertIsNone(sync_mod.classify_environment_fault(compatible))

        stale = _make_crash_bundle(
            stack_hash=-8002,
            trace=tb,
            extra={
                "server_request_count": 0,
                "handshake": {
                    "client_boot_build": 3600000,
                    "server_boot_build": 3698585,
                },
            },
        )
        fault = sync_mod.classify_environment_fault(stale)
        self.assertIsNotNone(fault)
        assert fault is not None
        self.assertEqual(fault[0], "build_mismatch")
        self.assertEqual(fault[1], "env:build_mismatch:client=3600000:server=3698585")

        # `handshake.build_mismatch: False` (especially when handshake lacks `client_boot_build`) must NOT mask numeric mismatch.
        masked_unknown = _make_crash_bundle(
            stack_hash=-8003,
            trace=tb,
            extra={
                "server_request_count": 5,
                "handshake": {
                    "server_boot_build": 3698585,
                    "build_mismatch": False,
                },
                "manual_report": {"client_build": 3600000},
            },
        )
        fault_masked_unknown = sync_mod.classify_environment_fault(masked_unknown)
        self.assertIsNotNone(fault_masked_unknown)
        assert fault_masked_unknown is not None
        self.assertEqual(fault_masked_unknown[0], "build_mismatch")

        masked_numeric = _make_crash_bundle(
            stack_hash=-8004,
            trace=tb,
            extra={
                "server_request_count": 5,
                "handshake": {
                    "client_boot_build": 3600000,
                    "server_boot_build": 3698585,
                    "build_mismatch": False,
                },
            },
        )
        fault_masked_numeric = sync_mod.classify_environment_fault(masked_numeric)
        self.assertIsNotNone(fault_masked_numeric)
        assert fault_masked_numeric is not None
        self.assertEqual(fault_masked_numeric[0], "build_mismatch")

    def test_bf1344_03_public_gateway_client_transport_error_and_startup_log_still_zero_gateway_requests(self) -> None:
        for gw_extra in ({}, {"gateway_request_count": 0}):
            bundle = _make_crash_bundle(
                stack_hash=-8101,
                trace="quasar_grpc channel failed: Connection refused",
                flight_recorder=[
                    {"kind": "quasar", "service": "publicGateway", "method": "Send", "error": "Connection refused"},
                    {
                        "kind": "quasar",
                        "service": "publicGateway",
                        "method": "Publish",
                        "status": "ERR(status=500 Request timed out)",
                    },
                ],
                server_logs_before=["2026-11-19T12:00:00Z INFO eve_server::quasar_grpc: listening on 127.0.0.1:50051"],
                extra={"server_request_count": 10, **gw_extra},
            )
            fault = sync_mod.classify_environment_fault(bundle)
            self.assertIsNotNone(fault, f"expected zero_gateway_requests for gw_extra={gw_extra}")
            assert fault is not None
            self.assertEqual(fault[0], "zero_gateway_requests")

    def test_bf1344_03_server_reached_quasar_failure_not_collapsed_as_zero_gateway_requests(self) -> None:
        base_trace = "quasar gateway returned UNAUTHENTICATED for mission payload"
        b_explicit = _make_crash_bundle(
            stack_hash=-8201,
            trace=base_trace,
            extra={"server_request_count": 10, "gateway_request_count": 2},
        )
        self.assertIsNone(sync_mod.classify_environment_fault(b_explicit))

        for gw_extra in ({}, {"gateway_request_count": 0}):
            b_flight_ok = _make_crash_bundle(
                stack_hash=-8202,
                trace=base_trace,
                flight_recorder=[{"service": "publicGatewaySvc", "method": "SendRequest", "status": "OK"}],
                extra={"server_request_count": 10, **gw_extra},
            )
            self.assertIsNone(
                sync_mod.classify_environment_fault(b_flight_ok),
                f"gateway_request_count={gw_extra} shadowed observed flight_recorder call",
            )

            b_srv_log = _make_crash_bundle(
                stack_hash=-8203,
                trace=base_trace,
                server_logs_before=[
                    "2026-11-19T12:00:05Z WARN eve_server::quasar_grpc: /eve_public.gateway.Requests/Send -> UNAUTHENTICATED"
                ],
                extra={"server_request_count": 10, **gw_extra},
            )
            self.assertIsNone(
                sync_mod.classify_environment_fault(b_srv_log),
                f"gateway_request_count={gw_extra} shadowed observed server log warning",
            )

    def test_bf1344_01_eve_pre_frame_does_not_shadow_log_args_or_py_frames(self) -> None:
        # 1. LogException args containing `foo.py(42)` must still extract fallback message.
        trace_with_py_ref = (
            "Traceback (most recent call last):\n"
            '  File "packages/ui/window.py", line 88, in Open\n'
            'logmodule.LogException args=("Failed in helper.py(42)",)\n'
        )
        exc_cls, msg, loc = sync_mod.parse_traceback_summary(trace_with_py_ref, "FallbackKey")
        self.assertEqual(exc_cls, "LogException")
        self.assertEqual(msg, "Failed in helper.py(42)")
        self.assertEqual(loc, "window.py:88 in Open")

        # 2. Inline prose/STACKTRACE lines with `.py(N)` outside Thrown at:/Traced at:
        # must not override real `File "...", line N` frames.
        trace_mixed = (
            "Traceback (most recent call last):\n"
            '  File "packages/ui/real_module.py", line 19, in Render\n'
            "    return draw()\n"
            "STACKTRACE #1 decoy.py(999)\n"
            "RuntimeError: broken while calling foo.py(42)\n"
        )
        exc_cls2, msg2, loc2 = sync_mod.parse_traceback_summary(trace_mixed, "FallbackKey")
        self.assertEqual(exc_cls2, "RuntimeError")
        self.assertEqual(msg2, "broken while calling foo.py(42)")
        self.assertEqual(loc2, "real_module.py:19 in Render")

        # 3. Real `<pre>` frames including `<module>` and trailing `</pre>` still parse cleanly.
        trace_pre = (
            "Thrown at:\n"
            "<pre>e:\\Program Files (x86)\\EVE\\packages\\boot.py(12) <module></pre>\n"
            "KeyError: 'id'\n"
        )
        exc_cls3, msg3, loc3 = sync_mod.parse_traceback_summary(trace_pre, "FallbackKey")
        self.assertEqual(exc_cls3, "KeyError")
        self.assertEqual(msg3, "'id'")
        self.assertEqual(loc3, "boot.py:12 in <module>")

    def test_bf1344_03_kind_quasar_recognized_without_gateway_name(self) -> None:
        # `kind == "quasar"` identifies a gateway call even when service/method omit "quasar"/"gateway".
        b_ok = _make_crash_bundle(
            stack_hash=9901,
            trace=(
                "Traceback (most recent call last):\n"
                '  File "char.py", line 10, in Create\n'
                "GatewayError: public gateway RPC response invalid\n"
            ),
            flight_recorder=[
                {
                    "kind": "quasar",
                    "service": "eve_public.character.api.CreateRequest",
                    "method": "Send",
                    "status": "OK",
                }
            ],
            extra={"server_request_count": 5, "gateway_request_count": 0},
        )
        self.assertIsNone(sync_mod.classify_environment_fault(b_ok))

        b_err = _make_crash_bundle(
            stack_hash=9902,
            trace=(
                "Traceback (most recent call last):\n"
                '  File "char.py", line 10, in Create\n'
                "RuntimeError: service unavailable\n"
            ),
            flight_recorder=[
                {
                    "kind": "quasar",
                    "service": "eve_public.character.api.CreateRequest",
                    "method": "Send",
                    "status": "UNAVAILABLE",
                    "error": "DNS resolution failed",
                }
            ],
            extra={"server_request_count": 5, "gateway_request_count": 0},
        )
        fault = sync_mod.classify_environment_fault(b_err)
        self.assertIsNotNone(fault)
        assert fault is not None
        self.assertEqual(fault[0], "zero_gateway_requests")
        self.assertEqual(fault[1], "env:zero_gateway_requests")

    def test_gh1358_r3_02_non_positive_client_build_never_classifies_as_build_mismatch(self) -> None:
        for bad_build in (0, "0", -1, "-42", " 0 "):
            f12_bundle = _make_crash_bundle(
                stack_hash=0,
                trace="",
                session={},
                extra={
                    "report_source": "f12_manual",
                    "server_request_count": 0,
                    "handshake": {"server_boot_build": 3698585},
                    "manual_report": {
                        "category_id": "UI",
                        "title": "F12 report with sentinel zero build",
                        "description": "Submitted without numeric client build",
                        "client_build": bad_build,
                    },
                },
            )
            build_info = sync_mod._extract_build_info(f12_bundle)
            self.assertIsNone(build_info["client_build"], f"expected None client_build for {bad_build!r}")
            self.assertEqual(build_info["server_build"], "3698585")
            self.assertFalse(build_info["mismatch"], f"unexpected mismatch for {bad_build!r}")
            self.assertIsNone(
                sync_mod.classify_environment_fault(f12_bundle),
                f"non-positive client_build {bad_build!r} misclassified as env fault",
            )
            title, labels = sync_mod.build_issue_title_and_labels(f12_bundle)
            self.assertEqual(title, "[Bug Report][UI] F12 report with sentinel zero build")
            self.assertNotIn("environment", labels)

            # Even with an exception traceback and authenticated session, Build=0 must not trigger build_mismatch.
            exc_bundle = _make_crash_bundle(
                stack_hash=-9100,
                trace=(
                    "Traceback (most recent call last):\n"
                    '  File "eve/client/ui/overview.py", line 44, in Refresh\n'
                    "KeyError: 'solarSystemID'\n"
                ),
                extra={
                    "server_request_count": 4,
                    "handshake": {"client_boot_build": bad_build, "server_boot_build": 3698585},
                },
            )
            self.assertIsNone(sync_mod.classify_environment_fault(exc_bundle))

    def test_gh1358_r3_03_grpc_unavailable_status_without_error_key_is_transport_failure(self) -> None:
        transport_calls = [
            {
                "kind": "quasar",
                "service": "eve_public.character.api.CreateRequest",
                "method": "Send",
                "status": "UNAVAILABLE(Connection refused)",
            },
            {
                "kind": "quasar",
                "service": "publicGateway",
                "method": "Send",
                "status": "UNAVAILABLE",
            },
            {
                "service": "quasar_grpc",
                "method": "Send",
                "status": "UNAVAILABLE(Connection refused)",
            },
        ]
        for idx, call in enumerate(transport_calls):
            self.assertTrue(
                sync_mod._is_client_transport_failure_call(call),
                f"expected transport failure for call={call}",
            )
            bundle = _make_crash_bundle(
                stack_hash=9920 + idx,
                trace=(
                    "Traceback (most recent call last):\n"
                    '  File "char.py", line 10, in Create\n'
                    "RuntimeError: request failed\n"
                ),
                flight_recorder=[call],
                extra={"server_request_count": 5, "gateway_request_count": 0},
            )
            counts = sync_mod._extract_session_request_counts(bundle)
            self.assertEqual(counts["gateway_requests"], 0, f"call={call} miscounted as observed_gateway")
            self.assertFalse(counts["reached_gateway"], f"call={call} falsely set reached_gateway")
            self.assertTrue(
                sync_mod._is_gateway_failure_bundle(bundle),
                f"call={call} not recognized by _is_gateway_failure_bundle",
            )
            fault = sync_mod.classify_environment_fault(bundle)
            self.assertIsNotNone(fault, f"expected zero_gateway_requests for call={call}")
            assert fault is not None
            self.assertEqual(fault[0], "zero_gateway_requests")
            self.assertEqual(fault[1], "env:zero_gateway_requests")

        # Server-recorded non-transport gRPC status (e.g. UNAUTHENTICATED) still counts as reaching gateway.
        server_reached_call = {
            "service": "publicGatewaySvc",
            "method": "SendRequest",
            "status": "UNAUTHENTICATED",
        }
        self.assertFalse(sync_mod._is_client_transport_failure_call(server_reached_call))
        reached_bundle = _make_crash_bundle(
            stack_hash=9930,
            trace="quasar gateway returned UNAUTHENTICATED",
            flight_recorder=[server_reached_call],
            extra={"server_request_count": 5, "gateway_request_count": 0},
        )
        self.assertIsNone(sync_mod.classify_environment_fault(reached_bundle))

    def test_gh1426_macho_protocol_report_is_not_classified_as_zero_gateway_requests(self) -> None:
        macho_bundle = _make_crash_bundle(
            stack_hash=8589232799888905572,
            trace="",
            flight_recorder=[
                {
                    "kind": "macho",
                    "service": "beyonce",
                    "method": "CmdStargateJump",
                    "status": "ERR",
                    "error": "UserError('CustomInfo', {'info': (101, u'UI/GateIcons/GateClosed')})",
                }
            ],
            extra={
                "report_source": "f12_manual",
                "stack_key": "playtester:quasar-macho:protocol_error",
                "server_request_count": 113,
                "gateway_request_count": 0,
                "manual_report": {
                    "category_id": "quasar-macho",
                    "category_name": "protocol_error",
                    "title": "Protocol/Quasar error on jump_gate (beyonce.CmdStargateJump): UserError('CustomInfo', {'info': (101, u'UI/GateIcons/GateClosed')})",
                    "description": '{"status": "ERR", "kind": "macho", "service": "beyonce", "method": "CmdStargateJump"}',
                },
            },
        )
        self.assertFalse(sync_mod._is_gateway_failure_bundle(macho_bundle))
        self.assertIsNone(sync_mod.classify_environment_fault(macho_bundle))
        title, labels = sync_mod.build_issue_title_and_labels(macho_bundle)
        self.assertNotIn("environment", labels)
        self.assertNotIn("[Environment]", title)

    def test_gh1455_benign_client_tracebacks_suppressed_with_negative_cases(self) -> None:
        market_alert_bundle = _make_crash_bundle(
            stack_hash=1448116342,
            stack_key=(
                " \nCaught at:\n"
                "/opt/ccp/buildAgentFull/work/d50fcc72fcb6ee81/eve/release/V24.02/packages/carbonui/uilib.py(708) Update\n"
                " \nThrown at:\n"
                "/opt/ccp/buildAgentFull/work/d50fcc72fcb6ee81/eve/release/V24.02/eve/client/script/ui/shared/market/marketbase.py(3718) _OnResize\n"
            ),
            trace=(
                "EXCEPTION #7 logged at 11/20/2026 05:46:24 : Info: AttributeError: 'NoneType' object has no attribute 'max' \n\n"
                "Formatted exception info: AttributeError: 'NoneType' object has no attribute 'max'\n\n"
                "Thrown at:\n"
                " /opt/ccp/buildAgentFull/work/d50fcc72fcb6ee81/eve/release/V24.02/packages/carbonui/primitives/base.py(2097) UpdateAlignment\n"
                " /opt/ccp/buildAgentFull/work/d50fcc72fcb6ee81/eve/release/V24.02/eve/client/script/ui/shared/market/marketbase.py(3718) _OnResize\n"
                "        absHeight = 555\n"
                "Thread Locals:  session was <Session>\n"
                "Stackhash: 1448116342\n"
                "EXCEPTION END\n"
            ),
            flight_recorder=[{"service": "marketProxy", "method": "GetOrders", "status": "OK", "duration_micros": 100}],
        )
        self.assertTrue(sync_mod.is_benign_client_traceback_bundle(market_alert_bundle))

        minimap_py_trace = (
            "AttributeError: 'MapSlider' object has no attribute 'minimumWidth'\n"
            "log.LogException args=() kwargs={}\n"
            "Traceback (most recent call last):\n"
            '  File "/opt/ccp/eve/packages/carbonui/graphs/minimap.py", line 100, in UpdateAlignment\n'
            '  File "/opt/ccp/eve/packages/carbonui/graphs/minimap.py", line 111, in _ResizeSlider\n'
            "AttributeError: 'MapSlider' object has no attribute 'minimumWidth'\n\n"
            "CALLSTACK:\n"
            '  File "/opt/ccp/eve/packages/carbonui/uilib.py", line 708, in Update\n'
        )
        minimap_manual_bundle = {
            "report_source": "f12_manual",
            "stack_hash": 2541493741815843466,
            "stack_key": "playtester:market / carbonui.graphs.minimap:client_exception",
            "trace": minimap_py_trace,
            "manual_report": {
                "report_key": "playtester_step57954_23453317bfcfca8a",
                "category_id": "market / carbonui.graphs.minimap",
                "title": "[Bug Report] AttributeError: 'MapSlider' object has no attribute 'minimumWidth'",
            },
            "flight_recorder": [{"service": "marketProxy", "method": "GetOrders", "status": "OK", "duration_micros": 100}],
            "session": {"character_id": 90000001},
        }
        self.assertTrue(sync_mod.is_benign_client_traceback_bundle(minimap_manual_bundle))
        self.assertTrue(
            sync_mod.is_benign_client_traceback(
                "<pre>/app/client/packages/carbonui/graphs/minimap.pyj(111) _ResizeSlider</pre>\n"
                "Formatted exception info: AttributeError: 'MapSlider' object has no attribute 'minimumWidth'\n"
                "EXCEPTION END\n",
                "",
            )
        )
        # LogException (non-concrete exception class) may fall back to headline when location matches.
        self.assertTrue(
            sync_mod.is_benign_client_traceback(
                "logmodule.LogException args=()\nNoneType: None\nCALLSTACK:\n  File \"marketbase.py\", line 3718, in _OnResize\n",
                "",
                headline="[Bug Report] AttributeError: 'NoneType' object has no attribute 'max'",
            )
        )

        # Negative cases that must NOT be suppressed.
        negative_cases = [
            _make_crash_bundle(
                stack_hash=101,
                trace='Traceback (most recent call last):\n  File "marketbase.py", line 3718, in _OnResize\nKeyError: "max"',
                flight_recorder=[{"service": "marketProxy", "method": "GetOrders", "status": "OK", "duration_micros": 100}],
            ),
            _make_crash_bundle(
                stack_hash=102,
                trace='Traceback (most recent call last):\n  File "marketbase.py", line 3718, in LoadOrders\nAttributeError: \'NoneType\' object has no attribute \'max\'',
                flight_recorder=[{"service": "marketProxy", "method": "GetOrders", "status": "OK", "duration_micros": 100}],
            ),
            _make_crash_bundle(
                stack_hash=103,
                trace='Traceback (most recent call last):\n  File "other_marketbase.py", line 3718, in _OnResize\nAttributeError: \'NoneType\' object has no attribute \'max\'',
                flight_recorder=[{"service": "marketProxy", "method": "GetOrders", "status": "OK", "duration_micros": 100}],
            ),
            _make_crash_bundle(
                stack_hash=104,
                trace=(
                    "Traceback (most recent call last):\n"
                    '  File "marketbase.py", line 3718, in _OnResize\n'
                    '  File "market_orders.py", line 99, in ApplyFilter\n'
                    "AttributeError: 'NoneType' object has no attribute 'max'\n"
                ),
                flight_recorder=[{"service": "marketProxy", "method": "GetOrders", "status": "OK", "duration_micros": 100}],
            ),
            _make_crash_bundle(
                stack_hash=105,
                trace=(
                    "Traceback (most recent call last):\n"
                    '  File "marketbase.py", line 3718, in _OnResize\n'
                    "RuntimeError: ServerException: 'NoneType' object has no attribute 'max'\n"
                ),
                flight_recorder=[{"service": "marketProxy", "method": "GetOrders", "status": "OK", "duration_micros": 100}],
            ),
            {
                "report_source": "f12_manual",
                "stack_hash": 106,
                "stack_key": "f12:ui:Market broken",
                "trace": "",
                "manual_report": {
                    "report_key": "EBR-9999-ABCDEF",
                    "category_id": "UI",
                    "title": "Market window unresponsive",
                    "description": "Buttons stopped responding.",
                    "client_logs_tail": [
                        '  File "minimap.py", line 111, in _ResizeSlider',
                        "AttributeError: 'MapSlider' object has no attribute 'minimumWidth'",
                    ],
                },
                "session": {"character_id": 90000001},
            },
            # Downstream `<lambda>` frame under `marketbase._OnResize` must not be suppressed.
            _make_crash_bundle(
                stack_hash=107,
                trace=(
                    "Traceback (most recent call last):\n"
                    '  File "marketbase.py", line 3718, in _OnResize\n'
                    '  File "marketbase.py", line 3724, in <lambda>\n'
                    "AttributeError: 'NoneType' object has no attribute 'max'\n"
                ),
                flight_recorder=[{"service": "marketProxy", "method": "GetOrders", "status": "OK", "duration_micros": 100}],
            ),
            # Real non-matching leaf frame failing `_LOCATION_FUNC_RE` must not fall back to `stack_key`.
            _make_crash_bundle(
                stack_hash=108,
                stack_key="/opt/ccp/eve/marketbase.py(3718) _OnResize",
                trace=(
                    "Traceback (most recent call last):\n"
                    '  File "/opt/ccp/eve/marketbase.py", line 3718, in _OnResize\n'
                    '  File "/opt/ccp/eve/my window.py", line 88, in OnOpen\n'
                    "AttributeError: 'NoneType' object has no attribute 'max'\n"
                ),
                flight_recorder=[{"service": "marketProxy", "method": "GetOrders", "status": "OK", "duration_micros": 100}],
            ),
            _make_crash_bundle(
                stack_hash=109,
                stack_key="/opt/ccp/eve/marketbase.py(3718) _OnResize",
                trace=(
                    "Thrown at:\n"
                    "<pre>/opt/ccp/eve/other.py(42)</pre>\n"
                    "Formatted exception info: AttributeError: 'NoneType' object has no attribute 'max'\n"
                    "EXCEPTION END\n"
                ),
                flight_recorder=[{"service": "marketProxy", "method": "GetOrders", "status": "OK", "duration_micros": 100}],
            ),
            # Different AttributeError with benign substring in `Thread Locals:` / `stack_key` / post-`EXCEPTION END`.
            _make_crash_bundle(
                stack_hash=110,
                stack_key="AttributeError: 'NoneType' object has no attribute 'max'",
                trace=(
                    "Formatted exception info: AttributeError: 'NoneType' object has no attribute 'buyOrders'\n"
                    "Thrown at:\n"
                    " /opt/ccp/eve/marketbase.py(3718) _OnResize\n"
                    "Thread Locals: prev = \"'NoneType' object has no attribute 'max'\"\n"
                    "EXCEPTION END\n"
                    "AttributeError: 'NoneType' object has no attribute 'max'\n"
                ),
                flight_recorder=[{"service": "marketProxy", "method": "GetOrders", "status": "OK", "duration_micros": 100}],
            ),
            # Concrete non-AttributeError must not be overridden by headline fallback or locals.
            {
                "report_source": "f12_manual",
                "stack_hash": 111,
                "stack_key": "marketbase.py(3718) _OnResize",
                "trace": (
                    "Formatted exception info: KeyError: 'price'\n"
                    "Thrown at:\n"
                    " /opt/ccp/eve/marketbase.py(3718) _OnResize\n"
                    "Thread Locals: err = \"AttributeError: 'NoneType' object has no attribute 'max'\"\n"
                    "EXCEPTION END\n"
                ),
                "manual_report": {
                    "report_key": "playtester_step57955_1111222233334444",
                    "category_id": "UI",
                    "title": "[Bug Report] AttributeError: 'NoneType' object has no attribute 'max'",
                },
                "session": {"character_id": 90000001},
            },
            # Prose path inside exception message must not be misparsed as frame.
            _make_crash_bundle(
                stack_hash=112,
                trace=(
                    "Traceback (most recent call last):\n"
                    '  File "other.py", line 10, in Foo\n'
                    "RuntimeError: failed in /app/marketbase.py(3718) _OnResize\n"
                ),
                flight_recorder=[{"service": "marketProxy", "method": "GetOrders", "status": "OK", "duration_micros": 100}],
            ),
        ]
        for idx, neg in enumerate(negative_cases):
            self.assertFalse(sync_mod.is_benign_client_traceback_bundle(neg), f"negative case {idx} suppressed")

        # Direct `headline` fallback must not suppress a concrete KeyError or a different AttributeError.
        self.assertFalse(
            sync_mod.is_benign_client_traceback(
                'Traceback (most recent call last):\n  File "marketbase.py", line 3718, in _OnResize\nKeyError: "price"\n',
                "",
                headline="AttributeError: 'NoneType' object has no attribute 'max'",
            )
        )
        self.assertFalse(
            sync_mod.is_benign_client_traceback(
                'Traceback (most recent call last):\n  File "marketbase.py", line 3718, in _OnResize\nAttributeError: \'NoneType\' object has no attribute \'buyOrders\'\n',
                "'NoneType' object has no attribute 'max'",
                headline="AttributeError: 'NoneType' object has no attribute 'max'",
            )
        )

        # GH #1636: AxisLabels._Build `'NoneType' object has no attribute 'get_instance'` layout race
        # (both CallWrapper/Thrown at form and [evomu_site] logmodule.LogException INNER TRACEBACK form).
        axis_callwrapper = (
            "logmodule.LogException args=('Unhandled exception in <TaskletExt object at 0xa05ed97d8, abps=1001, ctxt=None>',) kwargs={}\n"
            "Traceback (most recent call last):\n"
            '  File "packages/bluepy/__init__.py", line 55, in CallWrapper\n'
            '  File "eve/client/script/ui/shared/ledger/ledgerPanel.py", line 78, in LoadContent\n'
            '  File "packages/carbonui/graphs/axislabels.py", line 31, in ApplyAttributes\n'
            '  File "packages/carbonui/graphs/axislabels.py", line 93, in _Build\n'
            "AttributeError: 'NoneType' object has no attribute 'get_instance'\n\n"
            "CALLSTACK:\n"
            '  File "packages/bluepy/__init__.py", line 64, in CallWrapper\n'
        )
        axis_evomu_site = (
            "[evomu_site] logmodule.LogException args=(AttributeError(\"'NoneType' object has no attribute 'get_instance'\"),) kwargs={}\n"
            "INNER TRACEBACK:\n"
            '  File "packages/carbonui/axislabels.py", line 151, in _Build\n'
            "Traceback (most recent call last):\n"
            "None\n"
            "CALLSTACK:\n"
            '  File "packages/bluepy/__init__.py", line 64, in CallWrapper\n'
        )
        axis_evomu_site_exc_tuple = (
            "[evomu_site] logmodule._LogException args=((<class 'exceptions.AttributeError'>, AttributeError(\"'NoneType' object has no attribute 'get_instance'\",), <traceback object at 0x1>), \"Unhandled exception in <TaskletExt ctxt='AxisLabels._Build'>\", 'general') kwargs={}\n"
            "INNER TRACEBACK:\n"
            '  File "packages/carbonui/axislabels.py", line 151, in _Build\n'
            "CALLSTACK:\n"
            '  File "packages/bluepy/__init__.py", line 64, in CallWrapper\n'
        )
        axis_wrong_frame = (
            "Formatted exception info: AttributeError: 'NoneType' object has no attribute 'get_instance'\n"
            "Thrown at:\n"
            " /opt/ccp/eve/packages/carbonui/axislabels.py(151) _Build\n"
            " /opt/ccp/eve/eve/client/script/ui/shared/neocom/wallet/wallet.py(200) Refresh\n"
            "EXCEPTION END\n"
        )
        axis_wrong_exc = (
            'Traceback (most recent call last):\n  File "axislabels.py", line 151, in _Build\nKeyError: "get_instance"\n'
        )
        self.assertTrue(sync_mod.is_benign_client_traceback(axis_callwrapper))
        self.assertTrue(sync_mod.is_benign_client_traceback(axis_evomu_site))
        self.assertTrue(sync_mod.is_benign_client_traceback(axis_evomu_site_exc_tuple))
        self.assertFalse(sync_mod.is_benign_client_traceback(axis_wrong_frame))
        self.assertFalse(sync_mod.is_benign_client_traceback(axis_wrong_exc))

        # Direct create_or_update_issue suppresses benign bundle with zero gh calls.
        fake_gh = FakeGitHubCLI()
        with mock.patch.object(sync_mod, "check_gh_installed", return_value=True), mock.patch.object(
            sync_mod.subprocess, "run", side_effect=fake_gh
        ):
            self.assertIsNone(sync_mod.create_or_update_issue("saverchenkov/EvoMu", market_alert_bundle, dry_run=False))
        self.assertEqual(len(fake_gh.created_issues), 0)
        self.assertEqual(len(fake_gh.comments), 0)

        # main() archives benign bundles + attachments while still filing the single genuine crash.
        with tempfile.TemporaryDirectory() as tmpdir:
            qdir = Path(tmpdir) / "queue"
            udir = Path(tmpdir) / "uploaded"
            qdir.mkdir()
            att_dir = qdir / "attachments" / "playtester_step57954_23453317bfcfca8a"
            att_dir.mkdir(parents=True)
            (att_dir / "shot.png").write_bytes(b"png")
            (qdir / "01_market_benign.json").write_text(json.dumps(market_alert_bundle), encoding="utf-8")
            (qdir / "02_minimap_benign.json").write_text(json.dumps(minimap_manual_bundle), encoding="utf-8")
            (qdir / "03_genuine.json").write_text(json.dumps(negative_cases[0]), encoding="utf-8")

            fake_batch_gh = FakeGitHubCLI()
            buf = io.StringIO()
            with mock.patch.object(sync_mod, "check_gh_installed", return_value=True), mock.patch.object(
                sync_mod.subprocess, "run", side_effect=fake_batch_gh
            ), contextlib.redirect_stdout(buf):
                rc = sync_mod.main(["--queue-dir", str(qdir), "--uploaded-dir", str(udir)])
            out = buf.getvalue()
            self.assertEqual(rc, 0)
            self.assertEqual(len(fake_batch_gh.created_issues), 1)
            self.assertIn("KeyError", fake_batch_gh.created_issues[0]["title"])
            self.assertIn("Processed 3/3 incident file(s).", out)
            self.assertEqual(list(qdir.glob("*.json")), [])
            self.assertTrue((udir / "01_market_benign.json").exists())
            self.assertTrue((udir / "02_minimap_benign.json").exists())
            self.assertTrue((udir / "03_genuine.json").exists())
            self.assertTrue((udir / "attachments" / "playtester_step57954_23453317bfcfca8a" / "shot.png").exists())

    def test_gh1455_hash_alignment_deduplicates_against_legacy_client_hash_1314(self) -> None:
        market_1314_trace = (
            "EXCEPTION #7 logged at 11/20/2026 05:46:24 : Info: AttributeError: 'NoneType' object has no attribute 'max' \n\n"
            "Formatted exception info: AttributeError: 'NoneType' object has no attribute 'max'\n\n"
            "Thrown at:\n"
            " /opt/ccp/eve/eve/client/script/ui/shared/market/marketbase.py(3718) _OnResize\n"
            "EXCEPTION END\n"
        )
        market_1314_bundle = _make_crash_bundle(
            stack_hash=1448116342,  # 0x0000000056508076
            stack_key="marketbase.py(3718) _OnResize",
            trace=market_1314_trace,
            flight_recorder=[{"service": "marketProxy", "method": "GetOrders", "status": "OK", "duration_micros": 100}],
        )
        canonical_market_hash = sync_mod._effective_bundle_hash(market_1314_bundle)
        self.assertEqual(canonical_market_hash & 0xFFFFFFFFFFFFFFFF, 0xB5206B0747A727CE)
        # Canonicalization must NOT destroy raw client `stack_hash` in the bundle dict.
        self.assertEqual(market_1314_bundle["stack_hash"], 1448116342)
        self.assertEqual(
            sync_mod._legacy_client_stack_hashes(market_1314_bundle, effective_hash=canonical_market_hash),
            [1448116342],
        )

        # Non-benign bundle with legacy `#1314` client hash format (`0x0000000056508076` in GitHub issue body)
        # must still resolve to that existing closed issue rather than opening a duplicate.
        non_benign_client_bundle = _make_crash_bundle(
            stack_hash=1448116342,  # 0x0000000056508076
            stack_key="marketbase.py(3725) RefreshOrders",
            trace=(
                "Formatted exception info:\n"
                "KeyError: 'orders'\n\n"
                "Thrown at:\n"
                "/app/eve/client/script/ui/shared/market/marketbase.py(3725) RefreshOrders\n"
                "EXCEPTION END\n"
            ),
            flight_recorder=[{"service": "marketProxy", "method": "GetOrders", "status": "OK", "duration_micros": 100}],
        )
        fake_gh = FakeGitHubCLI()
        fake_gh.created_issues.append(
            {
                "number": 1314,
                "title": "[Client Crash] KeyError: 'orders'",
                "labels": ["bug", "client-crash"],
                "body": "**Signature Hash:** `0x0000000056508076` (or `1448116342`) | **Occurrences Captured:** `1`",
                "state": "CLOSED",
                "url": "https://github.com/saverchenkov/EvoMu/issues/1314",
            }
        )
        with mock.patch.object(sync_mod, "check_gh_installed", return_value=True), mock.patch.object(
            sync_mod.subprocess, "run", side_effect=fake_gh
        ):
            issue_id = sync_mod.create_or_update_issue(
                "saverchenkov/EvoMu",
                non_benign_client_bundle,
                occurrences=1,
                dry_run=False,
            )
        self.assertEqual(issue_id, 1314)
        self.assertEqual(len(fake_gh.created_issues), 1)
        self.assertEqual(fake_gh.reopened, [1314])
        self.assertEqual(len(fake_gh.comments), 1)

        # When creating a fresh canonical issue, preserve Client Stack Hash in markdown while avoiding
        # false collisions across unrelated bugs that share a synthetic client hash.
        fresh_gh = FakeGitHubCLI()
        bundle_x = _make_crash_bundle(
            stack_hash=1448116342,
            trace='Traceback (most recent call last):\n  File "alpha.py", line 10, in Foo\nValueError: alpha failed\n',
            flight_recorder=[{"service": "alpha", "method": "Get", "status": "OK", "duration_micros": 100}],
        )
        bundle_y = _make_crash_bundle(
            stack_hash=1448116342,
            trace='Traceback (most recent call last):\n  File "beta.py", line 20, in Bar\nTypeError: beta failed\n',
            flight_recorder=[{"service": "beta", "method": "Get", "status": "OK", "duration_micros": 100}],
        )
        with mock.patch.object(sync_mod, "check_gh_installed", return_value=True), mock.patch.object(
            sync_mod.subprocess, "run", side_effect=fresh_gh
        ):
            id_x = sync_mod.create_or_update_issue("saverchenkov/EvoMu", bundle_x, dry_run=False)
            id_y = sync_mod.create_or_update_issue("saverchenkov/EvoMu", bundle_y, dry_run=False)
        self.assertNotEqual(id_x, id_y)
        self.assertEqual(len(fresh_gh.created_issues), 2)
        self.assertIn("**Client Stack Hash:** `0x0000000056508076`", fresh_gh.created_issues[0]["body"])

    def test_tt08_extra_bundle_preserved_when_post_comment_fails_under_archive_and_delete(self) -> None:
        tb_primary = (
            'Traceback (most recent call last):\n'
            '  File "eve/client/ui/mod_a.py", line 10, in Open\n'
            'RuntimeError: primary crash\n'
        )
        tb_extra_ok = (
            'Traceback (most recent call last):\n'
            '  File "eve/client/ui/mod_b.py", line 20, in Open\n'
            'RuntimeError: extra comment ok\n'
        )
        tb_extra_fail = (
            'Traceback (most recent call last):\n'
            '  File "eve/client/ui/mod_c.py", line 30, in Open\n'
            'RuntimeError: extra comment fail\n'
        )

        for delete_mode in (False, True):
            with self.subTest(delete=delete_mode), tempfile.TemporaryDirectory() as td:
                root = Path(td)
                qdir = root / "queue"
                udir = root / "uploaded"
                qdir.mkdir(parents=True)
                attach_dir = qdir / "attachments" / "playtester_step999_extra_fail"
                attach_dir.mkdir(parents=True)
                (attach_dir / "screenshot.png").write_bytes(b"PNG")

                (qdir / "01_primary.json").write_text(
                    json.dumps(_make_crash_bundle(stack_hash=-9101, trace=tb_primary, session={}, extra={"server_request_count": 0})),
                    encoding="utf-8",
                )
                (qdir / "02_extra_ok.json").write_text(
                    json.dumps(_make_crash_bundle(stack_hash=-9102, trace=tb_extra_ok, session={}, extra={"server_request_count": 0})),
                    encoding="utf-8",
                )
                extra_fail_bundle = _make_crash_bundle(
                    stack_hash=-9103,
                    trace=tb_extra_fail,
                    session={},
                    extra={
                        "server_request_count": 0,
                        "manual_report": {"report_key": "playtester_step999_extra_fail", "category_id": "client-python"},
                    },
                )
                (qdir / "03_extra_fail.json").write_text(json.dumps(extra_fail_bundle), encoding="utf-8")

                comment_calls = {"n": 0}
                fake_gh = FakeGitHubCLI()

                def _gh_comment_fails_on_second(cmd, **kwargs):  # type: ignore[no-untyped-def]
                    if cmd[:3] == ["gh", "issue", "comment"]:
                        comment_calls["n"] += 1
                        if comment_calls["n"] == 2:
                            raise subprocess.CalledProcessError(1, cmd, stderr="HTTP 502 rate limited")
                    return fake_gh(cmd, **kwargs)

                argv = ["--queue-dir", str(qdir), "--uploaded-dir", str(udir), "--comment-cooldown-sec", "0"]
                if delete_mode:
                    argv.append("--delete")
                with mock.patch.object(sync_mod, "check_gh_installed", return_value=True), mock.patch.object(
                    sync_mod.subprocess, "run", side_effect=_gh_comment_fails_on_second
                ):
                    rc = sync_mod.main(argv)

                self.assertEqual(rc, 1)
                self.assertEqual(len(fake_gh.created_issues), 1)
                self.assertEqual(len(fake_gh.comments), 1)
                remaining = sorted(p.name for p in qdir.glob("*.json"))
                self.assertEqual(remaining, ["03_extra_fail.json"])
                self.assertTrue((attach_dir / "screenshot.png").exists())
                if not delete_mode:
                    archived = sorted(p.name for p in udir.glob("*.json"))
                    self.assertEqual(archived, ["01_primary.json", "02_extra_ok.json"])
                else:
                    self.assertFalse((udir / "01_primary.json").exists())
                    self.assertFalse((udir / "02_extra_ok.json").exists())

    def test_tt18_find_existing_issue_fails_closed_on_gh_search_errors(self) -> None:
        bundle = _make_crash_bundle(
            stack_hash=-9201,
            trace='Traceback (most recent call last):\n  File "ship.py", line 12, in Board\nKeyError: 42\n',
            flight_recorder=[{"service": "ship", "method": "Board", "status": "OK", "duration_micros": 100}],
        )
        created_called = {"n": 0}

        def _failing_search(cmd, **kwargs):  # type: ignore[no-untyped-def]
            if cmd[:3] == ["gh", "issue", "list"]:
                raise subprocess.CalledProcessError(1, cmd, stderr="API rate limit exceeded")
            if cmd[:3] == ["gh", "issue", "create"]:
                created_called["n"] += 1
            return subprocess.CompletedProcess(cmd, 0, stdout="", stderr="")

        with mock.patch.object(sync_mod, "check_gh_installed", return_value=True), mock.patch.object(
            sync_mod.subprocess, "run", side_effect=_failing_search
        ):
            with self.assertRaises(sync_mod.IssueLookupError):
                sync_mod.find_existing_issue("saverchenkov/EvoMu", -9201, dry_run=False)
            with self.assertRaises(sync_mod.IssueLookupError):
                sync_mod.create_or_update_issue("saverchenkov/EvoMu", bundle, dry_run=False)

        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            qdir = root / "queue"
            udir = root / "uploaded"
            qdir.mkdir(parents=True)
            (qdir / "bundle.json").write_text(json.dumps(bundle), encoding="utf-8")
            with mock.patch.object(sync_mod, "check_gh_installed", return_value=True), mock.patch.object(
                sync_mod.subprocess, "run", side_effect=_failing_search
            ):
                rc = sync_mod.main(["--queue-dir", str(qdir), "--uploaded-dir", str(udir)])
            self.assertEqual(rc, 1)
            self.assertEqual([p.name for p in qdir.glob("*.json")], ["bundle.json"])
        self.assertEqual(created_called["n"], 0)

    def test_tt19_persistent_cache_dedups_through_github_search_indexing_lag_and_updates_closed_state(self) -> None:
        tb = (
            'Traceback (most recent call last):\n'
            '  File "eve/client/script/ui/fitting.py", line 88, in SwapShip\n'
            'KeyError: 1897898652\n'
        )
        auto_bundle = _make_crash_bundle(
            stack_hash=-9301,
            trace=tb,
            flight_recorder=[{"service": "ship", "method": "Board", "status": "OK", "duration_micros": 100}],
        )
        manual_bundle = _make_crash_bundle(
            stack_hash=-9302,
            stack_key="playtester:client-python:client_traceback",
            trace=tb,
            flight_recorder=[{"service": "dogmaIM", "method": "GetAllInfo", "status": "OK", "duration_micros": 100}],
            extra={
                "report_source": "f12_manual",
                "manual_report": {"category_id": "client-python", "title": "KeyError: 1897898652"},
            },
        )
        self.assertEqual(sync_mod._effective_bundle_hash(auto_bundle), sync_mod._effective_bundle_hash(manual_bundle))

        class _LaggingSearchGH(FakeGitHubCLI):
            def __init__(self) -> None:
                super().__init__()
                self._next_num = 1409
                self.lag_search = True
                self.override_state: dict[int, str] = {}

            def __call__(self, cmd, **kwargs):  # type: ignore[no-untyped-def]
                if cmd[:3] == ["gh", "issue", "list"]:
                    if self.lag_search:
                        return subprocess.CompletedProcess(cmd, 0, stdout="[]", stderr="")
                    res = super().__call__(cmd, **kwargs)
                    rows = json.loads(res.stdout or "[]")
                    for r in rows:
                        if r["number"] in self.override_state:
                            r["state"] = self.override_state[r["number"]]
                    return subprocess.CompletedProcess(cmd, 0, stdout=json.dumps(rows), stderr="")
                return super().__call__(cmd, **kwargs)

        lag_gh = _LaggingSearchGH()
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            qdir = root / "queue"
            udir = root / "uploaded"
            qdir.mkdir(parents=True)

            # Run 1: creates #1410 and persists hash -> #1410 to local issue_cache.json
            (qdir / "01_auto.json").write_text(json.dumps(auto_bundle), encoding="utf-8")
            with mock.patch.object(sync_mod, "check_gh_installed", return_value=True), mock.patch.object(
                sync_mod.subprocess, "run", side_effect=lag_gh
            ):
                rc1 = sync_mod.main(["--queue-dir", str(qdir), "--uploaded-dir", str(udir)])
            self.assertEqual(rc1, 0)
            self.assertEqual(len(lag_gh.created_issues), 1)
            self.assertTrue((root / "issue_cache.json").exists())

            # Run 2 (1s later while GitHub Search still returns []): must comment on #1410, NOT create #1411!
            (qdir / "02_manual.json").write_text(json.dumps(manual_bundle), encoding="utf-8")
            with mock.patch.object(sync_mod, "check_gh_installed", return_value=True), mock.patch.object(
                sync_mod.subprocess, "run", side_effect=lag_gh
            ):
                rc2 = sync_mod.main(["--queue-dir", str(qdir), "--uploaded-dir", str(udir)])
            self.assertEqual(rc2, 0)
            self.assertEqual(len(lag_gh.created_issues), 1)
            self.assertEqual(len(lag_gh.comments), 1)
            self.assertEqual(lag_gh.comments[0]["number"], 1410)

            # Run 3: once GitHub indexes #1410 and reports it CLOSED, live CLOSED state overrides stale OPEN cache & reopens #1410.
            lag_gh.lag_search = False
            lag_gh.override_state[1410] = "CLOSED"
            (qdir / "03_retest.json").write_text(json.dumps(auto_bundle), encoding="utf-8")
            with mock.patch.object(sync_mod, "check_gh_installed", return_value=True), mock.patch.object(
                sync_mod.subprocess, "run", side_effect=lag_gh
            ):
                rc3 = sync_mod.main(["--queue-dir", str(qdir), "--uploaded-dir", str(udir)])
            self.assertEqual(rc3, 0)
            self.assertEqual(lag_gh.reopened, [1410])
            self.assertEqual(len(lag_gh.comments), 2)

    def test_tt20_prefer_open_over_closed_legacy_hashes_no_literal_1_and_1439_non_collapse(self) -> None:
        # 1. Prefer OPEN over CLOSED even when CLOSED comes first or matches primary while OPEN matches legacy/later row.
        primary_h = -777001
        alias_h = 888002
        closed_then_open = [
            {"number": 1314, "title": "Old closed", "state": "CLOSED"},
            {"number": 1505, "title": "Active open", "state": "OPEN"},
        ]

        def _gh_multi_state(cmd, **kwargs):  # type: ignore[no-untyped-def]
            term = cmd[cmd.index("--search") + 1]
            if f"(or `{alias_h}`)" in term:
                return subprocess.CompletedProcess(cmd, 0, stdout=json.dumps(closed_then_open), stderr="")
            if f"(or `{primary_h}`)" in term:
                return subprocess.CompletedProcess(
                    cmd, 0, stdout=json.dumps([{"number": 1200, "title": "Closed primary", "state": "CLOSED"}]), stderr=""
                )
            return subprocess.CompletedProcess(cmd, 0, stdout="[]", stderr="")

        with mock.patch.object(sync_mod, "check_gh_installed", return_value=True), mock.patch.object(
            sync_mod.subprocess, "run", side_effect=_gh_multi_state
        ):
            found = sync_mod.find_existing_issue("saverchenkov/EvoMu", primary_h, alias_hashes=[alias_h])
        self.assertEqual(found, (1505, "OPEN"))

        # 2. Unparsed `gh issue create` output must raise (never return literal `1`).
        bundle = _make_crash_bundle(
            stack_hash=-9401,
            trace='Traceback (most recent call last):\n  File "foo.py", line 9, in Run\nValueError: bad url test\n',
            flight_recorder=[{"service": "charMgr", "method": "GetInfo", "status": "OK", "duration_micros": 50}],
        )

        def _gh_bad_create_url(cmd, **kwargs):  # type: ignore[no-untyped-def]
            if cmd[:3] == ["gh", "label", "create"]:
                return subprocess.CompletedProcess(cmd, 0, stdout="", stderr="")
            if cmd[:3] == ["gh", "issue", "list"]:
                return subprocess.CompletedProcess(cmd, 0, stdout="[]", stderr="")
            if cmd[:3] == ["gh", "issue", "create"]:
                return subprocess.CompletedProcess(cmd, 0, stdout="Created successfully (no URL)", stderr="")
            raise AssertionError(f"Should not post comment or reopen: {cmd}")

        with mock.patch.object(sync_mod, "check_gh_installed", return_value=True), mock.patch.object(
            sync_mod.subprocess, "run", side_effect=_gh_bad_create_url
        ):
            with self.assertRaises(RuntimeError):
                sync_mod.create_or_update_issue("saverchenkov/EvoMu", bundle, dry_run=False)

        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            qdir = root / "queue"
            udir = root / "uploaded"
            qdir.mkdir(parents=True)
            (qdir / "01_bad_url.json").write_text(json.dumps(bundle), encoding="utf-8")
            with mock.patch.object(sync_mod, "check_gh_installed", return_value=True), mock.patch.object(
                sync_mod.subprocess, "run", side_effect=_gh_bad_create_url
            ):
                rc = sync_mod.main(["--queue-dir", str(qdir), "--uploaded-dir", str(udir)])
            self.assertEqual(rc, 1)
            self.assertEqual([p.name for p in qdir.glob("*.json")], ["01_bad_url.json"])

        # 3. Authenticated world session (even with 0 step requests & no char_id) must NOT collapse onto env:zero_server_requests (#1439/#1369).
        autopilot_1439_bundle = _make_crash_bundle(
            stack_hash=-9402,
            trace='File "eve/client/script/parklife/autopilot.py", line 559, in AP_ApproachDestID\nUserError: ShipAlreadyInWarp',
            session={"solar_system_id": 30002801},
            extra={"server_request_count": 0},
        )
        self.assertIsNone(sync_mod.classify_environment_fault(autopilot_1439_bundle))
        self.assertNotEqual(
            sync_mod._effective_bundle_hash(autopilot_1439_bundle),
            sync_mod._fnv1a_i64("env:zero_server_requests"),
        )

    def test_bf1483a_01_and_02_shared_raw_hash_cache_isolation_and_non_fcntl_locks(self) -> None:
        # 1. Shared raw client stack_hash must NOT poison persistent issue_cache.json across distinct crashes.
        bundle_a = _make_crash_bundle(
            stack_hash=1448116342,
            trace='Traceback (most recent call last):\n  File "alpha_shared.py", line 10, in Foo\nValueError: alpha failed\n',
            flight_recorder=[{"service": "alpha", "method": "Get", "status": "OK", "duration_micros": 100}],
        )
        bundle_b = _make_crash_bundle(
            stack_hash=1448116342,
            trace='Traceback (most recent call last):\n  File "beta_shared.py", line 20, in Bar\nTypeError: beta failed\n',
            flight_recorder=[{"service": "beta", "method": "Get", "status": "OK", "duration_micros": 100}],
        )
        fake_gh = FakeGitHubCLI()
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            qdir = root / "queue"
            udir = root / "uploaded"
            qdir.mkdir(parents=True)
            (qdir / "01_a.json").write_text(json.dumps(bundle_a), encoding="utf-8")
            (qdir / "02_b.json").write_text(json.dumps(bundle_b), encoding="utf-8")
            with mock.patch.object(sync_mod, "check_gh_installed", return_value=True), mock.patch.object(
                sync_mod.subprocess, "run", side_effect=fake_gh
            ):
                rc = sync_mod.main(["--queue-dir", str(qdir), "--uploaded-dir", str(udir)])
            self.assertEqual(rc, 0)
            self.assertEqual(len(fake_gh.created_issues), 2)
            self.assertEqual(len(fake_gh.comments), 0)
            cache_data = json.loads((root / "issue_cache.json").read_text(encoding="utf-8"))
            repo_cache = cache_data["repos"]["saverchenkov/EvoMu"]
            raw_key = sync_mod._issue_cache_key(1448116342)
            self.assertNotIn(raw_key, repo_cache)
            self.assertIn(sync_mod._issue_cache_key(sync_mod._effective_bundle_hash(bundle_a)), repo_cache)
            self.assertIn(sync_mod._issue_cache_key(sync_mod._effective_bundle_hash(bundle_b)), repo_cache)

            # Even when --delete + custom queue dir is used without --uploaded-dir, cache lives next to queue dir.
            custom_q = root / "custom_q"
            custom_q.mkdir(parents=True)
            (custom_q / "03_a.json").write_text(json.dumps(bundle_a), encoding="utf-8")
            with mock.patch.object(sync_mod, "check_gh_installed", return_value=True), mock.patch.object(
                sync_mod.subprocess, "run", side_effect=fake_gh
            ):
                rc_del = sync_mod.main(["--delete", "--queue-dir", str(custom_q)])
            self.assertEqual(rc_del, 0)
            self.assertTrue((root / ".custom_q_issue_cache.json").exists())

        # 2. check_gh_installed() == False fails closed with IssueLookupError.
        with mock.patch.object(sync_mod, "check_gh_installed", return_value=False):
            with self.assertRaises(sync_mod.IssueLookupError):
                sync_mod.find_existing_issue("saverchenkov/EvoMu", -9500, dry_run=False)

        # 3. _sync_lock works without fcntl via msvcrt and via O_CREAT|O_EXCL fallback.
        with tempfile.TemporaryDirectory() as td:
            lock_p = Path(td) / "sync.lock"
            fake_msvcrt = mock.Mock()
            fake_msvcrt.LK_LOCK = 1
            fake_msvcrt.LK_UNLCK = 0
            with mock.patch.object(sync_mod, "fcntl", None), mock.patch.object(sync_mod, "msvcrt", fake_msvcrt):
                with sync_mod._sync_lock(lock_p):
                    self.assertTrue(lock_p.exists())
            self.assertEqual(fake_msvcrt.locking.call_count, 2)
            self.assertEqual(fake_msvcrt.locking.call_args_list[0].args[1:], (1, 1))
            self.assertEqual(fake_msvcrt.locking.call_args_list[1].args[1:], (0, 1))

            excl_lock = Path(td) / "excl.lock"
            with mock.patch.object(sync_mod, "fcntl", None), mock.patch.object(sync_mod, "msvcrt", None):
                with sync_mod._sync_lock(excl_lock):
                    self.assertTrue(excl_lock.exists())
            self.assertFalse(excl_lock.exists())

    def test_dedup_same_step_macho_and_client_python_queue_bundles(self) -> None:
        trace_py = (
            'Traceback (most recent call last):\n'
            '  File "packages/fitting/ui/fittingSlotController.py", line 91, in FitModule\n'
            "UserError: User error, msg=ModuleFitFailed, dict={'reason': 'Low CPU'}\n"
        )
        client_bundle = {
            "fingerprint": "be997965964ffe5b",
            "stack_hash": 111111111,
            "stack_key": "playtester:client-python:client_traceback",
            "report_source": "f12_manual",
            "step": 96364,
            "git_head": "3c6b4a75c",
            "kind": "client_traceback",
            "subsystem": "client-python",
            "summary": "User error, msg=ModuleFitFailed\nLocation: fittingSlotController.py:91",
            "trace": trace_py,
            "traceback": trace_py,
            "manual_report": {
                "report_key": "playtester_step96364_be997965964ffe5b",
                "category_id": "client-python",
                "category_name": "client_traceback",
                "title": "Client exception: User error, msg=ModuleFitFailed",
                "description": "User error, msg=ModuleFitFailed",
            },
            "flight_recorder": [],
        }
        macho_summary = json.dumps(
            {
                "service": "dogmaIM",
                "method": "Fit",
                "error": "UserError('ModuleFitFailed', {'reason': 'Low CPU'})",
            }
        )
        macho_bundle = {
            "fingerprint": "fc0c0ad7d60d499e",
            "stack_hash": 222222222,
            "stack_key": "playtester:macho:protocol_error",
            "report_source": "f12_manual",
            "step": 96364,
            "git_head": "3c6b4a75c",
            "kind": "protocol_error",
            "subsystem": "macho",
            "summary": macho_summary,
            "trace": "",
            "traceback": "",
            "manual_report": {
                "report_key": "playtester_step96364_fc0c0ad7d60d499e",
                "category_id": "macho",
                "category_name": "protocol_error",
                "title": "MachoNet error on click_widget (dogmaIM.Fit): UserError('ModuleFitFailed')",
                "description": macho_summary,
            },
            "flight_recorder": [
                {
                    "offset_ms": -8,
                    "service": "dogmaIM",
                    "method": "Fit",
                    "args_summary": "(1001, 2002)",
                    "status": "UserError('ModuleFitFailed')",
                    "duration_micros": 3100,
                }
            ],
        }

        # Different step must NOT absorb.
        other_step_client = dict(client_bundle, step=96365)
        kept_diff, abs_diff = sync_mod._dedup_same_step_macho_client_bundles(
            [("a.json", other_step_client), ("b.json", dict(macho_bundle))]
        )
        self.assertEqual(len(kept_diff), 2)
        self.assertEqual(abs_diff, {})

        # Mismatched UserError key on same step must NOT absorb.
        other_key_client = dict(
            client_bundle,
            trace='File "x.py", line 1\nUserError: User error, msg=CannotFitStackedModule',
            traceback='File "x.py", line 1\nUserError: User error, msg=CannotFitStackedModule',
        )
        kept_mismatch, abs_mismatch = sync_mod._dedup_same_step_macho_client_bundles(
            [("a.json", other_key_client), ("b.json", dict(macho_bundle))]
        )
        self.assertEqual(len(kept_mismatch), 2)
        self.assertEqual(abs_mismatch, {})

        # Real matching pair (even with client filename sorting before macho): 1 issue + both files archived.
        # Also verify BF-01: pre-existing `[Environment] Zero server requests` issue IS discoverable via
        # find_existing_issue, yet `main()` must NOT collide onto it via alias hash.
        env_zero_hash = sync_mod._fnv1a_i64("env:zero_server_requests")
        fake_gh = FakeGitHubCLI()
        fake_gh.created_issues.append(
            {
                "number": 999,
                "title": "[Environment] Zero server requests reached server",
                "labels": ["environment"],
                "body": (
                    f"**Signature Hash:** `0x{(env_zero_hash & 0xFFFFFFFFFFFFFFFF):016x}` "
                    f"(or `{env_zero_hash}`)\n"
                ),
                "state": "OPEN",
                "url": "https://github.com/saverchenkov/EvoMu/issues/999",
            }
        )
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            qdir = root / "queue"
            udir = root / "uploaded"
            qdir.mkdir(parents=True)
            c_name = "playtester_step96364_be997965964ffe5b.json"
            m_name = "playtester_step96364_fc0c0ad7d60d499e.json"
            (qdir / c_name).write_text(json.dumps(client_bundle), encoding="utf-8")
            (qdir / m_name).write_text(json.dumps(macho_bundle), encoding="utf-8")

            with mock.patch.object(sync_mod, "check_gh_installed", return_value=True), mock.patch.object(
                sync_mod.subprocess, "run", side_effect=fake_gh
            ):
                self.assertEqual(
                    sync_mod.find_existing_issue("saverchenkov/EvoMu", env_zero_hash),
                    (999, "OPEN"),
                )
                rc = sync_mod.main(["--queue-dir", str(qdir), "--uploaded-dir", str(udir), "--cache-file", ""])
            self.assertEqual(rc, 0)
            self.assertEqual(len(fake_gh.created_issues), 2)
            self.assertEqual(len(fake_gh.comments), 0)
            issue = fake_gh.created_issues[-1]
            self.assertIn("[macho]", issue["title"])
            self.assertIn("**Occurrences Captured:** `1`", issue["body"])
            self.assertIn("dogmaIM.Fit", issue["body"])
            self.assertIn("MachoNet RPC Flight Recorder", issue["body"])
            self.assertIn("### 🐍 Client Python Traceback", issue["body"])
            self.assertIn("fittingSlotController.py", issue["body"])
            self.assertNotIn(str(env_zero_hash), issue["body"])
            self.assertEqual(list(qdir.glob("*.json")), [])
            self.assertTrue((udir / c_name).exists())
            self.assertTrue((udir / m_name).exists())

        # Non-env client bundle records its effective alias hash on the absorbed macho bundle.
        non_env_client = dict(
            client_bundle,
            flight_recorder=[
                {
                    "offset_ms": -5,
                    "service": "dogmaIM",
                    "method": "Fit",
                    "args_summary": "(1001, 2002)",
                    "status": "UserError('ModuleFitFailed')",
                    "duration_micros": 1200,
                }
            ],
        )
        kept_non_env, _ = sync_mod._dedup_same_step_macho_client_bundles(
            [("a.json", non_env_client), ("b.json", dict(macho_bundle))]
        )
        self.assertEqual(len(kept_non_env), 1)
        self.assertIn(sync_mod._effective_bundle_hash(non_env_client), kept_non_env[0][1]["alias_hashes"])
        self.assertIn(111111111, kept_non_env[0][1]["alias_hashes"])

        # BF-02: Non-UserError client traceback (KeyError) mentioning UserError in Local variables / frame must NOT absorb.
        keyerr_client_trace = (
            'Traceback (most recent call last):\n'
            '  File "packages/fitting/ui/fittingSlotController.py", line 91, in FitModule\n'
            "    raise UserError('ModuleFitFailed')\n"
            "KeyError: 'shipID'\n"
            "Local variables:\n"
            "  msg = \"User error, msg=ModuleFitFailed\"\n"
            "EXCEPTION END\n"
        )
        keyerr_client = dict(
            client_bundle,
            summary="Client exception: KeyError: 'shipID' (UserError('ModuleFitFailed'))",
            trace=keyerr_client_trace,
            traceback=keyerr_client_trace,
            manual_report={
                "report_key": "playtester_step96364_deadbeef",
                "category_id": "client-python",
                "category_name": "client_traceback",
                "title": "Client exception: KeyError: UserError('ModuleFitFailed')",
                "description": keyerr_client_trace,
            },
        )
        kept_keyerr, abs_keyerr = sync_mod._dedup_same_step_macho_client_bundles(
            [("a.json", keyerr_client), ("b.json", dict(macho_bundle))]
        )
        self.assertEqual(len(kept_keyerr), 2)
        self.assertEqual(abs_keyerr, {})

        # P2 #2: Non-manual bundles must not match _is_macho_protocol_bundle.
        non_manual_macho = {
            "report_source": "exception",
            "subsystem": "macho",
            "kind": "protocol_error",
            "stack_key": "playtester:macho:protocol_error",
            "step": 96364,
        }
        self.assertFalse(sync_mod._is_macho_protocol_bundle(non_manual_macho))

        # Dual-tagged manual macho bundle with client_traceback kind must not self-match as client candidate.
        dual_tagged_macho = dict(macho_bundle, kind="client_traceback")
        kept_dual, abs_dual = sync_mod._dedup_same_step_macho_client_bundles([("m.json", dual_tagged_macho)])
        self.assertEqual(len(kept_dual), 1)
        self.assertEqual(abs_dual, {})

    def test_extract_client_user_error_key_custom_info_preserves_subkey_past_error_name(self) -> None:
        self.assertEqual(
            sync_mod.extract_client_user_error_key(
                "User error, msg=CustomInfo, dict={'info': 'FittingError: no slots'}"
            ),
            "CustomInfo:FittingError",
        )
        self.assertEqual(
            sync_mod.extract_client_user_error_key(
                "UserError('CustomInfo', {'info': 'ValidationError: slot full'})"
            ),
            "CustomInfo:ValidationError",
        )
        self.assertIsNone(
            sync_mod.extract_client_user_error_key(
                "KeyError: \"User error, msg=CustomInfo, dict={'info': 'FittingError: no slots'}\""
            )
        )

    def test_f12_manual_semantic_dedup_across_search_lag_cache(self) -> None:
        # Simulates #1591 + #1592 arriving 44s apart with rephrased titles before GitHub Search indexes #1591.
        b_1591 = {
            "report_source": "f12_manual",
            "fingerprint": "3e2bcddccc66ef00",
            "stack_hash": 4479900602555887360,
            "stack_key": "playtester:contracts:ui_state_desync",
            "trace": "",
            "kind": "ui_state_desync",
            "subsystem": "contracts",
            "manual_report": {
                "report_key": "playtester_step102156_3e2bcddccc66ef00",
                "category_id": "contracts",
                "category_name": "ui_state_desync",
                "title": "Create Contract (3/4) edit_price ('I will receive') stays at 0.00 after Est. Price accept, upButton, and type_text",
                "description": "edit_price stayed at 0.00",
            },
        }
        b_1592 = {
            "report_source": "f12_manual",
            "fingerprint": "d6ad69d0596ad673",
            "stack_hash": -3001000000000000000,
            "stack_key": "playtester:contracts:ui_state_desync",
            "trace": "",
            "kind": "ui_state_desync",
            "subsystem": "contracts",
            "manual_report": {
                "report_key": "playtester_step102161_d6ad69d0596ad673",
                "category_id": "contracts",
                "category_name": "ui_state_desync",
                "title": "CreateContractWnd (3/4) edit_price ('I will receive') remains stuck at '0.00' after ConEstPrice, upButton, and type_text",
                "description": "edit_price stayed at 0.00",
            },
        }
        b_distinct = {
            "report_source": "f12_manual",
            "fingerprint": "1111222233334444",
            "stack_hash": 1111222233334444,
            "stack_key": "playtester:contracts:ui_state_desync",
            "trace": "",
            "kind": "ui_state_desync",
            "subsystem": "contracts",
            "manual_report": {
                "report_key": "playtester_step102170_1111222233334444",
                "category_id": "contracts",
                "category_name": "ui_state_desync",
                "title": "CreateContractWnd (2/4) checkbox select_all fails to toggle item selection",
                "description": "select_all failed",
            },
        }

        class SearchLaggyGitHubCLI(FakeGitHubCLI):
            def __call__(self, cmd, **kwargs):
                # Force `gh issue list --search` to miss created issues (search-index lag simulation)
                if cmd[:3] == ["gh", "issue", "list"]:
                    return subprocess.CompletedProcess(cmd, 0, stdout="[]", stderr="")
                return super().__call__(cmd, **kwargs)

        fake_gh = SearchLaggyGitHubCLI()
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            qdir = root / "queue"
            udir = root / "uploaded"
            qdir.mkdir(parents=True)

            # Sync #1591 first
            (qdir / "01_1591.json").write_text(json.dumps(b_1591), encoding="utf-8")
            with mock.patch.object(sync_mod, "check_gh_installed", return_value=True), mock.patch.object(
                sync_mod.subprocess, "run", side_effect=fake_gh
            ):
                rc1 = sync_mod.main(["--queue-dir", str(qdir), "--uploaded-dir", str(udir)])
            self.assertEqual(rc1, 0)
            self.assertEqual(len(fake_gh.created_issues), 1)
            issue_num = fake_gh.created_issues[0]["number"]

            # Sync #1592 + distinct contracts bug 44s later -> #1592 comments on #1591, distinct opens #2
            (qdir / "02_1592.json").write_text(json.dumps(b_1592), encoding="utf-8")
            (qdir / "03_distinct.json").write_text(json.dumps(b_distinct), encoding="utf-8")
            with mock.patch.object(sync_mod, "check_gh_installed", return_value=True), mock.patch.object(
                sync_mod.subprocess, "run", side_effect=fake_gh
            ):
                rc2 = sync_mod.main(["--queue-dir", str(qdir), "--uploaded-dir", str(udir)])
            self.assertEqual(rc2, 0)
            self.assertEqual(len(fake_gh.created_issues), 2)
            self.assertEqual(len(fake_gh.comments), 1)
            self.assertEqual(fake_gh.comments[0]["number"], issue_num)

            # F-2 regression: heuristic manual_recent match must NOT pollute issue_cache.json["repos"] with b_1592's hash
            cache_data = json.loads((root / "issue_cache.json").read_text(encoding="utf-8"))
            repo_cache = cache_data["repos"]["saverchenkov/EvoMu"]
            self.assertIn(sync_mod._issue_cache_key(sync_mod._effective_bundle_hash(b_1591)), repo_cache)
            self.assertNotIn(sync_mod._issue_cache_key(sync_mod._effective_bundle_hash(b_1592)), repo_cache)

            # F-1 regression: non-symptom protocol_error and server_error bundles must NEVER fuzzy-merge by title tokens
            gw_ok_fr = [{"kind": "quasar", "service": "quasar", "method": "Ping", "status": "OK"}]
            proto_a = {
                "report_source": "f12_manual",
                "fingerprint": "aaaa000000000001",
                "stack_hash": 100000000000001,
                "stack_key": "playtester:quasar:protocol_error",
                "trace": "",
                "kind": "protocol_error",
                "subsystem": "quasar",
                "action_error": "BalanceTimeout",
                "flight_recorder": gw_ok_fr,
                "manual_report": {
                    "report_key": "playtester_step102201_aaaa000000000001",
                    "category_id": "quasar",
                    "category_name": "protocol_error",
                    "title": "Quasar error on open_neocom (BalanceRequest): TimeoutException",
                    "description": "BalanceRequest timed out",
                },
            }
            proto_b = {
                "report_source": "f12_manual",
                "fingerprint": "aaaa000000000002",
                "stack_hash": 100000000000002,
                "stack_key": "playtester:quasar:protocol_error",
                "trace": "",
                "kind": "protocol_error",
                "subsystem": "quasar",
                "action_error": "CatalogTimeout",
                "flight_recorder": gw_ok_fr,
                "manual_report": {
                    "report_key": "playtester_step102202_aaaa000000000002",
                    "category_id": "quasar",
                    "category_name": "protocol_error",
                    "title": "Quasar error on open_neocom (CatalogRequest): TimeoutException",
                    "description": "CatalogRequest timed out",
                },
            }
            srv_a = {
                "report_source": "f12_manual",
                "fingerprint": "bbbb000000000001",
                "stack_hash": 200000000000001,
                "stack_key": "playtester:eve-server:server_error",
                "trace": "",
                "kind": "server_error",
                "subsystem": "eve-server",
                "manual_report": {
                    "report_key": "playtester_step102203_bbbb000000000001",
                    "category_id": "eve-server",
                    "category_name": "server_error",
                    "title": "Server ERROR on click_widget (market.GetOrders)",
                    "description": "GetOrders failed",
                },
            }
            srv_b = {
                "report_source": "f12_manual",
                "fingerprint": "bbbb000000000002",
                "stack_hash": 200000000000002,
                "stack_key": "playtester:eve-server:server_error",
                "trace": "",
                "kind": "server_error",
                "subsystem": "eve-server",
                "manual_report": {
                    "report_key": "playtester_step102204_bbbb000000000002",
                    "category_id": "eve-server",
                    "category_name": "server_error",
                    "title": "Server ERROR on click_widget (market.PlaceOrder)",
                    "description": "PlaceOrder failed",
                },
            }
            (qdir / "04_proto_a.json").write_text(json.dumps(proto_a), encoding="utf-8")
            (qdir / "05_proto_b.json").write_text(json.dumps(proto_b), encoding="utf-8")
            (qdir / "06_srv_a.json").write_text(json.dumps(srv_a), encoding="utf-8")
            (qdir / "07_srv_b.json").write_text(json.dumps(srv_b), encoding="utf-8")
            with mock.patch.object(sync_mod, "check_gh_installed", return_value=True), mock.patch.object(
                sync_mod.subprocess, "run", side_effect=fake_gh
            ):
                rc3 = sync_mod.main(["--queue-dir", str(qdir), "--uploaded-dir", str(udir)])
            self.assertEqual(rc3, 0)
            self.assertEqual(len(fake_gh.created_issues), 6)
            self.assertEqual(len(fake_gh.comments), 1)


class TestGitHubOutputSanitization(unittest.TestCase):
    """Verify title/body sanitization before gh issue create/comment without mutating signature hashes."""

    def test_sanitize_github_text_redacts_repo_home_hosts_users_and_ssh_keys(self) -> None:
        fake_home = Path("/".join(("", "var", "custom_homes", "pilot_alice")))
        fake_repo = fake_home / "workspace" / "EvoMu" / ".worktrees" / "wt-t3d"
        win_home = "\\".join(("C:", "Users", "pilot_bob"))
        win_home_lower = "\\".join(("c:", "users", "pilot_bob"))
        win_home_json = win_home.replace("\\", "\\\\")
        linux_home = "/".join(("", "home", "pilot_carol"))
        mixed_sibling = "\\var\\custom_homes\\pilot_alice/workspace/evomu-playtester/crates/eve-server/src/main.rs"
        raw = (
            f"Crash in {fake_repo}/tools/client-harness/playtester.py and "
            f"{mixed_sibling}\n"
            f"SharedCache: {fake_home}/Library/Application Support/EVE Online\n"
            f"WinPath: {win_home}\\AppData\\Local\\CCP\\EVE and {win_home_lower}\\cache and {win_home_json}\\\\logs\n"
            f"Remote Linux: {linux_home}/code/EvoMu/src/lib.rs\n"
            "Workstation: devbox-99.internal.example and devbox-99. and devbox-99.local\n"
            "Users: pilot_alice, PILOT_ALICE., and pilot_alice.log\n"
            "Auth1: ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIMockTestKeyMaterial123456 pilot_alice@devbox-99 keep trailing text\n"
            "Auth2: ecdsa-sha2-nistp256 AAAAE2VjZHNhLXNoYTItbmlzdHAyNTYAAAAIMockEcdsaKey1234 comment@host ok\n"
            "Auth3: sk-ssh-ed25519@openssh.com AAAAGnNrLXNzaC1lZDI1NTE5QG9wZW5zc2guY29tMockKey123456 tag@host preserved\n"
            "AuthPair: ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIFirstKeyNoComment123 ssh-rsa AAAAB3NzaC1yc2EAAAASecondKeyNoComment456\n"
            "Keep server client evomu and **Signature Hash:** `0xdeadbeefcafebabe` (or `-2401053088876216514`)"
        )
        win_repo = "\\".join(("D:", "Dev", "EvoMu", ".worktrees", "r1"))
        clean_env = {"USER": "pilot_alice", "USERNAME": "", "LOGNAME": ""}
        with mock.patch.dict(os.environ, clean_env, clear=False), mock.patch.object(
            sync_mod.socket, "gethostname", return_value="devbox-99"
        ), mock.patch.object(
            sync_mod.socket, "getfqdn", return_value="devbox-99.internal.example"
        ), mock.patch.object(
            sync_mod.getpass, "getuser", return_value="pilot_alice"
        ):
            cleaned = sync_mod.sanitize_github_text(raw, home_dir=fake_home, repo_root=fake_repo)
            rel_cleaned = sync_mod.sanitize_github_text("Version 1.2.3 stays intact.", home_dir=".", repo_root=".")
            win_out = sync_mod.sanitize_github_text(
                f"{win_repo}\\src\\main.rs and {win_home_lower}/logs",
                home_dir=win_home,
                repo_root=win_repo,
            )
            # Idempotent when applied twice before gh egress (inside same isolated env)
            re_cleaned = sync_mod.sanitize_github_text(cleaned, home_dir=fake_home, repo_root=fake_repo)
            # Home ending in `/home` or `/repo` must NEVER corrupt `<home>` -> `<<user>>` or `'home station'`,
            # and unset Path.home() (`RuntimeError`) must still degrade safely.
            app_home = "/".join(("", "app", "home"))
            ci_out = sync_mod.sanitize_github_text(
                f"{app_home}/cache and home station and users list and repo path",
                home_dir=app_home,
                repo_root=fake_repo,
            )
            with mock.patch.object(sync_mod.Path, "home", side_effect=RuntimeError("HOME unset")):
                no_home_out = sync_mod.sanitize_github_text(f"{linux_home}/work and {fake_repo}/x.py", repo_root=fake_repo)

        # Generic dotless hostnames (`server`, `client`, `ubuntu`, `python`, `evomu`, `localhost.localdomain`)
        # MUST NOT bypass `_SAFE_LOGIN_NAMES`.
        for generic_host in ("server", "client", "ubuntu", "python", "evomu", "localhost.localdomain"):
            with mock.patch.dict(os.environ, {"USER": "", "USERNAME": "", "LOGNAME": ""}, clear=False), mock.patch.object(
                sync_mod.socket, "gethostname", return_value=generic_host
            ), mock.patch.object(
                sync_mod.socket, "getfqdn", return_value=generic_host
            ), mock.patch.object(
                sync_mod.getpass, "getuser", return_value="runner"
            ):
                preserved = sync_mod.sanitize_github_text(
                    "```python\n[Client Crash] Zero server requests in evomu on ubuntu localhost.localdomain\n```",
                    home_dir=fake_home,
                    repo_root=fake_repo,
                )
            self.assertEqual(
                preserved,
                "```python\n[Client Crash] Zero server requests in evomu on ubuntu localhost.localdomain\n```",
            )

        for leaked in (
            "pilot_alice",
            "PILOT_ALICE",
            "pilot_bob",
            "pilot_carol",
            "devbox-99",
            "AAAAC3NzaC1lZDI1NTE5AAAAIMockTestKeyMaterial123456",
            "AAAAE2VjZHNhLXNoYTItbmlzdHAyNTYAAAAIMockEcdsaKey1234",
            "AAAAGnNrLXNzaC1lZDI1NTE5QG9wZW5zc2guY29tMockKey123456",
            "AAAAC3NzaC1lZDI1NTE5AAAAIFirstKeyNoComment123",
            "AAAAB3NzaC1yc2EAAAASecondKeyNoComment456",
            str(fake_home),
            str(fake_repo),
        ):
            self.assertNotIn(leaked, cleaned)
        self.assertIn("<repo>/tools/client-harness/playtester.py", cleaned)
        self.assertIn("<repo>/crates/eve-server/src/main.rs", cleaned)
        self.assertIn("<home>/Library/Application Support/EVE Online", cleaned)
        self.assertIn(r"<home>\AppData\Local\CCP\EVE", cleaned)
        self.assertIn(r"<home>\cache", cleaned)
        self.assertIn(r"<home>\\logs", cleaned)
        self.assertIn("<home>/code/EvoMu/src/lib.rs", cleaned)
        self.assertIn("Workstation: <host> and <host>. and <host>.local", cleaned)
        self.assertIn("Users: <user>, <user>., and <user>.log", cleaned)
        self.assertIn("Auth1: <ssh-key-redacted> keep trailing text", cleaned)
        self.assertIn("Auth2: <ssh-key-redacted> ok", cleaned)
        self.assertIn("Auth3: <ssh-key-redacted> preserved", cleaned)
        self.assertIn("AuthPair: <ssh-key-redacted> <ssh-key-redacted>\n", cleaned)
        self.assertIn("Keep server client evomu", cleaned)
        self.assertIn("**Signature Hash:** `0xdeadbeefcafebabe` (or `-2401053088876216514`)", cleaned)
        self.assertEqual(rel_cleaned, "Version 1.2.3 stays intact.")
        self.assertEqual(win_out, r"<repo>\src\main.rs and <home>/logs")
        self.assertEqual(cleaned, re_cleaned)
        self.assertEqual(ci_out, "<home>/cache and home station and users list and repo path")
        self.assertEqual(no_home_out, "<home>/work and <repo>/x.py")

    def test_pre_sanitization_truncation_and_deep_paths_in_titles_bodies_and_comments(self) -> None:
        deep_home = Path("/".join(("", "var", "deep_home", "pilot_trunc")))
        long_seg = "team_workspace_directory_that_pushes_repo_path_past_sixty_characters"
        deep_repo = deep_home / long_seg / "EvoMu" / ".worktrees" / "r99"
        long_exc_msg = "Connection refused to host corp-macbook-pro-16.internal.example:26000 during handshake"
        # Exceed MAX_GITHUB_BODY_CHARS (62,000) to force format_markdown_issue pass 3 (`trim_sections=True`)
        # and `_cap_markdown_body` slicing while asserting no leaked path/host/user survives around boundaries.
        long_trace = (
            "Traceback (most recent call last):\n"
            f'  File "{deep_repo}/tools/client-harness/evomu_site.py", line 99, in connect\n'
            f'    raise RuntimeError("{long_exc_msg} under {deep_home}/SharedCache")\n'
            + ("# padding frame " + ("x" * 180) + "\n") * 340
            + f'# tail anchor {deep_repo}/tail_mod.py on corp-macbook-pro-16\n'
            + f'RuntimeError: {long_exc_msg} from {deep_repo}/src/net.py\n'
        )
        crash_bundle = _make_crash_bundle(
            stack_hash=-5566778899001122334,
            stack_key="evomu_site:connect",
            trace=long_trace,
        )
        crash_bundle["server_logs_before"] = [
            f"[INFO] line {idx} from {deep_repo}/crates/eve-server/src/lib.rs for pilot_trunc"
            for idx in range(95)
        ]
        manual_deep = _make_crash_bundle(
            stack_hash=-6677889900112233445,
            stack_key="manual:deep_path",
            trace="",
        )
        manual_deep["manual_report"] = {
            "report_key": "playtester_step0002_trunc01",
            "category_id": "client-python",
            "title": f"Error in {deep_repo}/crates/eve-server/src/main.rs for pilot_trunc",
            "description": ("Prefix " * 3000) + f"\nBoundary {deep_repo}/desc_leak by pilot_trunc\n" + ("Suffix " * 100),
            "reproduction_steps": ("Step " * 850) + f"\nRepro {deep_home}/Cache for pilot_trunc\n",
            "computer_info": ("Info " * 850) + "\nHost: corp-macbook-pro-16.internal.example | User: pilot_trunc",
        }
        manual_deep["server_logs_before"] = [f"[INFO] pad {i} {deep_repo}/srv.rs" for i in range(900)]

        with mock.patch.dict(os.environ, {"USER": "pilot_trunc", "USERNAME": "", "LOGNAME": ""}, clear=False), mock.patch.object(
            sync_mod.Path, "home", return_value=deep_home
        ), mock.patch.object(
            sync_mod.socket, "gethostname", return_value="corp-macbook-pro-16"
        ), mock.patch.object(
            sync_mod.socket, "getfqdn", return_value="corp-macbook-pro-16.internal.example"
        ), mock.patch.object(
            sync_mod.getpass, "getuser", return_value="pilot_trunc"
        ):
            orig_compile = sync_mod.sanitize_github_text
            with mock.patch.object(
                sync_mod,
                "sanitize_github_text",
                side_effect=lambda txt, **kw: orig_compile(
                    txt,
                    home_dir=kw.get("home_dir", deep_home),
                    repo_root=kw.get("repo_root", deep_repo),
                ),
            ):
                crash_title, _ = sync_mod.build_issue_title_and_labels(crash_bundle)
                manual_title, _ = sync_mod.build_issue_title_and_labels(manual_deep)
                crash_body = sync_mod.format_markdown_issue(crash_bundle)
                manual_body = sync_mod.format_markdown_issue(manual_deep)
                comment_body = sync_mod.format_occurrence_comment(crash_bundle, 2)

        for output in (crash_title, manual_title, crash_body, manual_body, comment_body):
            for leaked in ("corp-macbook-pro-16", "internal.example", "pilot_trunc", str(deep_home), str(deep_repo), long_seg):
                self.assertNotIn(leaked, output)
        self.assertIn("<host>", crash_title)
        self.assertIn("<repo>/crates/eve-server/src/main.rs", manual_title)
        self.assertIn("<repo>/tools/client-harness/evomu_site.py", crash_body)
        self.assertIn("middle of traceback truncated to fit GitHub body limit", crash_body)
        self.assertLessEqual(len(crash_body), sync_mod.MAX_GITHUB_BODY_CHARS)
        self.assertLessEqual(len(manual_body), sync_mod.MAX_GITHUB_BODY_CHARS)
        self.assertIn("_[Description truncated]_", manual_body)
        self.assertIn("<host>", comment_body)

    def test_gh_issue_create_fallback_and_comment_sanitize_without_altering_hash(self) -> None:
        fake_home = Path("/".join(("", "tmp", "evomu_test_homes", "pilot_delta")))
        fake_repo = fake_home / "src" / "EvoMu"
        real_repo = Path(sync_mod.__file__).resolve().parents[1]
        other_linux_home = "/".join(("", "home", "pilot_echo"))
        trace = (
            "Traceback (most recent call last):\n"
            f'  File "{real_repo}/tools/client-harness/evomu_site.py", line 42, in on_click\n'
            f'    raise RuntimeError("Missing cache under {fake_home}/SharedCache as pilot_delta on ws-delta.example")\n'
            f'RuntimeError: Missing cache under {fake_home}/SharedCache\n'
        )
        bundle = _make_crash_bundle(
            stack_hash=-3344556677889900112,
            stack_key="evomu_site:on_click",
            trace=trace,
        )
        bundle["server_logs_before"] = [
            f"[INFO] Loaded workspace {real_repo}/crates/eve-server/src/lib.rs as user pilot_delta on ws-delta.example"
        ]
        bundle["manual_report"] = {
            "report_key": "playtester_step0001_sanit001",
            "category_id": "client-python",
            "category_name": "client-python",
            "title": f"Crash at {real_repo}/tools/x.py for pilot_delta",
            "description": f"Seen by pilot_delta under {fake_home}/SharedCache on {other_linux_home}/work",
            "client_logs_tail": [f"Opened {fake_home}/logs/client.log"],
            "computer_info": f"Repo: {fake_repo} | Host: ws-delta.example | Login: pilot_delta | key ssh-rsa AAAAB3NzaC1yc2EAAAADAQABMockKey12345",
        }
        expected_hash = sync_mod._effective_bundle_hash(bundle)
        expected_unsigned = expected_hash & 0xFFFFFFFFFFFFFFFF

        # Verify fallback `gh issue create` (without `--label`) and `gh issue comment` both sanitize.
        fake_gh = FakeGitHubCLI()

        def flaky_label_gh(cmd, **kwargs):  # type: ignore[no-untyped-def]
            if cmd[:3] == ["gh", "issue", "create"] and "--label" in cmd:
                raise subprocess.CalledProcessError(1, cmd, stderr="label rejected")
            return fake_gh(cmd, **kwargs)

        def assert_clean(txt: str) -> None:
            for leaked in (
                str(fake_home),
                str(fake_repo),
                str(real_repo),
                "pilot_delta",
                "pilot_echo",
                "ws-delta.example",
                "AAAAB3NzaC1yc2EAAAADAQABMockKey12345",
            ):
                self.assertNotIn(leaked, txt)

        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            cache_file = root / "issue_cache.json"
            with mock.patch.dict(os.environ, {"USER": "pilot_delta", "USERNAME": "", "LOGNAME": ""}, clear=False), mock.patch.object(
                sync_mod.Path, "home", return_value=fake_home
            ), mock.patch.object(
                sync_mod.socket, "gethostname", return_value="ws-delta"
            ), mock.patch.object(
                sync_mod.socket, "getfqdn", return_value="ws-delta.example"
            ), mock.patch.object(
                sync_mod.getpass, "getuser", return_value="pilot_delta"
            ):
                # Also verify dry-run prints sanitized title/body cleanly.
                dry_buf = io.StringIO()
                with contextlib.redirect_stdout(dry_buf):
                    rc_dry = sync_mod.create_or_update_issue(
                        "saverchenkov/EvoMu",
                        bundle,
                        occurrences=1,
                        dry_run=True,
                    )
                self.assertEqual(rc_dry, 999999)
                assert_clean(dry_buf.getvalue())

                # Real creation through the label-less fallback `gh issue create` path:
                with mock.patch.object(sync_mod, "check_gh_installed", return_value=True), mock.patch.object(
                    sync_mod.subprocess, "run", side_effect=flaky_label_gh
                ):
                    created_num = sync_mod.create_or_update_issue(
                        "saverchenkov/EvoMu",
                        bundle,
                        occurrences=1,
                        cache_file=cache_file,
                    )
                self.assertIsNotNone(created_num)
                created = fake_gh.created_issues[0]
                assert_clean(created["title"])
                assert_clean(created["body"])
                self.assertIn("<repo>/tools/x.py", created["title"])
                self.assertIn("<repo>/tools/client-harness/evomu_site.py", created["body"])
                self.assertIn("<home>", created["body"])
                self.assertIn("<host>", created["body"])
                self.assertIn("<user>", created["body"])
                self.assertIn("<ssh-key-redacted>", created["body"])
                self.assertIn(f"**Signature Hash:** `0x{expected_unsigned:016x}` (or `{expected_hash}`)", created["body"])

                # Second occurrence (without cache, forcing `find_existing_issue` signature lookup) MUST dedup onto
                # the same issue and post a sanitized comment via `gh issue comment`.
                with mock.patch.object(sync_mod, "check_gh_installed", return_value=True), mock.patch.object(
                    sync_mod.subprocess, "run", side_effect=fake_gh
                ):
                    dup_num = sync_mod.create_or_update_issue(
                        "saverchenkov/EvoMu",
                        bundle,
                        occurrences=2,
                        cache_file=None,
                    )
                self.assertEqual(dup_num, created_num)
                self.assertEqual(len(fake_gh.comments), 1)
                assert_clean(fake_gh.comments[0]["body"])
                self.assertIn("<repo>/tools/client-harness/evomu_site.py", fake_gh.comments[0]["body"])
                self.assertIn("<home>", fake_gh.comments[0]["body"])
                self.assertIn("<host>", fake_gh.comments[0]["body"])
                self.assertIn("<user>", fake_gh.comments[0]["body"])

                # Hash computation stays identical before/after.
                self.assertEqual(sync_mod._effective_bundle_hash(bundle), expected_hash)

    def test_raw_json_multiline_escapes_redos_resistance_and_sentence_delimiters(self) -> None:
        import time

        custom_home = Path("/".join(("", "opt", "pilot_ws", "pilot_json")))
        custom_repo = Path("/".join(("", "opt", "org", "EvoMu")))
        win_home = "\\".join(("C:", "Users", "pilot_winjson"))
        linux_home = "/".join(("", "home", "pilot_json2"))
        # BF-01: multiline values serialized into `Raw Session & Diagnostics Metadata` have literal `\n` escapes;
        # every token on line 2+ MUST be redacted before `json.dumps` and `bundle` must remain unmutated.
        multiline_bundle = _make_crash_bundle(
            stack_hash=-7788990011223344556,
            stack_key="multine:json_escape",
            trace=(
                "Thrown at:\n"
                f"{custom_repo}/crates/eve-server/src/lib.rs(131)\n"
                f"{linux_home}/work/client.py\n"
                f"{win_home}\\logs\\eve.log\n"
                "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIMultilineJsonLeakKey123456\n"
                "devbox-json.internal.example\n"
                "pilot_json\n"
            ),
        )
        multiline_bundle["manual_report"] = {
            "report_key": "playtester_step0003_json01",
            "category_id": "client-python",
            "title": "Multiline JSON escape test",
            "description": (
                "Line 1\n"
                f"{custom_home}/cache\n"
                f"{custom_repo}.\n"
                f"{{{custom_repo}}}\n"
                "devbox-json.internal.example\n"
                "pilot_json"
            ),
            "computer_info": (
                "Header\n"
                "ssh-rsa AAAAB3NzaC1yc2EAAAADAQABMultilineKey654321\n"
                f"{linux_home}/notes"
            ),
        }
        orig_trace = multiline_bundle["trace"]
        orig_desc = multiline_bundle["manual_report"]["description"]
        expected_hash = sync_mod._effective_bundle_hash(multiline_bundle)

        with mock.patch.dict(os.environ, {"USER": "pilot_json", "USERNAME": "", "LOGNAME": ""}, clear=False), mock.patch.object(
            sync_mod.Path, "home", return_value=custom_home
        ), mock.patch.object(
            sync_mod.socket, "gethostname", return_value="devbox-json"
        ), mock.patch.object(
            sync_mod.socket, "getfqdn", return_value="devbox-json.internal.example"
        ), mock.patch.object(
            sync_mod.getpass, "getuser", return_value="pilot_json"
        ):
            orig_sanitize = sync_mod.sanitize_github_text
            with mock.patch.object(
                sync_mod,
                "sanitize_github_text",
                side_effect=lambda txt, **kw: orig_sanitize(
                    txt,
                    home_dir=kw.get("home_dir", custom_home),
                    repo_root=kw.get("repo_root", custom_repo),
                ),
            ):
                rendered = sync_mod.format_markdown_issue(multiline_bundle)

                # P2-01 delimiter check: sentence-final `.` and `{}` braces on non-home repo & home paths
                delim_cleaned = sync_mod.sanitize_github_text(
                    f"Saw {custom_repo}. and {{{custom_repo}}} and {{{linux_home}}} and {custom_repo}.py"
                )

                # BF-02 ReDoS linear-time test: 80 consecutive backslashes after `C:` must finish nearly instantaneously
                t0 = time.monotonic()
                redos_input = "C:" + ("\\" * 80) + "not_users"
                redos_out = sync_mod.sanitize_github_text(redos_input)
                elapsed_s = time.monotonic() - t0

        for leaked in (
            str(custom_home),
            str(custom_repo),
            "pilot_json",
            "pilot_json2",
            "pilot_winjson",
            "devbox-json",
            "AAAAC3NzaC1lZDI1NTE5AAAAIMultilineJsonLeakKey123456",
            "AAAAB3NzaC1yc2EAAAADAQABMultilineKey654321",
        ):
            self.assertNotIn(leaked, rendered)
        self.assertIn("<repo>/crates/eve-server/src/lib.rs(131)", rendered)
        self.assertIn("<ssh-key-redacted>", rendered)
        self.assertEqual(delim_cleaned, f"Saw <repo>. and {{<repo>}} and {{<home>}} and {custom_repo}.py")
        self.assertEqual(redos_out, redos_input)
        self.assertLess(elapsed_s, 0.5)
        # Source bundle and signature hash MUST never be mutated.
        self.assertEqual(multiline_bundle["trace"], orig_trace)
        self.assertEqual(multiline_bundle["manual_report"]["description"], orig_desc)
        self.assertEqual(sync_mod._effective_bundle_hash(multiline_bundle), expected_hash)


class TestTT29AndProc10FailureModesAndDedup(unittest.TestCase):
    """TT-29 failure-mode coverage and PROC-10 cross-channel/RPC dedup & closed-issue guards."""

    def test_tt29_gh_cli_api_failures_corrupt_json_create_failure_and_reopen_failure(self) -> None:
        bundle = _make_crash_bundle(
            stack_hash=-50101,
            trace=(
                'Traceback (most recent call last):\n'
                '  File "eve/client/script/ui/market.py", line 77, in BuyOrder\n'
                "KeyError: 'orderID'\n"
            ),
            flight_recorder=[{"service": "marketProxy", "method": "GetOrders", "status": "OK", "duration_micros": 100}],
            extra={
                "manual_report": {
                    "report_key": "playtester_step800_failapi",
                    "category_id": "client-python",
                    "title": "KeyError: 'orderID'",
                }
            },
        )

        # 1. Corrupt non-JSON or non-list JSON from `gh issue list` must fail closed with IssueLookupError.
        for bad_stdout in ("<html>502 Bad Gateway</html>", '{"message": "API rate limit exceeded"}'):
            def _corrupt_list(cmd, **kwargs):  # type: ignore[no-untyped-def]
                if cmd[:3] == ["gh", "issue", "list"]:
                    return subprocess.CompletedProcess(cmd, 0, stdout=bad_stdout, stderr="")
                raise AssertionError(f"Must fail closed before {cmd}")

            with mock.patch.object(sync_mod, "check_gh_installed", return_value=True), mock.patch.object(
                sync_mod.subprocess, "run", side_effect=_corrupt_list
            ):
                with self.assertRaises(sync_mod.IssueLookupError):
                    sync_mod.create_or_update_issue("saverchenkov/EvoMu", bundle, dry_run=False)

        # 2. `gh issue create` failing on BOTH labeled and label-less fallback retains queue file + attachments.
        def _create_always_fails(cmd, **kwargs):  # type: ignore[no-untyped-def]
            if cmd[:3] == ["gh", "label", "create"]:
                raise OSError("transient gh label failure")
            if cmd[:3] == ["gh", "issue", "list"]:
                return subprocess.CompletedProcess(cmd, 0, stdout="[]", stderr="")
            if cmd[:3] == ["gh", "issue", "create"]:
                raise subprocess.CalledProcessError(1, cmd, stderr="HTTP 500 Internal Server Error")
            raise AssertionError(f"Unexpected cmd: {cmd}")

        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            qdir = root / "queue"
            udir = root / "uploaded"
            qdir.mkdir(parents=True)
            att_dir = qdir / "attachments" / "playtester_step800_failapi"
            att_dir.mkdir(parents=True)
            (att_dir / "shot.png").write_bytes(b"PNG")
            (qdir / "01_fail.json").write_text(json.dumps(bundle), encoding="utf-8")

            with mock.patch.object(sync_mod, "check_gh_installed", return_value=True), mock.patch.object(
                sync_mod.subprocess, "run", side_effect=_create_always_fails
            ):
                rc = sync_mod.main(["--queue-dir", str(qdir), "--uploaded-dir", str(udir)])

            self.assertEqual(rc, 1)
            self.assertEqual([p.name for p in qdir.glob("*.json")], ["01_fail.json"])
            self.assertTrue((att_dir / "shot.png").exists())
            self.assertFalse((root / "issue_cache.json").exists())

        # 3. `gh issue reopen` fails on a matching CLOSED issue while comment succeeds -> cache preserves CLOSED state.
        eff_h = sync_mod._effective_bundle_hash(bundle)
        unsigned_h = eff_h & 0xFFFFFFFFFFFFFFFF
        fake_gh = FakeGitHubCLI()
        fake_gh.created_issues.append(
            {
                "number": 701,
                "title": "[Client Crash] KeyError: 'orderID'",
                "labels": ["bug", "client-crash"],
                "body": (
                    f"**Signature Hash:** `0x{unsigned_h:016x}` (or `{eff_h}`)\n\n"
                    "### 🐍 Client Python Traceback\n```python\n"
                    'File "eve/client/script/ui/market.py", line 77, in BuyOrder\n'
                    "KeyError: 'orderID'\n```\n"
                ),
                "state": "CLOSED",
                "url": "https://github.com/saverchenkov/EvoMu/issues/701",
            }
        )

        def _reopen_fails_comment_ok(cmd, **kwargs):  # type: ignore[no-untyped-def]
            if cmd[:3] == ["gh", "issue", "reopen"]:
                raise subprocess.CalledProcessError(1, cmd, stderr="HTTP 403 forbidden reopen")
            return fake_gh(cmd, **kwargs)

        with tempfile.TemporaryDirectory() as td:
            cache_path = Path(td) / "issue_cache.json"
            # Also confirm corrupt pre-existing cache degrades gracefully without crashing.
            cache_path.write_text("{corrupt-cache", encoding="utf-8")
            with mock.patch.object(sync_mod, "check_gh_installed", return_value=True), mock.patch.object(
                sync_mod.subprocess, "run", side_effect=_reopen_fails_comment_ok
            ):
                issue_num = sync_mod.create_or_update_issue(
                    "saverchenkov/EvoMu", bundle, occurrences=1, cache_file=cache_path
                )
            self.assertEqual(issue_num, 701)
            self.assertEqual(len(fake_gh.comments), 1)
            cache_data = json.loads(cache_path.read_text(encoding="utf-8"))
            cached = cache_data["repos"]["saverchenkov/EvoMu"][sync_mod._issue_cache_key(eff_h)]
            self.assertEqual(cached["state"], "CLOSED")

        # 4. Both `gh issue reopen` and `gh issue comment` failing returns None cleanly.
        def _reopen_and_comment_fail(cmd, **kwargs):  # type: ignore[no-untyped-def]
            if cmd[:3] == ["gh", "issue", "reopen"]:
                raise subprocess.CalledProcessError(1, cmd, stderr="reopen error")
            if cmd[:3] == ["gh", "issue", "comment"]:
                raise subprocess.CalledProcessError(1, cmd, stderr="comment error")
            return fake_gh(cmd, **kwargs)

        with mock.patch.object(sync_mod, "check_gh_installed", return_value=True), mock.patch.object(
            sync_mod.subprocess, "run", side_effect=_reopen_and_comment_fail
        ):
            self.assertIsNone(
                sync_mod.create_or_update_issue("saverchenkov/EvoMu", bundle, occurrences=1)
            )

        # 5. Best-effort `gh label create` OSError never blocks issue creation.
        fresh_gh = FakeGitHubCLI()

        def _label_oserror_create_ok(cmd, **kwargs):  # type: ignore[no-untyped-def]
            if cmd[:3] == ["gh", "label", "create"]:
                raise OSError("gh label network hiccup")
            return fresh_gh(cmd, **kwargs)

        with mock.patch.object(sync_mod, "check_gh_installed", return_value=True), mock.patch.object(
            sync_mod.subprocess, "run", side_effect=_label_oserror_create_ok
        ):
            created_num = sync_mod.create_or_update_issue("saverchenkov/EvoMu", bundle, occurrences=1)
        self.assertEqual(created_num, 101)
        self.assertEqual(len(fresh_gh.created_issues), 1)

    def test_proc10_cross_channel_and_rpc_normalized_signature_dedup_and_search_lag(self) -> None:
        # Channel 1 ([Client Crash]) + two Channel 2 ([Bug Report][macho] & [quasar-macho]) variants
        # for the same `beyonce.CmdStargateJump` GateClosed error (#1412/#1413/#1426/#1427 style).
        ch1_gate_closed = _make_crash_bundle(
            stack_hash=-1413001,
            trace=(
                "Traceback (most recent call last):\n"
                '  File "eve/client/script/parklife/states.py", line 112, in JumpGate\n'
                "UserError: User error, msg=CustomInfo, dict={'info': (101, 'UI/GateIcons/GateClosed')}\n"
            ),
            flight_recorder=[
                {
                    "kind": "macho",
                    "service": "beyonce",
                    "method": "CmdStargateJump",
                    "status": "ERR(UserError(CustomInfo))",
                }
            ],
            extra={"server_request_count": 42},
        )
        ch2_jump_action = _make_crash_bundle(
            stack_hash=8589232799888905572,
            trace="",
            flight_recorder=[
                {
                    "kind": "macho",
                    "service": "beyonce",
                    "method": "CmdStargateJump",
                    "status": "ERR",
                    "error": "UserError('CustomInfo', {'info': (101, u'UI/GateIcons/GateClosed')})",
                }
            ],
            extra={
                "report_source": "f12_manual",
                "stack_key": "playtester:quasar-macho:protocol_error",
                "server_request_count": 113,
                "manual_report": {
                    "category_id": "quasar-macho",
                    "category_name": "protocol_error",
                    "title": "Protocol/Quasar error on jump_gate (beyonce.CmdStargateJump): UserError('CustomInfo', {'info': (101, u'UI/GateIcons/GateClosed')})",
                },
            },
        )
        ch2_click_action = _make_crash_bundle(
            stack_hash=-999111222333,
            trace="",
            flight_recorder=[
                {
                    "kind": "macho",
                    "service": "beyonce",
                    "method": "CmdStargateJump",
                    "status": "ERR",
                    "error": "UserError('CustomInfo', {'info': (101, 'UI/GateIcons/GateClosed')})",
                }
            ],
            extra={
                "report_source": "f12_manual",
                "stack_key": "playtester:macho:protocol_error",
                "server_request_count": 120,
                "manual_report": {
                    "category_id": "macho",
                    "category_name": "protocol_error",
                    "title": "MachoNet error on click_widget (beyonce.CmdStargateJump): UserError('CustomInfo', {'info': (101, 'UI/GateIcons/GateClosed')})",
                },
            },
        )

        h_ch1 = sync_mod._effective_bundle_hash(ch1_gate_closed)
        h_ch2_a = sync_mod._effective_bundle_hash(ch2_jump_action)
        h_ch2_b = sync_mod._effective_bundle_hash(ch2_click_action)
        self.assertEqual(h_ch1, h_ch2_a)
        self.assertEqual(h_ch2_a, h_ch2_b)

        # Service + method + exception class MUST separate unrelated RPC failures.
        diff_svc = _make_crash_bundle(
            stack_hash=8589232799888905572,
            trace="",
            flight_recorder=[
                {
                    "kind": "macho",
                    "service": "dogmaIM",
                    "method": "CmdStargateJump",
                    "status": "ERR",
                    "error": "UserError('CustomInfo', {'info': (101, 'UI/GateIcons/GateClosed')})",
                }
            ],
            extra={"report_source": "f12_manual", "manual_report": {"category_id": "macho", "title": "other svc"}},
        )
        diff_method = _make_crash_bundle(
            stack_hash=8589232799888905572,
            trace="",
            flight_recorder=[
                {
                    "kind": "macho",
                    "service": "beyonce",
                    "method": "CmdWarpToStuff",
                    "status": "ERR",
                    "error": "UserError('CustomInfo', {'info': (101, 'UI/GateIcons/GateClosed')})",
                }
            ],
            extra={"report_source": "f12_manual", "manual_report": {"category_id": "macho", "title": "other meth"}},
        )
        diff_exc_cls = _make_crash_bundle(
            stack_hash=8589232799888905572,
            trace="",
            flight_recorder=[
                {
                    "kind": "macho",
                    "service": "beyonce",
                    "method": "CmdStargateJump",
                    "status": "ERR",
                    "error": "RuntimeError: gate closed",
                }
            ],
            extra={"report_source": "f12_manual", "manual_report": {"category_id": "macho", "title": "other exc"}},
        )
        self.assertEqual(len({h_ch1, sync_mod._effective_bundle_hash(diff_svc), sync_mod._effective_bundle_hash(diff_method), sync_mod._effective_bundle_hash(diff_exc_cls)}), 4)

        # Cross-channel dedup under total GitHub Search lag (arriving in separate runs, both orders).
        class _AlwaysLaggingGH(FakeGitHubCLI):
            def __call__(self, cmd, **kwargs):  # type: ignore[no-untyped-def]
                if cmd[:3] == ["gh", "issue", "list"]:
                    return subprocess.CompletedProcess(cmd, 0, stdout="[]", stderr="")
                return super().__call__(cmd, **kwargs)

        for order in (
            (ch1_gate_closed, ch2_jump_action, ch2_click_action),
            (ch2_jump_action, ch1_gate_closed, ch2_click_action),
        ):
            lag_gh = _AlwaysLaggingGH()
            with tempfile.TemporaryDirectory() as td:
                root = Path(td)
                qdir = root / "queue"
                udir = root / "uploaded"
                qdir.mkdir(parents=True)
                for idx, b in enumerate(order):
                    (qdir / f"bundle_{idx}.json").write_text(json.dumps(b), encoding="utf-8")
                    with mock.patch.object(sync_mod, "check_gh_installed", return_value=True), mock.patch.object(
                        sync_mod.subprocess, "run", side_effect=lag_gh
                    ):
                        rc = sync_mod.main(
                            ["--queue-dir", str(qdir), "--uploaded-dir", str(udir), "--comment-cooldown-sec", "0"]
                        )
                    self.assertEqual(rc, 0)
            self.assertEqual(len(lag_gh.created_issues), 1)
            self.assertEqual(len(lag_gh.comments), 2)

        # Channel 1 ([Client Crash]) + Channel 2 ([Bug Report][Gameplay] non-client-python) with same Python traceback collapse.
        tb_gameplay = (
            "Traceback (most recent call last):\n"
            '  File "eve/client/script/ui/shared/inventory/invWindow.py", line 410, in Refresh\n'
            "AttributeError: 'NoneType' object has no attribute 'GetItems'\n"
        )
        ch1_inv = _make_crash_bundle(
            stack_hash=-33001,
            trace=tb_gameplay,
            flight_recorder=[{"service": "invbroker", "method": "List", "status": "OK"}],
        )
        ch2_gameplay_tb = _make_crash_bundle(
            stack_hash=-33999,
            trace=tb_gameplay,
            flight_recorder=[{"service": "invbroker", "method": "List", "status": "OK"}],
            extra={
                "report_source": "f12_manual",
                "manual_report": {
                    "category_id": "Gameplay",
                    "category_name": "Gameplay",
                    "title": "Inventory refresh threw AttributeError",
                },
            },
        )
        self.assertEqual(sync_mod._effective_bundle_hash(ch1_inv), sync_mod._effective_bundle_hash(ch2_gameplay_tb))

        # Manual reports with stack_hash=0 and different titles must NOT collide on 0.
        m_zero_a = {
            "report_source": "f12_manual",
            "stack_hash": 0,
            "trace": "",
            "manual_report": {"category_id": "UI", "title": "Overview column misaligned"},
        }
        m_zero_b = {
            "report_source": "f12_manual",
            "stack_hash": 0,
            "trace": "",
            "manual_report": {"category_id": "UI", "title": "Neocom icon missing"},
        }
        self.assertNotEqual(sync_mod._effective_bundle_hash(m_zero_a), sync_mod._effective_bundle_hash(m_zero_b))

    def test_proc10_closed_issue_compatibility_blocks_collisions_and_allows_real_recurrence(self) -> None:
        # 1. Closed unrelated [Environment] issue (#1369) sharing raw/colliding hash with real crash (#1439)
        #    MUST NOT be reopened or appended to; a fresh issue must be filed instead.
        shared_raw_hash = 1448116342
        autopilot_bundle = _make_crash_bundle(
            stack_hash=shared_raw_hash,
            trace=(
                'Traceback (most recent call last):\n'
                '  File "eve/client/script/parklife/autopilot.py", line 559, in AP_ApproachDestID\n'
                "UserError: User error, msg=ShipAlreadyInWarp\n"
            ),
            session={"solar_system_id": 30002801},
            flight_recorder=[{"service": "beyonce", "method": "CmdWarpToStuff", "status": "OK"}],
        )
        closed_env_1369 = {
            "number": 1369,
            "title": "[Environment] Zero server requests reached server",
            "labels": ["bug", "environment"],
            "body": f"**Signature Hash:** `0x{shared_raw_hash & 0xFFFFFFFFFFFFFFFF:016x}` (or `{shared_raw_hash}`)\n",
            "state": "CLOSED",
            "url": "https://github.com/saverchenkov/EvoMu/issues/1369",
        }
        self.assertFalse(sync_mod.is_closed_issue_compatible(autopilot_bundle, closed_env_1369))

        # 2. Closed unrelated KeyError crash (#1314) sharing raw hash with different KeyError/ValueError MUST NOT collide.
        closed_keyerr_1314 = {
            "number": 1314,
            "title": "[Client Crash] KeyError: 'orders'",
            "labels": ["bug", "client-crash"],
            "body": (
                f"**Signature Hash:** `0x{shared_raw_hash & 0xFFFFFFFFFFFFFFFF:016x}` (or `{shared_raw_hash}`)\n\n"
                "### 🐍 Client Python Traceback\n```python\n"
                'File "eve/client/script/ui/shared/market/marketbase.py", line 3725, in RefreshOrders\n'
                "KeyError: 'orders'\n```\n"
            ),
            "state": "CLOSED",
            "url": "https://github.com/saverchenkov/EvoMu/issues/1314",
        }
        other_keyerr_bundle = _make_crash_bundle(
            stack_hash=shared_raw_hash,
            trace=(
                'Traceback (most recent call last):\n'
                '  File "packages/fitting/ui/fittingSlotController.py", line 91, in FitModule\n'
                "KeyError: 'shipID'\n"
            ),
            flight_recorder=[{"service": "dogmaIM", "method": "GetInfo", "status": "OK"}],
        )
        self.assertFalse(sync_mod.is_closed_issue_compatible(other_keyerr_bundle, closed_keyerr_1314))

        # 3. Empty title & empty body on CLOSED issue fails closed (cannot verify match).
        self.assertFalse(
            sync_mod.is_closed_issue_compatible(other_keyerr_bundle, {"number": 555, "title": "", "body": "", "state": "CLOSED"})
        )

        # End-to-end: colliding CLOSED issues #1369 and #1314 must NOT be reopened or commented on.
        fake_gh = FakeGitHubCLI()
        fake_gh.created_issues.extend([dict(closed_env_1369), dict(closed_keyerr_1314)])
        with mock.patch.object(sync_mod, "check_gh_installed", return_value=True), mock.patch.object(
            sync_mod.subprocess, "run", side_effect=fake_gh
        ):
            new_num = sync_mod.create_or_update_issue("saverchenkov/EvoMu", autopilot_bundle, occurrences=1)
        self.assertEqual(new_num, 101)
        self.assertEqual(fake_gh.reopened, [])
        self.assertEqual(fake_gh.comments, [])
        self.assertEqual(len(fake_gh.created_issues), 3)

        # 4. Closed RPC issue MUST reject different service/method or non-RPC KeyError crash,
        #    while accepting genuine cross-channel recurrence of the SAME service+method+UserError.
        closed_gate_issue = {
            "number": 1413,
            "title": "[Bug Report][macho] MachoNet error on jump_gate (beyonce.CmdStargateJump): UserError('CustomInfo', {'info': (101, u'UI/GateIcons/GateClosed')})",
            "labels": ["bug", "player-reported"],
            "body": "**Signature Hash:** `0x0000000000001413` (or `5139`)\n",
            "state": "CLOSED",
            "url": "https://github.com/saverchenkov/EvoMu/issues/1413",
        }
        different_rpc_bundle = _make_crash_bundle(
            stack_hash=5139,
            trace="",
            flight_recorder=[
                {"kind": "macho", "service": "dogmaIM", "method": "Fit", "status": "ERR", "error": "UserError('ModuleFitFailed')"}
            ],
            extra={"report_source": "f12_manual", "manual_report": {"category_id": "macho", "title": "MachoNet error (dogmaIM.Fit)"}},
        )
        keyerr_on_gate_bundle = _make_crash_bundle(
            stack_hash=5139,
            trace='Traceback (most recent call last):\n  File "nav.py", line 10, in Go\nKeyError: "gateID"\n',
            flight_recorder=[
                {"kind": "macho", "service": "beyonce", "method": "CmdStargateJump", "status": "ERR", "error": "UserError('CustomInfo', {'info': (101, 'UI/GateIcons/GateClosed')})"}
            ],
        )
        same_gate_ch1_bundle = _make_crash_bundle(
            stack_hash=5139,
            trace=(
                'Traceback (most recent call last):\n'
                '  File "nav.py", line 10, in Go\n'
                "UserError: User error, msg=CustomInfo, dict={'info': (101, 'UI/GateIcons/GateClosed')}\n"
            ),
            flight_recorder=[
                {"kind": "macho", "service": "beyonce", "method": "CmdStargateJump", "status": "ERR", "error": "UserError('CustomInfo', {'info': (101, 'UI/GateIcons/GateClosed')})"}
            ],
        )
        self.assertFalse(sync_mod.is_closed_issue_compatible(different_rpc_bundle, closed_gate_issue))
        self.assertFalse(sync_mod.is_closed_issue_compatible(keyerr_on_gate_bundle, closed_gate_issue))
        self.assertTrue(sync_mod.is_closed_issue_compatible(same_gate_ch1_bundle, closed_gate_issue))

        # Genuine recurrence on closed #1413 via Channel 1 reopens #1413 and posts occurrence comment.
        reopen_gh = FakeGitHubCLI()
        reopen_gh.created_issues.append(dict(closed_gate_issue))
        with mock.patch.object(sync_mod, "check_gh_installed", return_value=True), mock.patch.object(
            sync_mod.subprocess, "run", side_effect=reopen_gh
        ):
            reopened_num = sync_mod.create_or_update_issue("saverchenkov/EvoMu", same_gate_ch1_bundle, occurrences=1)
        self.assertEqual(reopened_num, 1413)
        self.assertEqual(reopen_gh.reopened, [1413])
        self.assertEqual(len(reopen_gh.comments), 1)

        # 5. Mixed CLOSED collision + matching OPEN issue -> skips CLOSED collision and comments on OPEN issue.
        mixed_gh = FakeGitHubCLI()
        eff_auto = sync_mod._effective_bundle_hash(autopilot_bundle)
        mixed_gh.created_issues.append(dict(closed_env_1369))
        mixed_gh.created_issues.append(
            {
                "number": 1550,
                "title": "[Client Crash] UserError: User error, msg=ShipAlreadyInWarp",
                "labels": ["bug", "client-crash"],
                "body": f"**Signature Hash:** `0x{eff_auto & 0xFFFFFFFFFFFFFFFF:016x}` (or `{eff_auto}`)\n",
                "state": "OPEN",
                "url": "https://github.com/saverchenkov/EvoMu/issues/1550",
            }
        )
        with mock.patch.object(sync_mod, "check_gh_installed", return_value=True), mock.patch.object(
            sync_mod.subprocess, "run", side_effect=mixed_gh
        ):
            matched_open = sync_mod.create_or_update_issue("saverchenkov/EvoMu", autopilot_bundle, occurrences=1)
        self.assertEqual(matched_open, 1550)
        self.assertEqual(mixed_gh.reopened, [])
        self.assertEqual(len(mixed_gh.comments), 1)
        self.assertEqual(mixed_gh.comments[0]["number"], 1550)

    def test_bf01_non_user_error_rpc_hash_identical_across_status_error_and_serialized_flight_calls(self) -> None:
        harness_dir = TOOLS_DIR / "client-harness"
        if str(harness_dir) not in sys.path:
            sys.path.insert(0, str(harness_dir))
        import playtester as pt_mod  # noqa: E402

        zero_gw_hash = sync_mod._fnv1a_i64("env:zero_gateway_requests")
        for exc_text in (
            "RuntimeError: gate closed",
            "ServerException: ServerException(status_code=500, status_message=invalid character)",
            "ServerException(status_code=500, status_message=invalid character)",
        ):
            call_status_only = {
                "kind": "macho",
                "service": "beyonce",
                "method": "CmdStargateJump",
                "status": f"ERR({exc_text})",
            }
            call_err_plus_status = {
                "kind": "macho",
                "service": "beyonce",
                "method": "CmdStargateJump",
                "status": "ERR",
                "error": exc_text,
            }
            call_err_plus_result = {
                "kind": "macho",
                "service": "beyonce",
                "method": "CmdStargateJump",
                "status": "ERR",
                "error": exc_text,
                "result": "None",
            }
            call_serialized = pt_mod.PlaytesterBugOracle._serialize_flight_call(
                {
                    "kind": "macho",
                    "service": "beyonce",
                    "method": "CmdStargateJump",
                    "status": "ERR",
                    "error": exc_text,
                    "duration_ms": 12.5,
                }
            )
            call_json_summary = {
                "report_source": "f12_manual",
                "stack_hash": -777001,
                "trace": "",
                "summary": json.dumps(call_serialized),
                "gateway_request_count": 1,
                "manual_report": {"category_id": "macho", "title": f"MachoNet error (beyonce.CmdStargateJump): {exc_text}"},
                "flight_recorder": [],
                "session": {"character_id": 2100000001},
            }

            hashes = []
            for idx, call in enumerate((call_status_only, call_err_plus_status, call_err_plus_result, call_serialized)):
                b = _make_crash_bundle(
                    stack_hash=-(60000 + idx),
                    trace="",
                    flight_recorder=[call],
                    extra={
                        "report_source": "f12_manual",
                        "gateway_request_count": 1,
                        "manual_report": {
                            "category_id": "macho",
                            "category_name": "protocol_error",
                            "title": f"MachoNet error on action_{idx} (beyonce.CmdStargateJump): {exc_text}",
                        },
                    },
                )
                self.assertIsNone(sync_mod.classify_environment_fault(b))
                h = sync_mod._effective_bundle_hash(b)
                self.assertNotEqual(h, zero_gw_hash)
                hashes.append(h)
            self.assertIsNone(sync_mod.classify_environment_fault(call_json_summary))
            h_json = sync_mod._effective_bundle_hash(call_json_summary)
            self.assertNotEqual(h_json, zero_gw_hash)
            hashes.append(h_json)
            self.assertEqual(
                len(set(hashes)),
                1,
                f"Expected identical hash across all representations for {exc_text!r}, got {hashes}",
            )

        # Verify `ServerException: ServerException(...)` and bare `ServerException(...)` normalize identically
        # without short-circuiting to `env:zero_gateway_requests`, while a different `status_message` differs.
        b_wrapped = _make_crash_bundle(
            stack_hash=-61001,
            trace="",
            flight_recorder=[
                {
                    "service": "quasar",
                    "method": "GetBalance",
                    "status": "ERR(ServerException: ServerException(status_code=500, status_message=invalid character))",
                }
            ],
            extra={
                "report_source": "f12_manual",
                "gateway_request_count": 1,
                "manual_report": {"category_id": "quasar", "title": "err"},
            },
        )
        b_bare = _make_crash_bundle(
            stack_hash=-61002,
            trace="",
            flight_recorder=[
                {
                    "service": "quasar",
                    "method": "GetBalance",
                    "status": "ERR",
                    "error": "ServerException(status_code=500, status_message=invalid character)",
                }
            ],
            extra={
                "report_source": "f12_manual",
                "gateway_request_count": 1,
                "manual_report": {"category_id": "quasar", "title": "err"},
            },
        )
        b_different_msg = _make_crash_bundle(
            stack_hash=-61003,
            trace="",
            flight_recorder=[
                {
                    "service": "quasar",
                    "method": "GetBalance",
                    "status": "ERR",
                    "error": "ServerException(status_code=500, status_message=insufficient funds)",
                }
            ],
            extra={
                "report_source": "f12_manual",
                "gateway_request_count": 1,
                "manual_report": {"category_id": "quasar", "title": "err"},
            },
        )
        for b_srv in (b_wrapped, b_bare, b_different_msg):
            self.assertIsNone(sync_mod.classify_environment_fault(b_srv))
        h_wrapped = sync_mod._effective_bundle_hash(b_wrapped)
        h_bare = sync_mod._effective_bundle_hash(b_bare)
        h_diff = sync_mod._effective_bundle_hash(b_different_msg)
        self.assertNotEqual(h_wrapped, zero_gw_hash)
        self.assertEqual(h_wrapped, h_bare)
        self.assertNotEqual(h_wrapped, h_diff)

    def test_bf02_unrelated_trailing_rpc_failures_do_not_hijack_or_split_tracebacks_and_legacy_hash_kept(self) -> None:
        # 1. ServerException / TimeoutException following an unrelated earlier ERR(UNAVAILABLE) must NOT
        #    merge onto UNAVAILABLE or collide with each other.
        unavail_call = {"kind": "quasar", "service": "publicGatewaySvc", "method": "Ping", "status": "ERR(UNAVAILABLE)"}
        srv_exc_tb = (
            "Traceback (most recent call last):\n"
            '  File "packages/vgs/store.py", line 44, in Fetch\n'
            "ServerException: status_code=500, status_message=store failed\n"
        )
        timeout_tb = (
            "Traceback (most recent call last):\n"
            '  File "packages/vgs/store.py", line 44, in Fetch\n'
            "TimeoutException: request timed out\n"
        )
        b_srv_with_unavail = _make_crash_bundle(
            stack_hash=-62001,
            trace=srv_exc_tb,
            flight_recorder=[unavail_call],
            extra={"gateway_request_count": 3},
        )
        b_srv_clean = _make_crash_bundle(
            stack_hash=-62002,
            trace=srv_exc_tb,
            flight_recorder=[{"service": "publicGatewaySvc", "method": "Ping", "status": "OK"}],
            extra={"gateway_request_count": 3},
        )
        b_timeout_with_unavail = _make_crash_bundle(
            stack_hash=-62003,
            trace=timeout_tb,
            flight_recorder=[unavail_call],
            extra={"gateway_request_count": 3},
        )
        self.assertEqual(sync_mod._effective_bundle_hash(b_srv_with_unavail), sync_mod._effective_bundle_hash(b_srv_clean))
        self.assertNotEqual(
            sync_mod._effective_bundle_hash(b_srv_with_unavail),
            sync_mod._effective_bundle_hash(b_timeout_with_unavail),
        )

        # 2. Empty-detail UNAVAILABLE / INTERNAL must NEVER claim a UserError traceback.
        ue_tb = (
            "Traceback (most recent call last):\n"
            '  File "eve/client/script/parklife/autopilot.py", line 559, in AP_ApproachDestID\n'
            "UserError: User error, msg=ShipAlreadyInWarp\n"
        )
        b_ue_clean = _make_crash_bundle(
            stack_hash=-62010,
            trace=ue_tb,
            flight_recorder=[{"service": "beyonce", "method": "CmdWarpToStuff", "status": "OK"}],
        )
        for status_code in ("ERR(UNAVAILABLE)", "ERR(INTERNAL)"):
            b_ue_unrelated = _make_crash_bundle(
                stack_hash=-62011,
                trace=ue_tb,
                flight_recorder=[{"service": "marketProxy", "method": "GetOrders", "status": status_code}],
            )
            self.assertEqual(
                sync_mod._effective_bundle_hash(b_ue_unrelated),
                sync_mod._effective_bundle_hash(b_ue_clean),
                f"{status_code} must not claim UserError traceback",
            )

        # 3. Pure-client non-RPC exceptions (AttributeError / KeyError) stay stable on
        #    `client-python-exc:{exc_class}:{location}:{norm_msg}` even when unrelated failing RPCs sit in ring buffer.
        for tb in (
            'Traceback (most recent call last):\n  File "ui/overview.py", line 88, in Draw\nAttributeError: \'NoneType\' object has no attribute \'width\'\n',
            'Traceback (most recent call last):\n  File "ui/fitting.py", line 51, in Reload\nKeyError: \'slotID\'\n',
        ):
            b_ok = _make_crash_bundle(
                stack_hash=-62020,
                trace=tb,
                flight_recorder=[{"service": "ship", "method": "GetInfo", "status": "OK"}],
            )
            b_trailing_err = _make_crash_bundle(
                stack_hash=-62021,
                trace=tb,
                flight_recorder=[
                    {"service": "beyonce", "method": "CmdStargateJump", "status": "ERR", "error": "UserError('GateClosed')"}
                ],
            )
            self.assertEqual(sync_mod._effective_bundle_hash(b_ok), sync_mod._effective_bundle_hash(b_trailing_err))

        # 4. When a traceback DOES bind to `rpc-exc:...`, `_legacy_client_stack_hashes` includes the prior
        #    canonical `client-python-exc:{exc_class}:{location}:{norm_msg}` hash for seamless dedup.
        b_rpc_ue = _make_crash_bundle(
            stack_hash=-62030,
            trace=(
                "Traceback (most recent call last):\n"
                '  File "packages/fitting/ui/fittingSlotController.py", line 91, in FitModule\n'
                "UserError: User error, msg=ModuleFitFailed, dict={'reason': 'Low CPU'}\n"
            ),
            flight_recorder=[
                {"service": "dogmaIM", "method": "Fit", "status": "ERR", "error": "UserError('ModuleFitFailed')"}
            ],
        )
        eff_rpc = sync_mod._effective_bundle_hash(b_rpc_ue)
        prior_canonical = sync_mod._fnv1a_i64(
            "client-python-exc:UserError:fittingSlotController.py:91 in FitModule:"
            "User error, msg=ModuleFitFailed, dict={'reason': 'Low CPU'}"
        )
        self.assertNotEqual(eff_rpc, prior_canonical)
        self.assertIn(prior_canonical, sync_mod._legacy_client_stack_hashes(b_rpc_ue, effective_hash=eff_rpc))

    def test_bf03_is_closed_issue_compatible_blocks_all_four_bypasses(self) -> None:
        # Bypass 1: No `[:48]`/`[:40]` prefix truncation colliding distinct NoneType AttributeErrors
        # or CustomInfo UserErrors (including cached CLOSED issues where body == ""), and strict `:` UserError key checks.
        attr_foo = _make_crash_bundle(
            stack_hash=-63001,
            trace=(
                "Traceback (most recent call last):\n"
                '  File "eve/client/script/ui/a.py", line 10, in RenderA\n'
                "AttributeError: 'NoneType' object has no attribute 'foo_alpha_prop'\n"
            ),
            flight_recorder=[{"service": "charMgr", "method": "GetInfo", "status": "OK"}],
        )
        closed_attr_bar_cached = {
            "number": 2001,
            "title": "[Client Crash] AttributeError: 'NoneType' object has no attribute 'bar_beta_prop'",
            "body": "",
            "state": "CLOSED",
        }
        self.assertFalse(sync_mod.is_closed_issue_compatible(attr_foo, closed_attr_bar_cached))

        ci_alpha = _make_crash_bundle(
            stack_hash=-63002,
            trace=(
                "Traceback (most recent call last):\n"
                '  File "eve/client/script/ui/a.py", line 10, in Go\n'
                "UserError: User error, msg=CustomInfo, dict={'info': 'AlphaReason'}\n"
            ),
            flight_recorder=[{"service": "charMgr", "method": "GetInfo", "status": "OK"}],
        )
        closed_ci_beta = {
            "number": 2002,
            "title": "[Client Crash] UserError: User error, msg=CustomInfo, dict={'info': 'BetaReason'}",
            "body": "",
            "state": "CLOSED",
        }
        self.assertFalse(sync_mod.is_closed_issue_compatible(ci_alpha, closed_ci_beta))

        ue_foo = _make_crash_bundle(
            stack_hash=-63003,
            trace='Traceback (most recent call last):\n  File "a.py", line 1, in f\nUserError: User error, msg=Foo\n',
            flight_recorder=[{"service": "ship", "method": "Board", "status": "ERR", "error": "UserError('Foo')"}],
        )
        closed_ue_foobar = {
            "number": 2003,
            "title": "[Bug Report][macho] MachoNet error on click (ship.Board): UserError('FooBar')",
            "body": "",
            "state": "CLOSED",
        }
        closed_ue_other = {
            "number": 2004,
            "title": "[Client Crash] UserError: User error, msg=Other",
            "body": "",
            "state": "CLOSED",
        }
        self.assertFalse(sync_mod.is_closed_issue_compatible(ue_foo, closed_ue_foobar))
        self.assertFalse(sync_mod.is_closed_issue_compatible(ue_foo, closed_ue_other))
        # Genuine identical UserError still matches.
        closed_ue_foo_same = {
            "number": 2005,
            "title": "[Bug Report][macho] MachoNet error on click (ship.Board): UserError('Foo')",
            "body": "",
            "state": "CLOSED",
        }
        self.assertTrue(sync_mod.is_closed_issue_compatible(ue_foo, closed_ue_foo_same))

        # Bypass 2: OK background Flight Recorder row + prose substring (`**Ship Hull:**` + `board`) + bare `"error"` in title
        # must NEVER match a failing RPC bundle.
        failing_ship_board = _make_crash_bundle(
            stack_hash=-63010,
            trace="",
            flight_recorder=[{"service": "ship", "method": "Board", "status": "ERR"}],
            extra={
                "report_source": "f12_manual",
                "stack_key": "playtester:eve-server:server_error",
                "manual_report": {
                    "category_id": "eve-server",
                    "category_name": "server_error",
                    "title": "Server ERROR on click_widget (ship.Board)",
                },
            },
        )
        closed_with_ok_ship_board = {
            "number": 2010,
            "title": "[Client Crash] KeyError: 'unrelated error in hangar'",
            "body": (
                "**Location:** Docked | **Ship Hull:** `Rifter`\n"
                "Player tried to board another view.\n"
                "| `-120ms` | `ship` | `Board` | `()` | `OK` | `1.00ms` |\n"
            ),
            "state": "CLOSED",
        }
        self.assertFalse(sync_mod.is_closed_issue_compatible(failing_ship_board, closed_with_ok_ship_board))

        # A closed issue with an actual FAILING `ship.Board` Flight Recorder row AND matching RPC error DOES match.
        closed_with_failing_ship_board = {
            "number": 2011,
            "title": "[Bug Report][eve-server] Server ERROR on open_hangar (ship.Board)",
            "body": "| `-120ms` | `ship` | `Board` | `()` | `ERR(ServerError)` | `4.20ms` |\n",
            "state": "CLOSED",
        }
        self.assertTrue(sync_mod.is_closed_issue_compatible(failing_ship_board, closed_with_failing_ship_board))

        # Bypass 3: Frameless `body_tb` (missing `file_stem`) must compare normalized `msg`, NOT return True blindly.
        frameless_a = _make_crash_bundle(
            stack_hash=-63020,
            trace="Traceback (most recent call last):\nRuntimeError: alpha subsystem failed\n",
            flight_recorder=[{"service": "charMgr", "method": "GetInfo", "status": "OK"}],
        )
        closed_frameless_b = {
            "number": 2020,
            "title": "[Client Crash] RuntimeError: beta subsystem failed",
            "body": "### 🐍 Client Python Traceback\n```python\nTraceback (most recent call last):\nRuntimeError: beta subsystem failed\n```\n",
            "state": "CLOSED",
        }
        closed_frameless_a = {
            "number": 2021,
            "title": "[Client Crash] RuntimeError: alpha subsystem failed",
            "body": "### 🐍 Client Python Traceback\n```python\nTraceback (most recent call last):\nRuntimeError: alpha subsystem failed\n```\n",
            "state": "CLOSED",
        }
        self.assertFalse(sync_mod.is_closed_issue_compatible(frameless_a, closed_frameless_b))
        self.assertTrue(sync_mod.is_closed_issue_compatible(frameless_a, closed_frameless_a))

        # Bypass 4: `build_mismatch` must ALWAYS validate `client_build`/`server_build` even when body contains `` `build_mismatch` ``.
        bm_new = _make_crash_bundle(
            stack_hash=-63030,
            trace='Traceback (most recent call last):\n  File "login.py", line 1, in Go\nRuntimeError: mismatch\n',
            extra={
                "handshake": {"client_build": 3698400, "server_build": 3700000},
                "server_request_count": 0,
            },
        )
        closed_bm_old_builds = {
            "number": 2030,
            "title": "[Environment] Client/server build mismatch (client=3600000, server=3698585)",
            "body": (
                "**Environment Fault:** `build_mismatch` (`env:build_mismatch:client=3600000:server=3698585`)\n"
                "**Handshake Client Build:** `3600000` | **Server Build:** `3698585`\n"
            ),
            "state": "CLOSED",
        }
        closed_bm_same_builds = {
            "number": 2031,
            "title": "[Environment] Client/server build mismatch (client=3698400, server=3700000)",
            "body": (
                "**Environment Fault:** `build_mismatch` (`env:build_mismatch:client=3698400:server=3700000`)\n"
                "**Handshake Client Build:** `3698400` | **Server Build:** `3700000`\n"
            ),
            "state": "CLOSED",
        }
        self.assertFalse(sync_mod.is_closed_issue_compatible(bm_new, closed_bm_old_builds))
        self.assertTrue(sync_mod.is_closed_issue_compatible(bm_new, closed_bm_same_builds))

    def test_r2_bf01_closed_issue_uses_matched_trace_exc_and_detail_over_raw_rpc_id(self) -> None:
        # 1. `ch1_gate_closed` (`ERR(UserError(CustomInfo))` + detailed GateClosed trace) matches `closed_gate_issue`.
        ch1_gate_closed = _make_crash_bundle(
            stack_hash=-64001,
            trace=(
                "Traceback (most recent call last):\n"
                '  File "eve/client/script/parklife/states.py", line 112, in JumpGate\n'
                "UserError: User error, msg=CustomInfo, dict={'info': (101, 'UI/GateIcons/GateClosed')}\n"
            ),
            flight_recorder=[
                {
                    "kind": "macho",
                    "service": "beyonce",
                    "method": "CmdStargateJump",
                    "status": "ERR(UserError(CustomInfo))",
                }
            ],
        )
        self.assertIsNone(sync_mod.classify_environment_fault(ch1_gate_closed))
        closed_gate_issue = {
            "number": 2101,
            "title": "[Bug Report][macho] MachoNet error on jump_gate (beyonce.CmdStargateJump): UserError('CustomInfo', {'info': (101, u'UI/GateIcons/GateClosed')})",
            "body": "",
            "state": "CLOSED",
        }
        self.assertTrue(sync_mod.is_closed_issue_compatible(ch1_gate_closed, closed_gate_issue))

        # 2. `CustomInfo:Alpha` trace + bare `ERR(UserError(CustomInfo))` must NOT match a closed bare `CustomInfo` issue.
        ci_alpha_rpc = _make_crash_bundle(
            stack_hash=-64002,
            trace=(
                "Traceback (most recent call last):\n"
                '  File "eve/client/script/parklife/states.py", line 112, in JumpGate\n'
                "UserError: User error, msg=CustomInfo, dict={'info': 'Alpha'}\n"
            ),
            flight_recorder=[
                {
                    "kind": "macho",
                    "service": "beyonce",
                    "method": "CmdStargateJump",
                    "status": "ERR(UserError(CustomInfo))",
                }
            ],
        )
        self.assertIsNone(sync_mod.classify_environment_fault(ci_alpha_rpc))
        closed_bare_ci = {
            "number": 2102,
            "title": "[Bug Report][macho] MachoNet error on jump_gate (beyonce.CmdStargateJump): UserError('CustomInfo')",
            "body": "",
            "state": "CLOSED",
        }
        self.assertFalse(sync_mod.is_closed_issue_compatible(ci_alpha_rpc, closed_bare_ci))

        # 3. Bare `ERR(ServerException)` + concrete `ServerException: boom alpha` trace rejects mismatched closed `boom beta`.
        bare_srv_exc_alpha = _make_crash_bundle(
            stack_hash=-64003,
            trace=(
                "Traceback (most recent call last):\n"
                '  File "packages/vgs/store.py", line 44, in Fetch\n'
                "ServerException: status_code=500, status_message=boom alpha\n"
            ),
            flight_recorder=[{"service": "quasar", "method": "GetBalance", "status": "ERR(ServerException)"}],
            extra={"gateway_request_count": 1},
        )
        self.assertIsNone(sync_mod.classify_environment_fault(bare_srv_exc_alpha))
        closed_srv_exc_beta = {
            "number": 2103,
            "title": "[Bug Report][quasar] Quasar error on open (quasar.GetBalance): ServerException: status_code=500, status_message=boom beta",
            "body": "",
            "state": "CLOSED",
        }
        closed_srv_exc_alpha = {
            "number": 2104,
            "title": "[Bug Report][quasar] Quasar error on open (quasar.GetBalance): ServerException: status_code=500, status_message=boom alpha",
            "body": "",
            "state": "CLOSED",
        }
        self.assertFalse(sync_mod.is_closed_issue_compatible(bare_srv_exc_alpha, closed_srv_exc_beta))
        self.assertTrue(sync_mod.is_closed_issue_compatible(bare_srv_exc_alpha, closed_srv_exc_alpha))

        # 4. Generic `ERR(ServerError)` + concrete `UserError: ModuleFitFailed` trace uses `UserError`/`modulefitfailed`,
        #    not generic `ServerError`.
        generic_srv_with_ue = _make_crash_bundle(
            stack_hash=-64004,
            trace=(
                "Traceback (most recent call last):\n"
                '  File "packages/fitting/ui/fittingSlotController.py", line 91, in FitModule\n'
                "UserError: User error, msg=ModuleFitFailed\n"
            ),
            flight_recorder=[{"service": "dogmaIM", "method": "Fit", "status": "ERR(ServerError)"}],
        )
        self.assertIsNone(sync_mod.classify_environment_fault(generic_srv_with_ue))
        closed_generic_srv = {
            "number": 2105,
            "title": "[Bug Report][eve-server] Server ERROR on click_widget (dogmaIM.Fit)",
            "body": "| `-10ms` | `dogmaIM` | `Fit` | `()` | `ERR(ServerError)` | `2.00ms` |\n",
            "state": "CLOSED",
        }
        closed_wrong_ue = {
            "number": 2106,
            "title": "[Bug Report][macho] MachoNet error on click_widget (dogmaIM.Fit): UserError('OtherError')",
            "body": "",
            "state": "CLOSED",
        }
        closed_right_ue = {
            "number": 2107,
            "title": "[Bug Report][macho] MachoNet error on click_widget (dogmaIM.Fit): UserError('ModuleFitFailed')",
            "body": "",
            "state": "CLOSED",
        }
        self.assertFalse(sync_mod.is_closed_issue_compatible(generic_srv_with_ue, closed_generic_srv))
        self.assertFalse(sync_mod.is_closed_issue_compatible(generic_srv_with_ue, closed_wrong_ue))
        self.assertTrue(sync_mod.is_closed_issue_compatible(generic_srv_with_ue, closed_right_ue))

    def test_r2_bf02_closed_issue_blocks_cross_exception_prose_and_supports_60_char_crash_title(self) -> None:
        # 1. Closed issue for a different concrete exception class (KeyError) whose body logs mention
        #    RuntimeError / INTERNAL / UNAVAILABLE must NEVER match.
        closed_keyerr_with_noisy_logs = {
            "number": 2201,
            "title": "[Bug Report][macho] MachoNet error on click (beyonce.CmdStargateJump): KeyError: 'gateID'",
            "body": (
                "| `-10ms` | `beyonce` | `CmdStargateJump` | `()` | `ERR(KeyError: 'gateID')` | `1.00ms` |\n"
                "Server log: WARN internal retry after service unavailable; RuntimeError logged in background worker.\n"
            ),
            "state": "CLOSED",
        }
        for err_val in ("RuntimeError: gate closed", "UNAVAILABLE", "INTERNAL"):
            b = _make_crash_bundle(
                stack_hash=-65001,
                trace="",
                flight_recorder=[
                    {"service": "beyonce", "method": "CmdStargateJump", "status": f"ERR({err_val})"}
                ],
                extra={
                    "report_source": "f12_manual",
                    "gateway_request_count": 1,
                    "manual_report": {
                        "category_id": "macho",
                        "title": f"MachoNet error (beyonce.CmdStargateJump): {err_val}",
                    },
                },
            )
            self.assertIsNone(sync_mod.classify_environment_fault(b))
            self.assertFalse(
                sync_mod.is_closed_issue_compatible(b, closed_keyerr_with_noisy_logs),
                f"Closed KeyError issue must not match incoming {err_val!r}",
            )

        # 2. Closed generic RPC issue whose body prose/logs casually contain INTERNAL / UNAVAILABLE / ABORTED / NOT_FOUND
        #    or RuntimeError must NOT match unless those appear in issue_title or a non-OK Flight Recorder status cell.
        closed_generic_with_prose = {
            "number": 2202,
            "title": "[Bug Report][eve-server] Server ERROR on click_widget (market.GetOrders)",
            "body": (
                "| `-10ms` | `market` | `GetOrders` | `()` | `ERR(ServerError)` | `5.00ms` |\n"
                "Logs: internal cache miss; upstream unavailable; scan aborted; item not found; RuntimeError ignored.\n"
            ),
            "state": "CLOSED",
        }
        for code_or_exc in ("INTERNAL", "UNAVAILABLE", "ABORTED", "NOT_FOUND", "RuntimeError: failed"):
            b = _make_crash_bundle(
                stack_hash=-65002,
                trace="",
                flight_recorder=[{"service": "market", "method": "GetOrders", "status": f"ERR({code_or_exc})"}],
                extra={
                    "report_source": "f12_manual",
                    "gateway_request_count": 1,
                    "manual_report": {
                        "category_id": "macho",
                        "title": f"MachoNet error (market.GetOrders): {code_or_exc}",
                    },
                },
            )
            self.assertIsNone(sync_mod.classify_environment_fault(b))
            self.assertFalse(
                sync_mod.is_closed_issue_compatible(b, closed_generic_with_prose),
                f"Prose log mention of {code_or_exc!r} must not match closed generic issue",
            )

        # Matching actual non-OK Flight Recorder status cell for UNAVAILABLE DOES match.
        closed_real_unavail = {
            "number": 2203,
            "title": "[Bug Report][eve-server] Server ERROR on click_widget (market.GetOrders)",
            "body": "| `-10ms` | `market` | `GetOrders` | `()` | `ERR(UNAVAILABLE)` | `5.00ms` |\n",
            "state": "CLOSED",
        }
        b_unavail = _make_crash_bundle(
            stack_hash=-65003,
            trace="",
            flight_recorder=[{"service": "market", "method": "GetOrders", "status": "ERR(UNAVAILABLE)"}],
            extra={
                "report_source": "f12_manual",
                "gateway_request_count": 1,
                "manual_report": {"category_id": "macho", "title": "MachoNet error (market.GetOrders): UNAVAILABLE"},
            },
        )
        self.assertIsNone(sync_mod.classify_environment_fault(b_unavail))
        self.assertTrue(sync_mod.is_closed_issue_compatible(b_unavail, closed_real_unavail))

        # 3. 60-char `[Client Crash]` title truncation in RPC detail comparison (matches section 3).
        long_msg_a = "status_code=500, status_message=extremely long failure detail alpha_one_two"
        long_msg_b = "status_code=500, status_message=completely different long failure detail"
        b_long_a = _make_crash_bundle(
            stack_hash=-65004,
            trace=(
                "Traceback (most recent call last):\n"
                '  File "packages/vgs/store.py", line 44, in Fetch\n'
                f"ServerException: {long_msg_a}\n"
            ),
            flight_recorder=[{"service": "quasar", "method": "GetBalance", "status": f"ERR(ServerException: {long_msg_a})"}],
            extra={"gateway_request_count": 1},
        )
        self.assertIsNone(sync_mod.classify_environment_fault(b_long_a))
        trunc_title_a, _ = sync_mod.build_issue_title_and_labels(b_long_a)
        closed_trunc_a = {
            "number": 2204,
            "title": trunc_title_a,
            "body": "| `-5ms` | `quasar` | `GetBalance` | `()` | `ERR(ServerException)` | `2.00ms` |\n",
            "state": "CLOSED",
        }
        closed_trunc_b = {
            "number": 2205,
            "title": f"[Client Crash] ServerException: {long_msg_b[:60]}",
            "body": "| `-5ms` | `quasar` | `GetBalance` | `()` | `ERR(ServerException)` | `2.00ms` |\n",
            "state": "CLOSED",
        }
        self.assertTrue(sync_mod.is_closed_issue_compatible(b_long_a, closed_trunc_a))
        self.assertFalse(sync_mod.is_closed_issue_compatible(b_long_a, closed_trunc_b))

    def test_r3_bf01_real_formatted_custom_info_closed_issues_full_and_title_only(self) -> None:
        # 1. Channel 1 (`[Client Crash]`) real `build_issue_title_and_labels` + `format_markdown_issue`
        #    with 60-char message truncation on `CustomInfo` GateClosed.
        ch1_gate = _make_crash_bundle(
            stack_hash=-66001,
            trace=(
                "Traceback (most recent call last):\n"
                '  File "eve/client/script/parklife/states.py", line 112, in JumpGate\n'
                "UserError: User error, msg=CustomInfo, dict={'info': (101, 'UI/GateIcons/GateClosed')}\n"
            ),
            flight_recorder=[
                {
                    "kind": "macho",
                    "service": "beyonce",
                    "method": "CmdStargateJump",
                    "status": "ERR(UserError(CustomInfo))",
                }
            ],
            extra={"server_request_count": 42, "gateway_request_count": 1},
        )
        ch1_other_same_60 = _make_crash_bundle(
            stack_hash=-66002,
            trace=(
                "Traceback (most recent call last):\n"
                '  File "eve/client/script/parklife/states.py", line 112, in JumpGate\n'
                "UserError: User error, msg=CustomInfo, dict={'info': (101, 'UI/GateIcons/GateOpen')}\n"
            ),
            flight_recorder=[
                {
                    "kind": "macho",
                    "service": "beyonce",
                    "method": "CmdStargateJump",
                    "status": "ERR(UserError(CustomInfo))",
                }
            ],
            extra={"server_request_count": 42, "gateway_request_count": 1},
        )
        ch1_other_diff = _make_crash_bundle(
            stack_hash=-66003,
            trace=(
                "Traceback (most recent call last):\n"
                '  File "eve/client/script/parklife/states.py", line 112, in JumpGate\n'
                "UserError: User error, msg=CustomInfo, dict={'info': (202, 'UI/Station/DockDenied')}\n"
            ),
            flight_recorder=[
                {
                    "kind": "macho",
                    "service": "beyonce",
                    "method": "CmdStargateJump",
                    "status": "ERR(UserError(CustomInfo))",
                }
            ],
            extra={"server_request_count": 42, "gateway_request_count": 1},
        )
        ch1_no_fr_gate = _make_crash_bundle(
            stack_hash=-66004,
            trace=ch1_gate["trace"],
            flight_recorder=[],
            extra={"server_request_count": 42, "gateway_request_count": 1},
        )
        ch1_no_fr_other = _make_crash_bundle(
            stack_hash=-66005,
            trace=ch1_other_diff["trace"],
            flight_recorder=[],
            extra={"server_request_count": 42, "gateway_request_count": 1},
        )
        for b in (ch1_gate, ch1_other_same_60, ch1_other_diff, ch1_no_fr_gate, ch1_no_fr_other):
            self.assertIsNone(sync_mod.classify_environment_fault(b))

        ch1_title, _ = sync_mod.build_issue_title_and_labels(ch1_gate)
        ch1_body = sync_mod.format_markdown_issue(ch1_gate)
        self.assertTrue(ch1_title.startswith("[Client Crash] UserError:"))
        closed_ch1_full = {"number": 2301, "title": ch1_title, "body": ch1_body, "state": "CLOSED"}
        closed_ch1_title_only = {"number": 2301, "title": ch1_title, "body": "", "state": "CLOSED"}

        self.assertTrue(sync_mod.is_closed_issue_compatible(ch1_gate, closed_ch1_full))
        self.assertFalse(sync_mod.is_closed_issue_compatible(ch1_other_same_60, closed_ch1_full))
        self.assertFalse(sync_mod.is_closed_issue_compatible(ch1_other_diff, closed_ch1_full))
        self.assertTrue(sync_mod.is_closed_issue_compatible(ch1_gate, closed_ch1_title_only))
        self.assertFalse(sync_mod.is_closed_issue_compatible(ch1_other_diff, closed_ch1_title_only))
        # Pure Section 3 path (no flight_recorder) with both full body and title-only cached issue.
        self.assertTrue(sync_mod.is_closed_issue_compatible(ch1_no_fr_gate, closed_ch1_full))
        self.assertFalse(sync_mod.is_closed_issue_compatible(ch1_no_fr_other, closed_ch1_full))
        self.assertTrue(sync_mod.is_closed_issue_compatible(ch1_no_fr_gate, closed_ch1_title_only))
        self.assertFalse(sync_mod.is_closed_issue_compatible(ch1_no_fr_other, closed_ch1_title_only))

        # 2. Channel 2 (`[Bug Report][macho]`) real `build_issue_title_and_labels` + `format_markdown_issue`
        #    with 97-char + "..." truncation on `CustomInfo` GateClosed (both status="ERR(...)" and status="ERR" + error).
        ch2_gate = _make_crash_bundle(
            stack_hash=-66011,
            trace="",
            flight_recorder=[
                {
                    "kind": "macho",
                    "service": "beyonce",
                    "method": "CmdStargateJump",
                    "status": "ERR(UserError('CustomInfo', {'info': (101, 'UI/GateIcons/GateClosed')}))",
                    "error": "UserError('CustomInfo', {'info': (101, 'UI/GateIcons/GateClosed')})",
                }
            ],
            extra={
                "report_source": "f12_manual",
                "server_request_count": 42,
                "gateway_request_count": 1,
                "manual_report": {
                    "category_id": "macho",
                    "category_name": "protocol_error",
                    "title": "Error (beyonce.CmdStargateJump): UserError('CustomInfo', {'info': (101, 'UI/GateIcons/GateClosed')})",
                },
            },
        )
        ch2_other = _make_crash_bundle(
            stack_hash=-66012,
            trace="",
            flight_recorder=[
                {
                    "kind": "macho",
                    "service": "beyonce",
                    "method": "CmdStargateJump",
                    "status": "ERR(UserError('CustomInfo', {'info': (101, 'UI/Station/DockDenied')}))",
                    "error": "UserError('CustomInfo', {'info': (101, 'UI/Station/DockDenied')})",
                }
            ],
            extra={
                "report_source": "f12_manual",
                "server_request_count": 42,
                "gateway_request_count": 1,
                "manual_report": {
                    "category_id": "macho",
                    "category_name": "protocol_error",
                    "title": "Error (beyonce.CmdStargateJump): UserError('CustomInfo', {'info': (101, 'UI/Station/DockDenied')})",
                },
            },
        )
        ch2_long_sep_err = _make_crash_bundle(
            stack_hash=-66013,
            trace="",
            flight_recorder=[
                {
                    "kind": "macho",
                    "service": "beyonce",
                    "method": "CmdStargateJump",
                    "status": "ERR",
                    "error": "UserError('CustomInfo', {'info': (101, u'UI/GateIcons/GateClosed')})",
                }
            ],
            extra={
                "report_source": "f12_manual",
                "server_request_count": 42,
                "gateway_request_count": 1,
                "manual_report": {
                    "category_id": "macho",
                    "category_name": "protocol_error",
                    "title": "MachoNet error on jump_gate (beyonce.CmdStargateJump): UserError('CustomInfo', {'info': (101, u'UI/GateIcons/GateClosed')})",
                },
            },
        )
        ch2_str_gate = _make_crash_bundle(
            stack_hash=-66014,
            trace="",
            flight_recorder=[
                {
                    "kind": "macho",
                    "service": "beyonce",
                    "method": "CmdStargateJump",
                    "status": "ERR(UserError('CustomInfo', {'info': 'GateClosedBecauseStarbaseLocked'}))",
                }
            ],
            extra={
                "report_source": "f12_manual",
                "server_request_count": 42,
                "gateway_request_count": 1,
                "manual_report": {
                    "category_id": "macho",
                    "category_name": "protocol_error",
                    "title": "Error on jump (beyonce.CmdStargateJump): UserError('CustomInfo', {'info': 'GateClosedBecauseStarbaseLocked'})",
                },
            },
        )
        ch2_str_other = _make_crash_bundle(
            stack_hash=-66015,
            trace="",
            flight_recorder=[
                {
                    "kind": "macho",
                    "service": "beyonce",
                    "method": "CmdStargateJump",
                    "status": "ERR(UserError('CustomInfo', {'info': 'ShipAlreadyInWarpLong'}))",
                }
            ],
            extra={
                "report_source": "f12_manual",
                "server_request_count": 42,
                "gateway_request_count": 1,
                "manual_report": {
                    "category_id": "macho",
                    "category_name": "protocol_error",
                    "title": "Error on jump (beyonce.CmdStargateJump): UserError('CustomInfo', {'info': 'ShipAlreadyInWarpLong'})",
                },
            },
        )
        for b in (ch2_gate, ch2_other, ch2_long_sep_err, ch2_str_gate, ch2_str_other):
            self.assertIsNone(sync_mod.classify_environment_fault(b))

        ch2_title, _ = sync_mod.build_issue_title_and_labels(ch2_gate)
        ch2_body = sync_mod.format_markdown_issue(ch2_gate)
        self.assertEqual(len(ch2_title), 100)
        self.assertTrue(ch2_title.endswith("..."))
        closed_ch2_full = {"number": 2302, "title": ch2_title, "body": ch2_body, "state": "CLOSED"}
        closed_ch2_title_only = {"number": 2302, "title": ch2_title, "body": "", "state": "CLOSED"}

        self.assertTrue(sync_mod.is_closed_issue_compatible(ch2_gate, closed_ch2_full))
        self.assertFalse(sync_mod.is_closed_issue_compatible(ch2_other, closed_ch2_full))
        self.assertTrue(sync_mod.is_closed_issue_compatible(ch2_gate, closed_ch2_title_only))
        self.assertFalse(sync_mod.is_closed_issue_compatible(ch2_other, closed_ch2_title_only))

        # Long-prefix Channel 2 title truncated right at `UserError('CustomInfo'...` recovers full
        # `CustomInfo` subkey from structured Flight Recorder body (both self-match and cross-channel).
        ch2_long_title, _ = sync_mod.build_issue_title_and_labels(ch2_long_sep_err)
        ch2_long_body = sync_mod.format_markdown_issue(ch2_long_sep_err)
        self.assertEqual(len(ch2_long_title), 100)
        self.assertTrue(ch2_long_title.endswith("..."))
        closed_ch2_long_full = {
            "number": 2303,
            "title": ch2_long_title,
            "body": ch2_long_body,
            "state": "CLOSED",
        }
        self.assertTrue(sync_mod.is_closed_issue_compatible(ch2_long_sep_err, closed_ch2_long_full))
        self.assertFalse(sync_mod.is_closed_issue_compatible(ch2_other, closed_ch2_long_full))
        self.assertTrue(sync_mod.is_closed_issue_compatible(ch1_gate, closed_ch2_long_full))
        self.assertTrue(sync_mod.is_closed_issue_compatible(ch2_long_sep_err, closed_ch1_full))
        self.assertFalse(sync_mod.is_closed_issue_compatible(ch2_other, closed_ch1_full))

        # Quoted `'info': 'GateClosed...'` truncated mid-quote at 100-char cap.
        ch2_str_title, _ = sync_mod.build_issue_title_and_labels(ch2_str_gate)
        ch2_str_body = sync_mod.format_markdown_issue(ch2_str_gate)
        self.assertEqual(len(ch2_str_title), 100)
        self.assertTrue(ch2_str_title.endswith("..."))
        self.assertTrue(
            sync_mod.is_closed_issue_compatible(
                ch2_str_gate, {"number": 2304, "title": ch2_str_title, "body": ch2_str_body, "state": "CLOSED"}
            )
        )
        self.assertFalse(
            sync_mod.is_closed_issue_compatible(
                ch2_str_other, {"number": 2304, "title": ch2_str_title, "body": ch2_str_body, "state": "CLOSED"}
            )
        )
        self.assertTrue(
            sync_mod.is_closed_issue_compatible(
                ch2_str_gate, {"number": 2304, "title": ch2_str_title, "body": "", "state": "CLOSED"}
            )
        )
        self.assertFalse(
            sync_mod.is_closed_issue_compatible(
                ch2_str_other, {"number": 2304, "title": ch2_str_title, "body": "", "state": "CLOSED"}
            )
        )

        # Untruncated bare `UserError('CustomInfo')` MUST still be rejected against `CustomInfo:*`.
        closed_untrunc_bare_ch2 = {
            "number": 2305,
            "title": "[Bug Report][macho] MachoNet error on jump_gate (beyonce.CmdStargateJump): UserError('CustomInfo')",
            "body": "",
            "state": "CLOSED",
        }
        closed_untrunc_bare_ch1 = {
            "number": 2306,
            "title": "[Client Crash] UserError: User error, msg=CustomInfo",
            "body": "",
            "state": "CLOSED",
        }
        self.assertFalse(sync_mod.is_closed_issue_compatible(ch2_gate, closed_untrunc_bare_ch2))
        self.assertFalse(sync_mod.is_closed_issue_compatible(ch1_gate, closed_untrunc_bare_ch1))
        self.assertFalse(sync_mod.is_closed_issue_compatible(ch1_no_fr_gate, closed_untrunc_bare_ch1))

    def test_r3_bf02_closed_issue_blocks_user_error_prose_mismatched_status_cls_and_contradictory_details(self) -> None:
        # 1. Cross-exception & body-prose rejection in `UserError` branch AND Section 3.
        ue_rpc_bundle = _make_crash_bundle(
            stack_hash=-67001,
            trace=(
                "Traceback (most recent call last):\n"
                '  File "eve/client/script/parklife/states.py", line 112, in JumpGate\n'
                "UserError: User error, msg=GateClosed\n"
            ),
            flight_recorder=[
                {"service": "beyonce", "method": "CmdStargateJump", "status": "ERR(UserError('GateClosed'))"}
            ],
            extra={"server_request_count": 20, "gateway_request_count": 1},
        )
        ue_bare_rpc_bundle = _make_crash_bundle(
            stack_hash=-67002,
            trace="",
            flight_recorder=[
                {"service": "beyonce", "method": "CmdStargateJump", "status": "ERR(UserError)"}
            ],
            extra={
                "report_source": "f12_manual",
                "server_request_count": 20,
                "gateway_request_count": 1,
                "manual_report": {"category_id": "macho", "title": "MachoNet error (beyonce.CmdStargateJump): UserError"},
            },
        )
        ue_pure_trace_bundle = _make_crash_bundle(
            stack_hash=-67003,
            trace=(
                "Traceback (most recent call last):\n"
                '  File "eve/client/script/parklife/states.py", line 112, in JumpGate\n'
                "UserError: User error, msg=GateClosed\n"
            ),
            flight_recorder=[],
            extra={"server_request_count": 20, "gateway_request_count": 1},
        )
        for b in (ue_rpc_bundle, ue_bare_rpc_bundle, ue_pure_trace_bundle):
            self.assertIsNone(sync_mod.classify_environment_fault(b))

        closed_keyerr_ue_prose = {
            "number": 2401,
            "title": "[Bug Report][macho] MachoNet error on jump (beyonce.CmdStargateJump): KeyError: 'gateID'",
            "body": (
                "| `-10ms` | `beyonce` | `CmdStargateJump` | `()` | `ERR(KeyError: 'gateID')` | `1.00ms` |\n"
                "Server log: earlier UserError('GateClosed') and user error logged in unrelated worker.\n"
                "states.py JumpGate\n"
            ),
            "state": "CLOSED",
        }
        closed_generic_ue_prose = {
            "number": 2402,
            "title": "[Bug Report][eve-server] Server ERROR on jump (beyonce.CmdStargateJump)",
            "body": (
                "| `-10ms` | `beyonce` | `CmdStargateJump` | `()` | `ERR(ServerError)` | `1.00ms` |\n"
                "Server log: earlier UserError('GateClosed') and user error logged in unrelated worker.\n"
                "states.py JumpGate\n"
            ),
            "state": "CLOSED",
        }
        closed_keyerr_wrapping_ue_cell = {
            "number": 2403,
            "title": "[Bug Report][eve-server] Server ERROR on jump (beyonce.CmdStargateJump)",
            "body": "| `-10ms` | `beyonce` | `CmdStargateJump` | `()` | `ERR(KeyError: \"UserError('GateClosed')\")` | `1.00ms` |\n",
            "state": "CLOSED",
        }
        for cand in (closed_keyerr_ue_prose, closed_generic_ue_prose, closed_keyerr_wrapping_ue_cell):
            self.assertFalse(sync_mod.is_closed_issue_compatible(ue_rpc_bundle, cand))
            self.assertFalse(sync_mod.is_closed_issue_compatible(ue_bare_rpc_bundle, cand))
            self.assertFalse(sync_mod.is_closed_issue_compatible(ue_pure_trace_bundle, cand))

        # 2. Mismatched concrete `st_cls` in Flight Recorder status cell must NEVER match status codes
        #    like INTERNAL or UNAVAILABLE via substring regex.
        internal_bundle = _make_crash_bundle(
            stack_hash=-67011,
            trace="",
            flight_recorder=[{"service": "beyonce", "method": "CmdStargateJump", "status": "ERR(INTERNAL)"}],
            extra={
                "report_source": "f12_manual",
                "server_request_count": 20,
                "gateway_request_count": 1,
                "manual_report": {"category_id": "macho", "title": "MachoNet error (beyonce.CmdStargateJump): INTERNAL"},
            },
        )
        unavail_bundle = _make_crash_bundle(
            stack_hash=-67012,
            trace="",
            flight_recorder=[{"service": "beyonce", "method": "CmdStargateJump", "status": "ERR(UNAVAILABLE)"}],
            extra={
                "report_source": "f12_manual",
                "server_request_count": 20,
                "gateway_request_count": 1,
                "manual_report": {"category_id": "macho", "title": "MachoNet error (beyonce.CmdStargateJump): UNAVAILABLE"},
            },
        )
        for b in (internal_bundle, unavail_bundle):
            self.assertIsNone(sync_mod.classify_environment_fault(b))

        closed_keyerr_internal_cell = {
            "number": 2404,
            "title": "[Bug Report][eve-server] Server ERROR on jump (beyonce.CmdStargateJump)",
            "body": "| `-10ms` | `beyonce` | `CmdStargateJump` | `()` | `ERR(KeyError: 'internal')` | `1.00ms` |\n",
            "state": "CLOSED",
        }
        closed_runtime_unavail_cell = {
            "number": 2405,
            "title": "[Bug Report][eve-server] Server ERROR on jump (beyonce.CmdStargateJump)",
            "body": "| `-10ms` | `beyonce` | `CmdStargateJump` | `()` | `ERR(RuntimeError: service unavailable)` | `1.00ms` |\n",
            "state": "CLOSED",
        }
        self.assertFalse(sync_mod.is_closed_issue_compatible(internal_bundle, closed_keyerr_internal_cell))
        self.assertFalse(sync_mod.is_closed_issue_compatible(unavail_bundle, closed_runtime_unavail_cell))

        # 3. Bare exception class in `issue_title` (`cand_rpc_detail == ""`) MUST reject when observed
        #    structured Flight Recorder or embedded traceback details contradict `rpc_detail`.
        srv_alpha = _make_crash_bundle(
            stack_hash=-67021,
            trace=(
                "Traceback (most recent call last):\n"
                '  File "packages/vgs/store.py", line 44, in Fetch\n'
                "ServerException: status_code=500, status_message=boom alpha\n"
            ),
            flight_recorder=[{"service": "quasar", "method": "GetBalance", "status": "ERR(ServerException)"}],
            extra={"server_request_count": 20, "gateway_request_count": 1},
        )
        self.assertIsNone(sync_mod.classify_environment_fault(srv_alpha))

        closed_bare_title_beta_fr = {
            "number": 2406,
            "title": "[Bug Report][quasar] Quasar error on open (quasar.GetBalance): ServerException",
            "body": "| `-5ms` | `quasar` | `GetBalance` | `()` | `ERR(ServerException: status_code=500, status_message=boom beta)` | `2.00ms` |\n",
            "state": "CLOSED",
        }
        closed_bare_title_beta_tb = {
            "number": 2407,
            "title": "[Bug Report][quasar] Quasar error on open (quasar.GetBalance): ServerException",
            "body": (
                "| `-5ms` | `quasar` | `GetBalance` | `()` | `ERR(ServerException)` | `2.00ms` |\n"
                "```python\n"
                "Traceback (most recent call last):\n"
                '  File "packages/vgs/store.py", line 44, in Fetch\n'
                "ServerException: status_code=500, status_message=boom beta\n"
                "```\n"
            ),
            "state": "CLOSED",
        }
        closed_bare_title_alpha_fr = {
            "number": 2408,
            "title": "[Bug Report][quasar] Quasar error on open (quasar.GetBalance): ServerException",
            "body": "| `-5ms` | `quasar` | `GetBalance` | `()` | `ERR(ServerException: status_code=500, status_message=boom alpha)` | `2.00ms` |\n",
            "state": "CLOSED",
        }
        closed_bare_title_bare_body = {
            "number": 2409,
            "title": "[Bug Report][quasar] Quasar error on open (quasar.GetBalance): ServerException",
            "body": "| `-5ms` | `quasar` | `GetBalance` | `()` | `ERR(ServerException)` | `2.00ms` |\n",
            "state": "CLOSED",
        }
        self.assertFalse(sync_mod.is_closed_issue_compatible(srv_alpha, closed_bare_title_beta_fr))
        self.assertFalse(sync_mod.is_closed_issue_compatible(srv_alpha, closed_bare_title_beta_tb))
        self.assertTrue(sync_mod.is_closed_issue_compatible(srv_alpha, closed_bare_title_alpha_fr))
        self.assertTrue(sync_mod.is_closed_issue_compatible(srv_alpha, closed_bare_title_bare_body))

        # 4. `UnimplementedRPC` recognition in regex extraction, effective hashing, and closed-issue checks.
        self.assertEqual(
            sync_mod._extract_rpc_error_class_and_detail("ERR(UnimplementedRPC: GetFoo)"),
            ("UnimplementedRPC", "getfoo"),
        )
        self.assertEqual(
            sync_mod._extract_rpc_error_class_and_detail("ERR(UnimplementedRPC)"),
            ("UnimplementedRPC", ""),
        )
        unimpl_foo = _make_crash_bundle(
            stack_hash=-67031,
            trace=(
                "Traceback (most recent call last):\n"
                '  File "packages/net/rpc.py", line 18, in Call\n'
                "UnimplementedRPC: GetFoo\n"
            ),
            flight_recorder=[{"service": "market", "method": "GetFoo", "status": "ERR(UnimplementedRPC: GetFoo)"}],
            extra={"server_request_count": 20, "gateway_request_count": 1},
        )
        self.assertIsNone(sync_mod.classify_environment_fault(unimpl_foo))
        self.assertEqual(
            sync_mod._effective_bundle_hash(unimpl_foo),
            sync_mod._fnv1a_i64("rpc-exc:market:getfoo:UnimplementedRPC:getfoo"),
        )
        self.assertTrue(
            sync_mod.is_closed_issue_compatible(
                unimpl_foo,
                {
                    "number": 2410,
                    "title": "[Bug Report][macho] MachoNet error (market.GetFoo): UnimplementedRPC: GetFoo",
                    "body": "",
                    "state": "CLOSED",
                },
            )
        )
        self.assertFalse(
            sync_mod.is_closed_issue_compatible(
                unimpl_foo,
                {
                    "number": 2411,
                    "title": "[Bug Report][macho] MachoNet error (market.GetFoo): UnimplementedRPC: GetBar",
                    "body": "",
                    "state": "CLOSED",
                },
            )
        )
        self.assertFalse(
            sync_mod.is_closed_issue_compatible(
                ue_rpc_bundle,
                {
                    "number": 2412,
                    "title": "[Bug Report][macho] MachoNet error (beyonce.CmdStargateJump): UnimplementedRPC: Jump",
                    "body": "Server log: UserError('GateClosed')\n",
                    "state": "CLOSED",
                },
            )
        )


class PlaytesterCanonicalDedupCooldownAndHygieneTests(unittest.TestCase):
    def test_rpc_canonical_dedup_across_oracle_ai_subsystems_args_and_actions(self) -> None:
        base_sess = {"character_id": 90000001, "solar_system_id": 30000142}
        oracle_click = {
            "report_source": "f12_manual",
            "stack_hash": 1110001,
            "stack_key": "playtester:macho:protocol_error",
            "trace": "",
            "kind": "protocol_error",
            "subsystem": "macho",
            "session": base_sess,
            "server_request_count": 40,
            "gateway_request_count": 2,
            "action_error": "fleetObjectHandler.UpdateMemberInfo: UserError('UnMachoDestination', {'what': 'InvalidBoundObject: Bound object 10045 does not exist'})",
            "flight_recorder": [
                {
                    "kind": "macho",
                    "service": "fleetObjectHandler",
                    "method": "UpdateMemberInfo",
                    "args_summary": "(32880,)",
                    "status": "ERR",
                    "error": "UserError('UnMachoDestination', {'what': 'InvalidBoundObject: Bound object 10045 does not exist'})",
                }
            ],
            "manual_report": {
                "report_key": "playtester_step128366_a",
                "category_id": "macho",
                "category_name": "protocol_error",
                "title": "MachoNet error on open_neocom (fleetObjectHandler.UpdateMemberInfo): UserError('UnMachoDestination', {'what': 'InvalidBoundObject: Bound object 10045'})",
            },
        }
        oracle_other_action_arg = {
            "report_source": "f12_manual",
            "stack_hash": 1110002,
            "stack_key": "playtester:macho:protocol_error",
            "trace": "",
            "kind": "protocol_error",
            "subsystem": "macho",
            "session": base_sess,
            "server_request_count": 42,
            "gateway_request_count": 2,
            "action_error": "fleetObjectHandler.UpdateMemberInfo: UserError('UnMachoDestination', {'what': 'InvalidBoundObject: Bound object 10006 does not exist'})",
            "flight_recorder": [
                {
                    "kind": "macho",
                    "service": "fleetObjectHandler",
                    "method": "UpdateMemberInfo",
                    "args_summary": "(657,)",
                    "status": "ERR",
                    "error": "UserError('UnMachoDestination', {'what': 'InvalidBoundObject: Bound object 10006 does not exist'})",
                }
            ],
            "manual_report": {
                "report_key": "playtester_step128367_b",
                "category_id": "macho",
                "category_name": "protocol_error",
                "title": "MachoNet error on drag_widget (fleetObjectHandler.UpdateMemberInfo): UserError('UnMachoDestination', {})",
            },
        }
        ai_client_exc = {
            "report_source": "f12_manual",
            "stack_hash": 1110003,
            "stack_key": "playtester:fleetSvc / fleetObjectHandler:client_exception",
            "trace": "",
            "kind": "client_exception",
            "subsystem": "fleetSvc / fleetObjectHandler",
            "session": base_sess,
            "server_request_count": 45,
            "gateway_request_count": 2,
            "flight_recorder": [{"kind": "macho", "service": "marketProxy", "method": "GetRegionBest", "status": "OK()"}],
            "manual_report": {
                "report_key": "playtester_step129683_c",
                "category_id": "fleetSvc / fleetObjectHandler",
                "category_name": "client_exception",
                "title": "Docking triggers fleetObjectHandler.UpdateMemberInfo UnMachoDestination (bound object 10045) and blocking modal",
                "description": "Category: client_exception\nActual: fleetObjectHandler.UpdateMemberInfo(32880,) raised InvalidBoundObject",
            },
        }
        ai_1709_variant = {
            "report_source": "f12_manual",
            "stack_hash": 1110004,
            "stack_key": "playtester:fleet:broken_game_mechanic",
            "trace": "",
            "kind": "broken_game_mechanic",
            "subsystem": "fleet",
            "session": base_sess,
            "server_request_count": 48,
            "gateway_request_count": 2,
            "flight_recorder": [],
            "manual_report": {
                "report_key": "playtester_step128057_d",
                "category_id": "fleet",
                "category_name": "broken_game_mechanic",
                "title": "Background UpdateFleetInfoThread calls UpdateMemberInfo on stale bound object",
                "description": "Actual: background fleetSvc.UpdateFleetInfoThread called fleetObjectHandler.UpdateMemberInfo(32880) raising UserError('UnMachoDestination', {'what': 'InvalidBoundObject: Bound object 10045 does not exist'})",
            },
        }
        hashes = {sync_mod._effective_bundle_hash(b) for b in (oracle_click, oracle_other_action_arg, ai_client_exc, ai_1709_variant)}
        canon_keys = {sync_mod.canonical_incident_dedup_key(b) for b in (oracle_click, oracle_other_action_arg, ai_client_exc, ai_1709_variant)}
        self.assertEqual(len(hashes), 1)
        self.assertEqual(canon_keys, {"rpc:fleetobjecthandler:updatememberinfo:UserError:unmachodestination"})

        # Distinct RPC method stays distinct, while subsystem phrasing variants collapse.
        skill_save_a = {
            "report_source": "f12_manual",
            "stack_hash": 2220001,
            "stack_key": "playtester:skills / skillMgr2:broken_game_mechanic",
            "trace": "",
            "kind": "broken_game_mechanic",
            "subsystem": "skills / skillMgr2",
            "session": base_sess,
            "server_request_count": 50,
            "gateway_request_count": 2,
            "manual_report": {
                "report_key": "playtester_step129740_s1",
                "category_id": "skills / skillMgr2",
                "category_name": "broken_game_mechanic",
                "title": "Closing SkillPlanner calls skillMgr2.SaveNewQueue on stale bound object 10006 (UnMachoDestination)",
            },
        }
        skill_save_b = {
            "report_source": "f12_manual",
            "stack_hash": 2220002,
            "stack_key": "playtester:skillMgr2 / SkillPlanWindow:broken_game_mechanic",
            "trace": "",
            "kind": "broken_game_mechanic",
            "subsystem": "skillMgr2 / SkillPlanWindow",
            "session": base_sess,
            "server_request_count": 51,
            "gateway_request_count": 2,
            "manual_report": {
                "report_key": "playtester_step129520_s2",
                "category_id": "skillMgr2 / SkillPlanWindow",
                "category_name": "broken_game_mechanic",
                "title": "open_neocom('skills') fails with skillMgr2.SaveNewQueue UnMachoDestination (Bound object 10006 does not exist)",
            },
        }
        skill_get = {
            "report_source": "f12_manual",
            "stack_hash": 2220003,
            "stack_key": "playtester:skillMgr2:broken_game_mechanic",
            "trace": "",
            "kind": "broken_game_mechanic",
            "subsystem": "skillMgr2",
            "session": base_sess,
            "server_request_count": 52,
            "gateway_request_count": 2,
            "manual_report": {
                "report_key": "playtester_step129123_s3",
                "category_id": "skillMgr2",
                "category_name": "broken_game_mechanic",
                "title": "Neocom skillsBtn fails to open Skills window due to skillMgr2.GetSkillQueueAndFreePoints InvalidBoundObject 10006",
            },
        }
        self.assertEqual(sync_mod._effective_bundle_hash(skill_save_a), sync_mod._effective_bundle_hash(skill_save_b))
        self.assertNotEqual(sync_mod._effective_bundle_hash(skill_save_a), sync_mod._effective_bundle_hash(skill_get))
        self.assertEqual(
            sync_mod.canonical_incident_dedup_key(skill_get),
            "rpc:skillmgr2:getskillqueueandfreepoints:UserError:unmachodestination",
        )

        # Sequential sync creates 1 issue for all 4 fleetObjectHandler reports + 1 sighting comment (cooldown-gated).
        fake_gh = FakeGitHubCLI()
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            qdir = root / "queue"
            udir = root / "uploaded"
            qdir.mkdir(parents=True)
            for idx, b in enumerate((oracle_click, oracle_other_action_arg, ai_client_exc, ai_1709_variant)):
                (qdir / f"0{idx}.json").write_text(json.dumps(b), encoding="utf-8")
                with mock.patch.object(sync_mod, "check_gh_installed", return_value=True), mock.patch.object(
                    sync_mod.subprocess, "run", side_effect=fake_gh
                ):
                    rc = sync_mod.main(["--queue-dir", str(qdir), "--uploaded-dir", str(udir)])
                self.assertEqual(rc, 0)
        self.assertEqual(len(fake_gh.created_issues), 1)
        self.assertEqual(len(fake_gh.comments), 1)
        self.assertIn("+1 Sighting", fake_gh.comments[0]["body"])

    def test_ui_and_client_python_canonical_dedup_and_open_issue_search(self) -> None:
        base_sess = {"character_id": 90000001, "solar_system_id": 30000142}
        neocom_a = {
            "report_source": "f12_manual",
            "stack_hash": 3330001,
            "stack_key": "playtester:neocom:ui_state_desync",
            "trace": "",
            "kind": "ui_state_desync",
            "subsystem": "neocom",
            "session": base_sess,
            "server_request_count": 20,
            "manual_report": {
                "report_key": "playtester_step1704",
                "category_id": "neocom",
                "category_name": "ui_state_desync",
                "title": "Neocom Menu click at (24, 20) after closing Structure Browser fails to open menu",
            },
        }
        neocom_b = {
            "report_source": "f12_manual",
            "stack_hash": 3330002,
            "stack_key": "playtester:ui.neocom:ui_state_desync",
            "trace": "",
            "kind": "ui_state_desync",
            "subsystem": "ui.neocom",
            "session": base_sess,
            "server_request_count": 21,
            "manual_report": {
                "report_key": "playtester_step1705",
                "category_id": "ui.neocom",
                "category_name": "ui_state_desync",
                "title": "Neocom menu button click_xy(24, 20) silently fails to open menu popup after closing Structure Browser",
            },
        }
        mkt_a = {
            "report_source": "f12_manual",
            "stack_hash": 4440001,
            "stack_key": "playtester:RegionalMarket / MarketBase:ui_state_desync",
            "trace": "",
            "kind": "ui_state_desync",
            "subsystem": "RegionalMarket / MarketBase",
            "session": base_sess,
            "server_request_count": 22,
            "manual_report": {
                "report_key": "playtester_step1711",
                "category_id": "RegionalMarket / MarketBase",
                "category_name": "ui_state_desync",
                "title": "MarketBase search typescroll renders overlapping duplicate entries",
            },
        }
        mkt_b = {
            "report_source": "f12_manual",
            "stack_hash": 4440002,
            "stack_key": "playtester:RegionalMarket (market / typescroll):ui_state_desync",
            "trace": "",
            "kind": "ui_state_desync",
            "subsystem": "RegionalMarket (market / typescroll)",
            "session": base_sess,
            "server_request_count": 23,
            "manual_report": {
                "report_key": "playtester_step1745",
                "category_id": "RegionalMarket (market / typescroll)",
                "category_name": "ui_state_desync",
                "title": "RegionalMarket search typescroll renders duplicate overlapping entries and click on Pilot's Services fails to expand",
            },
        }
        py_1714 = _make_crash_bundle(
            stack_hash=-1714,
            trace=(
                "Traceback (most recent call last):\n"
                '  File "eve/client/script/ui/skillPlan/skillPlanDockablePanel.py", line 52, in IsClosable\n'
                "AttributeError: 'SkillPlanDockablePanel' object has no attribute 'skillPlanPanel'\n"
            ),
            extra={"server_request_count": 30},
        )
        py_1716 = _make_crash_bundle(
            stack_hash=-1716,
            trace=(
                "Traceback (most recent call last):\n"
                '  File "script/ui/skillPlan/skillPlanDockablePanel.py", line 43, in FinalizeModeChange\n'
                "AttributeError: 'SkillPlanDockablePanel' object has no attribute 'skillPlanPanel'\n"
            ),
            extra={"server_request_count": 31},
        )
        self.assertEqual(
            sync_mod.canonical_client_python_component_hash(py_1714),
            sync_mod.canonical_client_python_component_hash(py_1716),
        )
        self.assertEqual(
            sync_mod.canonical_incident_dedup_key(py_1714),
            sync_mod.canonical_incident_dedup_key(py_1716),
        )

        # Simulate fresh run without local cache (`cache_file=""`) for #1711 -> #1745 via OPEN GitHub search.
        fake_gh = FakeGitHubCLI()
        with mock.patch.object(sync_mod, "check_gh_installed", return_value=True), mock.patch.object(
            sync_mod.subprocess, "run", side_effect=fake_gh
        ):
            id_04 = sync_mod.create_or_update_issue("saverchenkov/EvoMu", neocom_a, cache_file="")
            id_05 = sync_mod.create_or_update_issue("saverchenkov/EvoMu", neocom_b, cache_file="")
            id_11 = sync_mod.create_or_update_issue("saverchenkov/EvoMu", mkt_a, cache_file="")
            id_45 = sync_mod.create_or_update_issue("saverchenkov/EvoMu", mkt_b, cache_file="")
            id_14 = sync_mod.create_or_update_issue("saverchenkov/EvoMu", py_1714, cache_file="")
            id_16 = sync_mod.create_or_update_issue("saverchenkov/EvoMu", py_1716, cache_file="")
        self.assertEqual(id_04, id_05)
        self.assertEqual(id_11, id_45)
        self.assertEqual(id_14, id_16)
        self.assertEqual(len(fake_gh.created_issues), 3)
        self.assertEqual(len(fake_gh.comments), 3)

    def test_open_issue_comment_rate_limit_cooldown_and_denylist_hygiene_scan(self) -> None:
        tb = (
            "Traceback (most recent call last):\n"
            '  File "eve/client/script/ui/inflight/cooldown_test.py", line 10, in Tick\n'
            "RuntimeError: boom at super_internal_secret_host\n"
        )
        b = _make_crash_bundle(stack_hash=-77001, trace=tb, extra={"server_request_count": 20})
        fake_gh = FakeGitHubCLI()
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            cache_p = root / "issue_cache.json"
            deny_p = root / "denylist.txt"
            deny_p.write_text("# test secrets\nsuper_internal_secret_host\n", encoding="utf-8")

            with mock.patch.dict(os.environ, {"EVOMU_PUBLIC_DENYLIST_FILE": str(deny_p)}), mock.patch.object(
                sync_mod, "check_gh_installed", return_value=True
            ), mock.patch.object(sync_mod.subprocess, "run", side_effect=fake_gh):
                # 1. Create issue (#101) — denylist token sanitized to <redacted>.
                num1 = sync_mod.create_or_update_issue("saverchenkov/EvoMu", b, cache_file=cache_p)
                self.assertEqual(num1, 101)
                self.assertEqual(len(fake_gh.created_issues), 1)
                self.assertNotIn("super_internal_secret_host", fake_gh.created_issues[0]["body"])
                self.assertIn("<redacted>", fake_gh.created_issues[0]["body"])

                # 2. First sighting appends sanitized `+1 Sighting` comment.
                num2 = sync_mod.create_or_update_issue(
                    "saverchenkov/EvoMu", b, cache_file=cache_p, comment_cooldown_sec=3600.0
                )
                self.assertEqual(num2, 101)
                self.assertEqual(len(fake_gh.comments), 1)
                self.assertIn("+1 Sighting", fake_gh.comments[0]["body"])
                self.assertNotIn("super_internal_secret_host", fake_gh.comments[0]["body"])

                # 3. Repeated hits within 3600s cooldown do NOT post duplicate comments.
                num3 = sync_mod.create_or_update_issue(
                    "saverchenkov/EvoMu", b, cache_file=cache_p, comment_cooldown_sec=3600.0
                )
                self.assertEqual(num3, 101)
                self.assertEqual(len(fake_gh.comments), 1)

                # 4. After cooldown elapses (simulated via cache timestamp), next sighting posts cleanly.
                cdata = json.loads(cache_p.read_text(encoding="utf-8"))
                cdata["comment_cooldowns"]["saverchenkov/EvoMu"]["101"] = sync_mod.time.time() - 3605.0
                cache_p.write_text(json.dumps(cdata), encoding="utf-8")
                num4 = sync_mod.create_or_update_issue(
                    "saverchenkov/EvoMu", b, cache_file=cache_p, comment_cooldown_sec=3600.0
                )
                self.assertEqual(num4, 101)
                self.assertEqual(len(fake_gh.comments), 2)

                # 5. Residual denylist violation check fails closed if a token survives sanitization.
                self.assertEqual(sync_mod.find_public_denylist_violations("clean text", denylist_path=deny_p), [])
                self.assertEqual(
                    sync_mod.find_public_denylist_violations("leak super_internal_secret_host", denylist_path=deny_p),
                    ["super_internal_secret_host"],
                )
                with mock.patch.object(sync_mod, "sanitize_github_text", side_effect=lambda txt, **kw: txt):
                    with self.assertRaises(RuntimeError):
                        sync_mod._run_gh_with_body_file(["gh", "issue", "comment", "101"], "contains super_internal_secret_host")

    def test_r2_bf03_bf04_bf05_p2_fallback_isolation_metadata_and_denylist_fail_closed(self) -> None:
        # 1. BF-03: non-UserError detail discrimination, [Environment]/prose ignore, and pure-client isolation.
        open_rpc_issues = [
            {
                "number": 201,
                "state": "OPEN",
                "title": "[Bug Report][macho] ServerException on charMgr.GetPublicInfo: AlphaBoom",
                "body": "### 📝 Player Bug Report\nServerException('AlphaBoom')\n",
            },
            {
                "number": 202,
                "state": "OPEN",
                "title": "[Environment][client] Network reset during charMgr.GetPublicInfo",
                "body": "Environment flake mentioning charMgr.GetPublicInfo",
            },
            {
                "number": 203,
                "state": "OPEN",
                "title": "[Bug Report][ui] UI panel blank after charMgr.GetPublicInfo",
                "body": "| `-` | `charMgr` | `GetPublicInfo` | `()` | `OK()` | `1.2ms` |\nWe called charMgr.GetPublicInfo cleanly.\n",
            },
        ]
        # Different non-UserError detail (`BetaCrash`) must NOT match #201 (`AlphaBoom`), nor #202 [Environment], nor #203 OK prose.
        fake_gh_diff = mock.MagicMock(
            return_value=mock.MagicMock(stdout=json.dumps(open_rpc_issues))
        )
        with mock.patch.object(sync_mod.subprocess, "run", side_effect=fake_gh_diff):
            self.assertIsNone(
                sync_mod._search_open_rpc_issue_fallback(
                    "saverchenkov/EvoMu",
                    ("charmgr", "getpublicinfo", "ServerException", "betacrash"),
                )
            )
            # Same detail (`AlphaBoom`) DOES match #201.
            self.assertEqual(
                sync_mod._search_open_rpc_issue_fallback(
                    "saverchenkov/EvoMu",
                    ("charmgr", "getpublicinfo", "ServerException", "alphaboom"),
                ),
                (201, "OPEN", "[Bug Report][macho] ServerException on charMgr.GetPublicInfo: AlphaBoom"),
            )

        # Pure-client Python traceback whose flight_recorder contains a prior unrelated RPC error must NOT hijack into #201
        # or poison cache_file, and must still keep canonical UI / component signatures.
        unrelated_trace = (
            "Traceback (most recent call last):\n"
            '  File "eve/client/script/ui/inflight/walletPanel.py", line 42, in Refresh\n'
            "KeyError: 'balance'\n"
        )
        pure_client_bundle = _make_crash_bundle(
            stack_hash=-88001,
            trace=unrelated_trace,
            extra={
                "server_request_count": 25,
                "flight_recorder": [
                    {
                        "service": "charMgr",
                        "method": "GetPublicInfo",
                        "status": "ERR(ServerException('AlphaBoom'))",
                        "error": "ServerException('AlphaBoom')",
                    }
                ],
            },
        )
        def _fake_gh_mixed(cmd, **kw):
            if cmd[:3] == ["gh", "issue", "list"] and "--search" in cmd:
                q_str = cmd[cmd.index("--search") + 1].lower()
                if "charmgr.getpublicinfo" in q_str:
                    return mock.MagicMock(stdout=json.dumps(open_rpc_issues))
            return mock.MagicMock(stdout="[]")

        fake_gh_mixed = mock.MagicMock(side_effect=_fake_gh_mixed)
        with tempfile.TemporaryDirectory() as td:
            cache_p = Path(td) / "issue_cache.json"
            with mock.patch.object(sync_mod, "check_gh_installed", return_value=True), mock.patch.object(
                sync_mod.subprocess, "run", side_effect=fake_gh_mixed
            ):
                self.assertIsNone(
                    sync_mod.find_existing_issue(
                        "saverchenkov/EvoMu",
                        -88001,
                        cache_file=cache_p,
                        bundle=pure_client_bundle,
                    )
                )
            self.assertEqual(json.loads(cache_p.read_text(encoding="utf-8")) if cache_p.exists() else {}, {})
        self.assertIsNotNone(sync_mod.canonical_client_python_component_hash(pure_client_bundle))
        self.assertEqual(sync_mod.canonical_ui_error_signature(pure_client_bundle)[0], "client-python")

        # 2. BF-04: _search_open_manual_semantic_issue discriminates candidate metadata action_error and parses bracket/category case cleanly.
        sub_p, kind_p, _ = sync_mod._parse_open_issue_category_and_title(
            "[Playtester][neocom][retry] Neocom skill queue button frozen", ""
        )
        self.assertEqual(sub_p, "neocom")
        sub_m, kind_m, _ = sync_mod._parse_open_issue_category_and_title(
            "[Bug Report] Something", "**Category:** `UI_State_Desync` (`neocom`)"
        )
        self.assertEqual((sub_m, kind_m), ("neocom", "ui_state_desync"))

        man_issues = [
            {
                "number": 301,
                "state": "OPEN",
                "title": "[Bug Report][neocom] Skill queue badge frozen after injection",
                "body": (
                    "**Category:** `ui_state_desync` (`neocom`)\n\n"
                    "<details>\n<summary><b>🔍 Raw Session &amp; Diagnostics Metadata</b></summary>\n\n"
                    "```json\n"
                    '{"action_error": "stationSvc.Undock: ShipCloaked"}\n'
                    "```\n</details>\n"
                ),
            }
        ]
        man_sig = sync_mod._bundle_manual_semantic_sig(
            {
                "report_source": "f12_manual",
                "subsystem": "neocom",
                "kind": "ui_state_desync",
                "action_error": "dogmaIM.AddTarget: TargetTooFar",
                "manual_report": {
                    "category_id": "neocom",
                    "category_name": "ui_state_desync",
                    "title": "Skill queue badge frozen after injection",
                },
            }
        )
        self.assertIsNotNone(man_sig)
        with mock.patch.object(
            sync_mod.subprocess,
            "run",
            return_value=mock.MagicMock(stdout=json.dumps(man_issues)),
        ):
            self.assertIsNone(
                sync_mod._search_open_manual_semantic_issue(
                    "saverchenkov/EvoMu",
                    man_sig,
                    action_error="dogmaIM.AddTarget: TargetTooFar",
                )
            )
            self.assertEqual(
                sync_mod._search_open_manual_semantic_issue(
                    "saverchenkov/EvoMu",
                    sync_mod._bundle_manual_semantic_sig(
                        {
                            "report_source": "f12_manual",
                            "subsystem": "neocom",
                            "kind": "ui_state_desync",
                            "action_error": "stationSvc.Undock: ShipCloaked",
                            "manual_report": {
                                "category_id": "neocom",
                                "category_name": "ui_state_desync",
                                "title": "Skill queue badge frozen after injection",
                            },
                        }
                    ),
                    action_error="stationSvc.Undock: ShipCloaked",
                ),
                (301, "OPEN"),
            )

        # 3. BF-05: _extract_failing_rpc_identity must ignore filenames (foo.py) and UI tokens (ui.neocom).
        for bad_title in (
            "[Bug Report][ui] Panel crash in (skillPlanDockablePanel.py) on TargetTooFar timeout",
            "[Bug Report][ui] Broken button (ui.neocom) with InvalidArguments error",
        ):
            non_rpc = {
                "report_source": "f12_manual",
                "subsystem": "ui",
                "kind": "ui_state_desync",
                "title": bad_title,
                "manual_report": {"category_id": "ui", "category_name": "ui_state_desync", "title": bad_title},
            }
            self.assertIsNone(sync_mod._extract_failing_rpc_identity(non_rpc), bad_title)

        # 4. P2: extra_files loop respects comment_cooldown_sec and explicit denylist fails closed when missing or empty.
        with mock.patch.dict(os.environ, {"EVOMU_PUBLIC_DENYLIST_FILE": "/nonexistent/evomu_denylist_missing.txt"}):
            with self.assertRaises(RuntimeError):
                sync_mod.find_public_denylist_violations("hello")
        with self.assertRaises(RuntimeError):
            sync_mod.find_public_denylist_violations("hello", denylist_path="   ")

        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            qdir = root / "queue"
            udir = root / "uploaded"
            qdir.mkdir(parents=True)
            tb_p = 'Traceback (most recent call last):\n  File "mod_a.py", line 1, in F\nRuntimeError: x\n'
            tb_b = 'Traceback (most recent call last):\n  File "mod_b.py", line 1, in F\nRuntimeError: y\n'
            tb_c = 'Traceback (most recent call last):\n  File "mod_c.py", line 1, in F\nRuntimeError: z\n'
            (qdir / "01.json").write_text(json.dumps(_make_crash_bundle(stack_hash=-9901, trace=tb_p, session={}, extra={"server_request_count": 0})), encoding="utf-8")
            (qdir / "02.json").write_text(json.dumps(_make_crash_bundle(stack_hash=-9902, trace=tb_b, session={}, extra={"server_request_count": 0})), encoding="utf-8")
            (qdir / "03.json").write_text(json.dumps(_make_crash_bundle(stack_hash=-9903, trace=tb_c, session={}, extra={"server_request_count": 0})), encoding="utf-8")
            fake_gh_cd = FakeGitHubCLI()
            with mock.patch.object(sync_mod, "check_gh_installed", return_value=True), mock.patch.object(
                sync_mod.subprocess, "run", side_effect=fake_gh_cd
            ):
                rc = sync_mod.main(["--queue-dir", str(qdir), "--uploaded-dir", str(udir), "--comment-cooldown-sec", "3600"])
            self.assertEqual(rc, 0)
            self.assertEqual(len(fake_gh_cd.created_issues), 1)
            self.assertEqual(len(fake_gh_cd.comments), 1)

    def test_r3_environment_isolation_rendered_fr_hydration_and_empty_detail_title(self):
        # 1. BF-R2-01: [Environment] bundles have no canonical client-python component hash/signature,
        # and neither GitHub search nor persistent cache collides between [Environment] and real crashes.
        env_bundle = _make_crash_bundle(
            stack_hash=-77101,
            trace=(
                "Traceback (most recent call last):\n"
                '  File "eve/client/script/ui/inflight/walletPanel.py", line 42, in Refresh\n'
                "KeyError: 'balance'\n"
            ),
            session={},
            extra={"server_request_count": 0},
        )
        real_bundle = _make_crash_bundle(
            stack_hash=-77102,
            trace=(
                "Traceback (most recent call last):\n"
                '  File "eve/client/script/ui/inflight/walletPanel.py", line 42, in Refresh\n'
                "KeyError: 'balance'\n"
            ),
            extra={"server_request_count": 12},
        )
        self.assertIsNone(sync_mod.canonical_client_python_component_hash(env_bundle))
        self.assertIsNone(sync_mod.canonical_ui_error_signature(env_bundle))
        real_comp = sync_mod.canonical_client_python_component_hash(real_bundle)
        self.assertIsNotNone(real_comp)
        self.assertEqual(sync_mod.canonical_ui_error_signature(real_bundle)[0], "client-python")

        with tempfile.TemporaryDirectory() as td:
            cache_p = Path(td) / "issue_cache.json"
            # Persistent cache collision alone (same hash under opposite category) is rejected in both directions.
            sync_mod._record_issue_cache(
                cache_p,
                "saverchenkov/EvoMu",
                [-77102, real_comp],
                811,
                "OPEN",
                title="[Environment] Zero server requests reached server",
            )
            sync_mod._record_issue_cache(
                cache_p,
                "saverchenkov/EvoMu",
                [-77101],
                812,
                "OPEN",
                title="[Client Python] KeyError in walletPanel.py",
            )

            def _fake_gh_env_collision(cmd, **kw):
                if cmd[:3] == ["gh", "issue", "list"]:
                    return mock.MagicMock(
                        stdout=json.dumps([
                            {
                                "number": 911,
                                "state": "OPEN",
                                "title": "[Environment] Zero server requests reached server",
                                "body": "**Environment Fault:** `zero_server_requests`",
                            },
                            {
                                "number": 912,
                                "state": "OPEN",
                                "title": "[Client Python] KeyError in walletPanel.py",
                                "body": "**Canonical Hash:** `0x0000000000000001`",
                            },
                        ])
                    )
                return mock.MagicMock(stdout="[]")

            # GitHub search path isolates [Environment] <-> real crash in both directions.
            with mock.patch.object(sync_mod, "check_gh_installed", return_value=True), mock.patch.object(
                sync_mod.subprocess, "run", side_effect=_fake_gh_env_collision
            ):
                self.assertEqual(
                    sync_mod.find_existing_issue("saverchenkov/EvoMu", -77102, bundle=real_bundle),
                    (912, "OPEN"),
                )
                self.assertEqual(
                    sync_mod.find_existing_issue("saverchenkov/EvoMu", -77101, bundle=env_bundle),
                    (911, "OPEN"),
                )

            # Persistent cache-only path also isolates [Environment] <-> real crash in both directions.
            with mock.patch.object(sync_mod, "check_gh_installed", return_value=True), mock.patch.object(
                sync_mod.subprocess, "run", return_value=mock.MagicMock(stdout="[]")
            ):
                self.assertIsNone(
                    sync_mod.find_existing_issue(
                        "saverchenkov/EvoMu", -77102, cache_file=cache_p, bundle=real_bundle
                    )
                )
                self.assertIsNone(
                    sync_mod.find_existing_issue(
                        "saverchenkov/EvoMu", -77101, cache_file=cache_p, bundle=env_bundle
                    )
                )
                # Same-category cache hits STILL resolve cleanly.
                sync_mod._record_issue_cache(
                    cache_p,
                    "saverchenkov/EvoMu",
                    [-77101],
                    811,
                    "OPEN",
                    title="[Environment] Zero server requests reached server",
                )
                sync_mod._record_issue_cache(
                    cache_p,
                    "saverchenkov/EvoMu",
                    [-77102, real_comp],
                    812,
                    "OPEN",
                    title="[Client Python] KeyError in walletPanel.py",
                )
                self.assertEqual(
                    sync_mod.find_existing_issue(
                        "saverchenkov/EvoMu", -77102, cache_file=cache_p, bundle=real_bundle
                    ),
                    (812, "OPEN"),
                )
                self.assertEqual(
                    sync_mod.find_existing_issue(
                        "saverchenkov/EvoMu", -77101, cache_file=cache_p, bundle=env_bundle
                    ),
                    (811, "OPEN"),
                )

        # 2. BF-R2-02: Rendered Flight Recorder table parser ignores headers/separators/other tables
        # and hydrates compacted "<omitted: ...>" metadata in _search_open_rpc_issue_fallback.
        long_trace = (
            "Traceback (most recent call last):\n"
            + "".join(f'  File "market/frame_{idx}.py", line {idx + 10}, in Step{idx}\n' for idx in range(14))
            + "ServerException: OrderRejected\n"
        )
        rpc_bundle = _make_crash_bundle(
            stack_hash=-77201,
            trace=long_trace,
            extra={
                "report_source": "f12_manual",
                "server_request_count": 5,
                "gateway_request_count": 5,
                "manual_report": {
                    "category_id": "market",
                    "category_name": "protocol_error",
                    "title": "Market buy failed",
                    "description": (
                        "Summary table before flight recorder:\n"
                        "| Key | Value |\n"
                        "| --- | --- |\n"
                        "| FakeSvc | FakeMethod |\n"
                    ),
                },
                "flight_recorder": [
                    {
                        "offset_s": -0.5,
                        "service": "marketProxy",
                        "method": "PlaceBuyOrder",
                        "latency_ms": 42.0,
                        "status": "ERR(ServerException('OrderRejected'))",
                    }
                ],
            },
        )
        rendered_compact = sync_mod._render_markdown_issue(
            rpc_bundle, occurrences=1, compact_raw_json=True, sanitize=False
        )
        parsed_fr, parsed_tb, _ = sync_mod._extract_failing_rpc_summary_from_rendered_body(rendered_compact)
        self.assertEqual(
            [(r.get("service"), r.get("method")) for r in parsed_fr],
            [("marketProxy", "PlaceBuyOrder")],
        )
        self.assertIn("OrderRejected", parsed_tb)
        fallback_open = [
            {
                "number": 920,
                "state": "OPEN",
                "title": "[Bug Report][market] Market buy failed",
                "body": rendered_compact,
            }
        ]
        rpc_id = sync_mod._extract_failing_rpc_identity(rpc_bundle)
        self.assertIsNotNone(rpc_id)
        with mock.patch.object(sync_mod.subprocess, "run", return_value=mock.MagicMock(stdout=json.dumps(fallback_open))):
            self.assertEqual(
                sync_mod._search_open_rpc_issue_fallback("saverchenkov/EvoMu", rpc_id),
                (920, "OPEN", "[Bug Report][market] Market buy failed"),
            )

        # 3. BF-R2-03: Title with concrete exception class but empty detail continues scanning action_error/summary.
        empty_title_detail_bundle = {
            "report_source": "f12_manual",
            "subsystem": "station",
            "kind": "protocol_error",
            "title": "[Bug Report][station] stationSvc.Dock failed with ServerException('')",
            "action_error": "stationSvc.Dock: ServerException('StationTooFarFromGate')",
            "manual_report": {
                "category_id": "station",
                "category_name": "protocol_error",
                "title": "[Bug Report][station] stationSvc.Dock failed with ServerException('')",
            },
        }
        extracted_rpc = sync_mod._extract_failing_rpc_identity(empty_title_detail_bundle)
        self.assertEqual(
            extracted_rpc,
            ("stationsvc", "dock", "ServerException", "stationtoofarfromgate"),
        )

    def test_r4_rpc_prose_upgrade_and_manual_semantic_environment_isolation(self):
        # 1. BF-R3-03: Upgrading from fallback_cls clears stale fallback prose, and action_error upgrades class+detail together.
        prose_title_bundle = {
            "report_source": "f12_manual",
            "subsystem": "station",
            "kind": "protocol_error",
            "title": "[Bug Report][station] stationSvc.Dock: dock failed unexpectedly",
            "action_error": "stationSvc.Dock: UserError('OutsideDockingPerimeter')",
            "manual_report": {
                "category_id": "station",
                "category_name": "protocol_error",
                "title": "[Bug Report][station] stationSvc.Dock: dock failed unexpectedly",
            },
        }
        self.assertEqual(
            sync_mod._extract_failing_rpc_identity(prose_title_bundle),
            ("stationsvc", "dock", "UserError", "outsidedockingperimeter"),
        )

        mismatched_cls_bundle = {
            "report_source": "f12_manual",
            "subsystem": "station",
            "kind": "protocol_error",
            "title": "[Bug Report][station] stationSvc.Dock failed with RuntimeError('')",
            "action_error": "stationSvc.Dock: ServerException('DockingDenied')",
            "manual_report": {
                "category_id": "station",
                "category_name": "protocol_error",
                "title": "[Bug Report][station] stationSvc.Dock failed with RuntimeError('')",
            },
        }
        self.assertEqual(
            sync_mod._extract_failing_rpc_identity(mismatched_cls_bundle),
            ("stationsvc", "dock", "ServerException", "dockingdenied"),
        )

        desc_mismatch_only = {
            "report_source": "f12_manual",
            "subsystem": "station",
            "kind": "protocol_error",
            "title": "[Bug Report][station] stationSvc.Dock failed with RuntimeError('')",
            "manual_report": {
                "category_id": "station",
                "category_name": "protocol_error",
                "title": "[Bug Report][station] stationSvc.Dock failed with RuntimeError('')",
                "description": "ValueError('unrelated inner validation detail')",
            },
        }
        self.assertEqual(
            sync_mod._extract_failing_rpc_identity(desc_mismatch_only),
            ("stationsvc", "dock", "RuntimeError", ""),
        )

        # 2. BF-R3-04: Manual semantic dedup rejects [Environment] faults and skips OPEN [Environment] candidates + manual_recent.
        env_manual_bundle = {
            "schema_version": 1,
            "report_source": "f12_manual",
            "stack_hash": -77301,
            "stack_key": "playtester:neocom:ui_state_desync",
            "subsystem": "neocom",
            "kind": "ui_state_desync",
            "title": "Skill queue panel stayed blank after click",
            "trace": "",
            "handshake": {"client_boot_build": 9999999, "server_build": 3698585, "build_mismatch": True},
            "manual_report": {
                "category_id": "neocom",
                "category_name": "ui_state_desync",
                "title": "Skill queue panel stayed blank after click",
                "description": "UI remained blank",
            },
            "session": {"character_id": 90000001},
        }
        real_manual_bundle = {
            "schema_version": 1,
            "report_source": "f12_manual",
            "stack_hash": -77302,
            "stack_key": "playtester:neocom:ui_state_desync",
            "subsystem": "neocom",
            "kind": "ui_state_desync",
            "title": "Skill queue panel stayed blank after click",
            "trace": "",
            "server_request_count": 5,
            "gateway_request_count": 5,
            "manual_report": {
                "category_id": "neocom",
                "category_name": "ui_state_desync",
                "title": "Skill queue panel stayed blank after click",
                "description": "UI remained blank",
            },
            "session": {"character_id": 90000001},
        }
        self.assertIsNone(sync_mod._bundle_manual_semantic_sig(env_manual_bundle))
        real_sig = sync_mod._bundle_manual_semantic_sig(real_manual_bundle)
        self.assertIsNotNone(real_sig)

        mixed_open_manual = [
            {
                "number": 931,
                "state": "OPEN",
                "title": "[Environment] Client/server build mismatch (client=9999999, server=3698585)",
                "body": (
                    "**Environment Fault:** `build_mismatch` (`env:build_mismatch`)\n"
                    "**Category:** `ui_state_desync` (`neocom`)\n\n"
                    "Skill queue panel stayed blank after click"
                ),
            },
            {
                "number": 932,
                "state": "OPEN",
                "title": "[Bug Report][neocom] Skill queue panel stayed blank after click",
                "body": (
                    "**Category:** `ui_state_desync` (`neocom`)\n\n"
                    "<details>\n<summary><b>🔍 Raw Session &amp; Diagnostics Metadata</b></summary>\n\n"
                    "```json\n{}\n```\n</details>"
                ),
            },
        ]
        with mock.patch.object(sync_mod.subprocess, "run", return_value=mock.MagicMock(stdout=json.dumps(mixed_open_manual[:1]))):
            self.assertIsNone(sync_mod._search_open_manual_semantic_issue("saverchenkov/EvoMu", real_sig))
        with mock.patch.object(sync_mod.subprocess, "run", return_value=mock.MagicMock(stdout=json.dumps(mixed_open_manual))):
            self.assertEqual(sync_mod._search_open_manual_semantic_issue("saverchenkov/EvoMu", real_sig), (932, "OPEN"))

        with tempfile.TemporaryDirectory() as td:
            cache_p = Path(td) / "issue_cache.json"
            fake_gh_env_man = FakeGitHubCLI()
            with mock.patch.object(sync_mod, "check_gh_installed", return_value=True), mock.patch.object(
                sync_mod.subprocess, "run", side_effect=fake_gh_env_man
            ):
                num_env = sync_mod.create_or_update_issue(
                    "saverchenkov/EvoMu", env_manual_bundle, cache_file=cache_p
                )
                num_real = sync_mod.create_or_update_issue(
                    "saverchenkov/EvoMu", real_manual_bundle, cache_file=cache_p
                )
            self.assertEqual(len(fake_gh_env_man.created_issues), 2)
            self.assertNotEqual(num_env, num_real)
            cache_data = json.loads(cache_p.read_text(encoding="utf-8"))
            recent_nums = [e.get("number") for e in (cache_data.get("manual_recent") or {}).get("saverchenkov/EvoMu") or []]
            self.assertNotIn(num_env, recent_nums)
            self.assertIn(num_real, recent_nums)


if __name__ == "__main__":
    unittest.main()
