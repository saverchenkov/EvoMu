#!/usr/bin/python3
"""Unit tests for Option 1: Tiered Linux Stage 3 Gate + Bounded Parallel Stage 3 execution."""
import json
import os
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from unittest import mock

TESTS_DIR = os.path.dirname(os.path.abspath(__file__))
SKILL_DIR = os.path.dirname(TESTS_DIR)
SCRIPTS_DIR = os.path.join(SKILL_DIR, "scripts")
REPO_ROOT = os.path.dirname(os.path.dirname(os.path.dirname(SKILL_DIR)))

if SCRIPTS_DIR not in sys.path:
    sys.path.insert(0, SCRIPTS_DIR)

import review_lib as rl  # noqa: E402
import run_review as rr  # noqa: E402


def _write(path, content):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8") as fh:
        fh.write(content)


def _git(cwd, *args):
    proc = subprocess.run(["git", *args], cwd=cwd, capture_output=True, text=True)
    if proc.returncode != 0:
        raise AssertionError("git %s failed (%d): %s\n%s" % (args, proc.returncode, proc.stdout, proc.stderr))
    return proc.stdout.strip()


def _init_server_repo(root, extracted_it=True):
    _git(root, "init", "-b", "main")
    _git(root, "config", "user.email", "tester@example.com")
    _git(root, "config", "user.name", "Tester")
    _write(os.path.join(root, "Cargo.toml"), '[workspace]\nmembers = ["crates/eve-server"]\n')
    _write(os.path.join(root, "crates/eve-server/Cargo.toml"), '[package]\nname = "eve-server"\n')
    _write(os.path.join(root, "crates/eve-server/src/lib.rs"), "pub mod router;\npub mod domain;\n")
    _write(os.path.join(root, "crates/eve-server/src/router/dispatch.rs"), "pub fn dispatch() -> i32 { 1 }\n")
    _write(os.path.join(root, "crates/eve-server/src/domain/fleets.rs"), "pub fn fleet() -> i32 { 1 }\n")
    _write(os.path.join(root, "crates/eve-server/src/system_actor/tick.rs"), "pub fn tick() -> i32 { 1 }\n")
    _write(os.path.join(root, "crates/eve-server/src/services/mining.rs"), "pub fn mine() -> i32 { 1 }\n")
    _write(os.path.join(root, "crates/eve-db/Cargo.toml"), '[package]\nname = "eve-db"\n')
    _write(os.path.join(root, "crates/eve-db/src/tx_engine.rs"), "pub fn tx() -> i32 { 1 }\n")
    _write(os.path.join(root, "crates/eve-db/src/sqlite_store/load.rs"), "pub fn load() -> i32 { 1 }\n")
    _write(os.path.join(root, "crates/eve-destiny/Cargo.toml"), '[package]\nname = "eve-destiny"\n')
    _write(os.path.join(root, "crates/eve-destiny/src/ballpark.rs"), "pub fn step() -> i32 { 1 }\n")
    _write(os.path.join(root, "crates/eve-proto/Cargo.toml"), '[package]\nname = "eve-proto"\n')
    _write(os.path.join(root, "crates/eve-proto/src/marshal.rs"), "pub fn decode() -> i32 { 1 }\n")
    _write(os.path.join(root, "crates/eve-testkit/Cargo.toml"), '[package]\nname = "eve-testkit"\n')
    _write(os.path.join(root, "crates/eve-testkit/src/lib.rs"), "pub fn helper() {}\n")
    if extracted_it:
        _write(os.path.join(root, "crates/eve-server-it/Cargo.toml"), '[package]\nname = "eve-server-it"\n')
        _write(os.path.join(root, "crates/eve-server-it/tests/it/main.rs"), "mod alpha;\n")
    else:
        _write(os.path.join(root, "crates/eve-server/tests/it/main.rs"), "mod alpha;\n")
    _git(root, "add", ".")
    _git(root, "commit", "-m", "initial")
    base = _git(root, "rev-parse", "HEAD")
    _git(root, "update-ref", "refs/remotes/origin/main", base)
    return base


class TestTieredLinuxGate(unittest.TestCase):
    def test_exact_20_core_critical_paths_live_verified_and_exact_file_a_m_d(self):
        # 1. Inventory matches exact 20 Architect core critical paths (17 exact + 3 dir prefixes)
        self.assertEqual(len(rr.CORE_CRITICAL_EXACT_PATHS), 17)
        self.assertEqual(len(rr.CORE_CRITICAL_DIR_PREFIXES), 3)
        self.assertEqual(len(rr.CORE_CRITICAL_EXACT_PATHS) + len(rr.CORE_CRITICAL_DIR_PREFIXES), 20)
        for rel in rr.CORE_CRITICAL_EXACT_PATHS:
            self.assertTrue(os.path.isfile(os.path.join(REPO_ROOT, rel)), "Missing core exact path: %s" % rel)
        for pfx in rr.CORE_CRITICAL_DIR_PREFIXES:
            self.assertTrue(os.path.isdir(os.path.join(REPO_ROOT, pfx)), "Missing core dir prefix: %s" % pfx)

        # 2. Parser matches A, M, D on exact core files
        ns_amd = (
            "M\tcrates/eve-db/src/tx_engine.rs\n"
            "A\tcrates/eve-proto/src/marshal.rs\n"
            "D\tcrates/eve-server/src/macho_listener.rs\n"
            "M\tcrates/eve-server/src/services/mining.rs\n"
        )
        self.assertEqual(
            rr._parse_core_critical_name_status(ns_amd),
            [
                "crates/eve-db/src/tx_engine.rs",
                "crates/eve-proto/src/marshal.rs",
                "crates/eve-server/src/macho_listener.rs",
            ],
        )

        # 3. End-to-end git detection for M, D, A on exact core files
        with tempfile.TemporaryDirectory() as tmp:
            base = _init_server_repo(tmp)
            # Modify exact core file
            _git(tmp, "checkout", "-b", "feat/mod-core", base)
            _write(os.path.join(tmp, "crates/eve-db/src/tx_engine.rs"), "pub fn tx() -> i32 { 2 }\n")
            _git(tmp, "add", ".")
            _git(tmp, "commit", "-m", "modify tx_engine")
            self.assertEqual(rr.detect_core_critical_triggers(tmp, base), ["crates/eve-db/src/tx_engine.rs"])

            # Delete exact core file
            _git(tmp, "checkout", "-b", "feat/del-core", base)
            _git(tmp, "rm", "crates/eve-proto/src/marshal.rs")
            _git(tmp, "commit", "-m", "delete marshal")
            self.assertEqual(rr.detect_core_critical_triggers(tmp, base), ["crates/eve-proto/src/marshal.rs"])

            # Add exact core file
            _git(tmp, "checkout", "-b", "feat/add-core", base)
            _write(os.path.join(tmp, "crates/eve-db/src/lock_rank.rs"), "pub fn rank() {}\n")
            _git(tmp, "add", ".")
            _git(tmp, "commit", "-m", "add lock_rank")
            self.assertEqual(rr.detect_core_critical_triggers(tmp, base), ["crates/eve-db/src/lock_rank.rs"])

    def test_dir_prefix_matches_and_test_only_exclusion(self):
        with tempfile.TemporaryDirectory() as tmp:
            base = _init_server_repo(tmp)

            # 1. Production edits/adds under all 3 core dir prefixes trigger
            for branch, rel in (
                ("feat/sqlite-store", "crates/eve-db/src/sqlite_store/new_table.rs"),
                ("feat/system-actor", "crates/eve-server/src/system_actor/tick.rs"),
                ("feat/domain", "crates/eve-server/src/domain/fleets.rs"),
            ):
                _git(tmp, "checkout", "-b", branch, base)
                _write(os.path.join(tmp, rel), "pub fn changed() -> i32 { 42 }\n")
                _git(tmp, "add", ".")
                _git(tmp, "commit", "-m", "edit %s" % rel)
                self.assertEqual(rr.detect_core_critical_triggers(tmp, base), [rel])

            # 2. Test-only files under all 3 core dir prefixes stay exempt (fast scoped tier)
            _git(tmp, "checkout", "-b", "feat/core-tests-only", base)
            test_only_paths = (
                "crates/eve-db/src/sqlite_store/load_tests.rs",
                "crates/eve-db/src/sqlite_store/load_unit_tests.rs",
                "crates/eve-db/src/sqlite_store/load_test.rs",
                "crates/eve-db/src/sqlite_store/tests.rs",
                "crates/eve-db/src/sqlite_store/tests/helper.rs",
                "crates/eve-server/src/system_actor/tick_tests.rs",
                "crates/eve-server/src/domain/parity_tests.rs",
                "crates/eve-server/src/domain/tests/extra.rs",
            )
            for rel in test_only_paths:
                _write(os.path.join(tmp, rel), "#[test] fn t() {}\n")
            _git(tmp, "add", ".")
            _git(tmp, "commit", "-m", "add test-only files in core dirs")
            self.assertEqual(rr.detect_core_critical_triggers(tmp, base), [])

            # 3. Similar-prefix non-core directories do NOT trigger
            _git(tmp, "checkout", "-b", "feat/similar-noncore", base)
            _write(os.path.join(tmp, "crates/eve-server/src/domain_helpers/util.rs"), "pub fn u() {}\n")
            _write(os.path.join(tmp, "crates/eve-db/src/sqlite_store_v2/util.rs"), "pub fn u() {}\n")
            _git(tmp, "add", ".")
            _git(tmp, "commit", "-m", "similar non-core dirs")
            self.assertEqual(rr.detect_core_critical_triggers(tmp, base), [])

    def test_r100_byte_identical_rename_exempt_and_r99_modified_rename_triggers(self):
        # 1. Direct parser check: R100 exempt, R099/R99 and C100 trigger
        self.assertEqual(
            rr._parse_core_critical_name_status(
                "R100\tcrates/eve-server/src/domain/fleets.rs\tcrates/eve-domain/src/fleets.rs\n"
                "R100\tcrates/eve-db/src/tx_engine.rs\tcrates/eve-db-tx/src/tx_engine.rs\n"
            ),
            [],
        )
        self.assertEqual(
            rr._parse_core_critical_name_status(
                "R099\tcrates/eve-server/src/domain/fleets.rs\tcrates/eve-domain/src/fleets.rs\n"
            ),
            ["crates/eve-server/src/domain/fleets.rs"],
        )
        self.assertEqual(
            rr._parse_core_critical_name_status(
                "R99\tcrates/eve-db/src/tx_engine.rs\tcrates/eve-db-tx/src/tx_engine.rs\n"
            ),
            ["crates/eve-db/src/tx_engine.rs"],
        )
        self.assertEqual(
            rr._parse_core_critical_name_status(
                "C100\tcrates/eve-server/src/services/mining.rs\tcrates/eve-server/src/domain/mining.rs\n"
            ),
            ["crates/eve-server/src/domain/mining.rs"],
        )

        # 2. Real git repo: byte-identical `git mv` -> R100 -> exempt!
        with tempfile.TemporaryDirectory() as tmp:
            base = _init_server_repo(tmp)
            # Make fleets.rs large enough that a 1-line tweak is ~99% similar (R99 under default -M)
            big_body = "".join("pub fn f_%03d() -> i32 { %d }\n" % (i, i) for i in range(120))
            _write(os.path.join(tmp, "crates/eve-server/src/domain/fleets.rs"), big_body)
            _git(tmp, "add", ".")
            _git(tmp, "commit", "-m", "seed large fleets.rs")
            base2 = _git(tmp, "rev-parse", "HEAD")
            _git(tmp, "update-ref", "refs/remotes/origin/main", base2)

            # Pure byte-identical crate-split move (`R100`)
            _git(tmp, "checkout", "-b", "feat/split-r100", base2)
            os.makedirs(os.path.join(tmp, "crates/eve-domain/src"), exist_ok=True)
            _git(tmp, "mv", "crates/eve-server/src/domain/fleets.rs", "crates/eve-domain/src/fleets.rs")
            _git(tmp, "commit", "-m", "move fleets byte-identically")
            self.assertEqual(rr.detect_core_critical_triggers(tmp, base2), [])

            # Modified rename (`R99` / 1 byte changed) -> git diff -M100% splits into D+A -> triggers!
            _git(tmp, "checkout", "-b", "feat/split-r99", base2)
            os.makedirs(os.path.join(tmp, "crates/eve-domain/src"), exist_ok=True)
            _git(tmp, "mv", "crates/eve-server/src/domain/fleets.rs", "crates/eve-domain/src/fleets.rs")
            _write(os.path.join(tmp, "crates/eve-domain/src/fleets.rs"), big_body + "// 1-line edit\n")
            _git(tmp, "add", ".")
            _git(tmp, "commit", "-m", "move fleets with 1-line edit")
            self.assertEqual(
                rr.detect_core_critical_triggers(tmp, base2),
                ["crates/eve-server/src/domain/fleets.rs"],
            )

            # Mixed commit: 1 R100 move + 1 M on another core file -> triggers on the M file
            _git(tmp, "checkout", "-b", "feat/split-mixed", base2)
            os.makedirs(os.path.join(tmp, "crates/eve-domain/src"), exist_ok=True)
            _git(tmp, "mv", "crates/eve-server/src/domain/fleets.rs", "crates/eve-domain/src/fleets.rs")
            _write(os.path.join(tmp, "crates/eve-db/src/tx_engine.rs"), "pub fn tx() -> i32 { 99 }\n")
            _git(tmp, "add", ".")
            _git(tmp, "commit", "-m", "r100 move plus core edit")
            self.assertEqual(
                rr.detect_core_critical_triggers(tmp, base2),
                ["crates/eve-db/src/tx_engine.rs"],
            )

            # Follow-up non-core commit after an earlier core commit on the same unmerged branch
            # MUST still trigger even when `base` points to the intermediate commit (no bypass!).
            inter_sha = _git(tmp, "rev-parse", "HEAD")
            _write(os.path.join(tmp, "crates/eve-server/src/services/mining.rs"), "pub fn mine() -> i32 { 2 }\n")
            _git(tmp, "add", ".")
            _git(tmp, "commit", "-m", "follow-up non-core tweak")
            self.assertEqual(
                rr.detect_core_critical_triggers(tmp, inter_sha),
                ["crates/eve-db/src/tx_engine.rs"],
            )

    def test_non_core_path_stays_scoped_and_trunk_ahead_does_not_false_trigger(self):
        with tempfile.TemporaryDirectory() as tmp:
            base = _init_server_repo(tmp)
            # Create a non-core branch from `base`
            _git(tmp, "checkout", "-b", "feat/mining-only", base)
            _write(os.path.join(tmp, "crates/eve-server/src/services/mining.rs"), "pub fn mine() -> i32 { 7 }\n")
            _git(tmp, "add", ".")
            _git(tmp, "commit", "-m", "non-core mining tweak")
            feat_head = _git(tmp, "rev-parse", "HEAD")

            # Advance `main` & `origin/main` with a core-critical commit
            _git(tmp, "checkout", "main")
            _write(os.path.join(tmp, "crates/eve-server/src/router/dispatch.rs"), "pub fn dispatch() -> i32 { 99 }\n")
            _git(tmp, "add", ".")
            _git(tmp, "commit", "-m", "trunk core commit")
            trunk_head = _git(tmp, "rev-parse", "HEAD")
            _git(tmp, "update-ref", "refs/remotes/origin/main", trunk_head)

            # Checking our non-core branch against `origin/main` MUST NOT falsely trigger!
            _git(tmp, "checkout", "feat/mining-only")
            self.assertEqual(rr.detect_core_critical_triggers(tmp, "origin/main", head=feat_head), [])

            # Non-core run_tests stays on scoped tier on both Mac and Linux
            sdir = os.path.join(tmp, ".evomu-reviews")
            os.makedirs(sdir, exist_ok=True)
            derived_scoped = [["cargo", "test", "-p", "eve-server", "--lib", "mining"]]

            def fake_sh(cmd, cwd, env=None, timeout=None):
                if "--list" in cmd:
                    return 0, "mining::t1: test\n\n1 test, 0 benchmarks\n"
                return 0, "test mining::t1 ... ok\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured\n"

            for is_lin in (False, True):
                with mock.patch.object(rr, "_is_linux", return_value=is_lin), \
                     mock.patch.object(rr, "_stage3_parallel_workers", return_value=1), \
                     mock.patch.object(rr, "_acquire_cargo_test_slot", return_value=None), \
                     mock.patch.object(rr, "derive_affected_test_commands", return_value=derived_scoped), \
                     mock.patch.object(rr, "sh", side_effect=fake_sh):
                    txt, meta = rr.run_tests(tmp, sdir, 60, base="origin/main", compile_prechecked=True)
                self.assertEqual(meta["exit"], 0)
                self.assertEqual(meta["test_tier"], "scoped")
                self.assertTrue(meta["scoped"])
                self.assertEqual(meta["core_critical_triggers"], [])
                self.assertIn("executed=yes (scoped)", txt)

    def test_linux_core_full_command_planning_and_exact_two_tooling_exceptions(self):
        for extracted_it, expected_pkg in ((True, "eve-server-it"), (False, "eve-server")):
            with tempfile.TemporaryDirectory() as tmp:
                base = _init_server_repo(tmp, extracted_it=extracted_it)
                _git(tmp, "checkout", "-b", "feat/core-multi", base)
                _write(os.path.join(tmp, "crates/eve-db/src/tx_engine.rs"), "pub fn tx() -> i32 { 2 }\n")
                _write(os.path.join(tmp, "crates/eve-destiny/src/ballpark.rs"), "pub fn step() -> i32 { 2 }\n")
                _write(os.path.join(tmp, "crates/eve-proto/src/marshal.rs"), "pub fn decode() -> i32 { 2 }\n")
                _write(os.path.join(tmp, "crates/eve-server/src/router/dispatch.rs"), "pub fn dispatch() -> i32 { 2 }\n")
                _git(tmp, "add", ".")
                _git(tmp, "commit", "-m", "touch multiple core crates")

                with mock.patch.object(rr, "_is_linux", return_value=True), \
                     mock.patch.object(rr, "_review_build_jobs", return_value=32):
                    cmds_linux = rr.derive_core_full_test_commands(tmp, base, "cargo")

                self.assertEqual(
                    cmds_linux,
                    [
                        ["cargo", "test", "-j", "32", "-p", "eve-server", "--lib", "--no-fail-fast"],
                        ["cargo", "test", "-j", "32", "-p", "eve-server", "--bins", "--no-fail-fast"],
                        [
                            "cargo", "test", "-j", "32", "-p", expected_pkg, "--test", "it", "--no-fail-fast",
                            "--",
                            "--skip", "system::test_phase_t_t3_fuzz_targets_and_corpus_replay",
                            "--skip", "system::test_phase_t_t5_coverage_and_mutation_tooling",
                        ],
                        ["cargo", "test", "-j", "32", "-p", expected_pkg, "--test", "abyssal_real_client_sync", "--no-fail-fast"],
                        ["cargo", "test", "-j", "32", "-p", "eve-db", "--lib", "--tests", "--no-fail-fast"],
                        ["cargo", "test", "-j", "32", "-p", "eve-destiny", "--lib", "--tests", "--no-fail-fast"],
                        ["cargo", "test", "-j", "32", "-p", "eve-proto", "--lib", "--tests", "--no-fail-fast"],
                        [
                            "cargo", "test", "-j", "32", "-p", "eve-testkit", "--test",
                            "property_coverage_suite", "test_t5_server_dispatch_and_quasar_gateway_routing",
                        ],
                    ],
                )
                # Verify untouched non-server crates are NOT added, and ONLY the 2 exact tooling tests are skipped
                self.assertFalse(any("eve-sde" in c for c in cmds_linux))
                it_cmd = cmds_linux[2]
                skips = [it_cmd[i + 1] for i in range(len(it_cmd) - 1) if it_cmd[i] == "--skip"]
                self.assertEqual(skips, list(rr.LINUX_HOST_TOOLING_IT_SKIP_TESTS))
                self.assertEqual(len(skips), 2)

                # Non-Linux planning omits the Linux-only host-tooling skips
                with mock.patch.object(rr, "_is_linux", return_value=False), \
                     mock.patch.object(rr, "_review_build_jobs", return_value=4):
                    cmds_non_linux = rr.derive_core_full_test_commands(tmp, base, "cargo")
                self.assertNotIn("--skip", cmds_non_linux[2])

                # Both full --lib and full --test it remain shardable via `_parse_eve_server_shard_cmd`
                parsed_lib = rr._parse_eve_server_shard_cmd(cmds_linux[0])
                parsed_it = rr._parse_eve_server_shard_cmd(cmds_linux[2])
                self.assertIsNotNone(parsed_lib)
                self.assertIsNotNone(parsed_it)
                self.assertEqual(parsed_lib[3], rr.EVE_SERVER_LIB_SHARD_SIZE)
                self.assertEqual(parsed_it[3], rr.EVE_SERVER_IT_SHARD_SIZE)
                self.assertEqual(
                    parsed_it[1],
                    [
                        "--skip", "system::test_phase_t_t3_fuzz_targets_and_corpus_replay",
                        "--skip", "system::test_phase_t_t5_coverage_and_mutation_tooling",
                    ],
                )

                # All 22 sentinel canaries are expected for core_full
                expected_canaries = rr._expected_sentinel_canaries_for_cmds(cmds_linux, core_full=True)
                self.assertEqual(
                    expected_canaries,
                    list(rr.SENTINEL_IT_CANARY_TESTS) + list(rr.SENTINEL_LIB_CANARY_TESTS),
                )

    def test_non_linux_mac_fails_closed_zero_cargo_and_external_report_enforcement(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo = os.path.realpath(os.path.join(tmp, "repo"))
            os.makedirs(repo)
            base = _init_server_repo(repo, extracted_it=True)
            _git(repo, "checkout", "-b", "feat/core-tx", base)
            _write(os.path.join(repo, "crates/eve-db/src/tx_engine.rs"), "pub fn tx() -> i32 { 2 }\n")
            _git(repo, "add", ".")
            _git(repo, "commit", "-m", "touch tx_engine")
            head = _git(repo, "rev-parse", "HEAD")

            sdir = os.path.join(repo, ".evomu-reviews")
            ctx = os.path.join(sdir, "ctx")
            os.makedirs(ctx, exist_ok=True)

            # 1. Direct `run_tests` on Mac fails closed with 0 cargo calls and 0 slot acquisitions
            with mock.patch.object(rr, "_is_linux", return_value=False), \
                 mock.patch.object(rr, "_acquire_cargo_test_slot", side_effect=AssertionError("no cargo slot on Mac")), \
                 mock.patch.object(rr, "sh", side_effect=AssertionError("no cargo sh on Mac")):
                txt, meta = rr.run_tests(repo, sdir, 60, base=base)
            self.assertEqual(meta["exit"], 3)
            self.assertEqual(meta["passed"], 0)
            self.assertEqual(meta["failed"], 0)
            self.assertTrue(meta["infra_error"])
            self.assertTrue(meta["linux_gate_required"])
            self.assertEqual(meta["test_tier"], "core_full_required_linux")
            self.assertEqual(meta["core_critical_triggers"], ["crates/eve-db/src/tx_engine.rs"])
            self.assertIn("BLOCKED_LINUX_CORE_GATE_REQUIRED", txt)
            self.assertIn("the Linux build host", txt)
            self.assertIn("--external-test-report", txt)

            so = {"verdict": "PASS", "summary": "ok", "blocking_findings": [], "report_markdown": "body"}
            v, _, _ = rr._evaluate_post_review_test_gate(repo, base, head, ctx, txt, meta, "PASS", so, state_path="")
            self.assertEqual(v, "ERROR")
            self.assertEqual(rr.EXIT.get(v, 3), 3)

            # 2. End-to-end `main()` on Mac WITHOUT --external-test-report fails closed before Step 0 / LLM
            old_cwd = os.getcwd()
            try:
                os.chdir(repo)
                with mock.patch.object(rr, "_is_linux", return_value=False), \
                     mock.patch.object(sys, "argv", ["run_review.py", "--in-place", "--no-auto-audit", "--base", base]), \
                     mock.patch.object(rr, "run_compile_precheck", side_effect=AssertionError("no local cargo")), \
                     mock.patch.object(rr, "TestRun", side_effect=AssertionError("no local TestRun")), \
                     mock.patch.object(rr, "launch_reviewer", side_effect=AssertionError("no LLM burn")):
                    rc_blocked = rr.main()
            finally:
                os.chdir(old_cwd)
            self.assertEqual(rc_blocked, 3)
            self.assertEqual(rl.load_state(repo).get("reviews", []), [])

            # 3. End-to-end `main()` on Mac WITH a *scoped* --external-test-report is REJECTED (exit 3)
            all_canaries = list(rr.SENTINEL_IT_CANARY_TESTS) + list(rr.SENTINEL_LIB_CANARY_TESTS)
            canary_lines = "".join("test %s ... ok\n" % c for c in all_canaries)
            raw_ok = (
                canary_lines
                + "test result: ok. %d passed; 0 failed; 0 ignored; 0 measured\n" % len(all_canaries)
            )

            def _make_ext(fname, extra_meta):
                p = os.path.join(tmp, fname)
                meta_doc = {
                    "exit": 0,
                    "santa_blocks": 0,
                    "passed": len(all_canaries),
                    "failed": 0,
                    "killed": False,
                    "scoped": True,
                    "compile_error": False,
                    "infra_error": False,
                    "non_test_failure": False,
                }
                meta_doc.update(extra_meta)
                _write(
                    p,
                    json.dumps({
                        "host": "Linux build host",
                        "branch": "feat/core-tx",
                        "expected_sha": head,
                        "verified_sha": head,
                        "base_sha": base,
                        "infra_error": False,
                        "stage2": {"no_default_features_rc": 0, "workspace_tests_check_rc": 0},
                        "affected_tests": [raw_ok, meta_doc],
                    }),
                )
                return p

            rep_scoped = _make_ext("ext_scoped.json", {"test_tier": "scoped", "scoped": True})
            old_cwd = os.getcwd()
            try:
                os.chdir(repo)
                with mock.patch.object(rr, "_is_linux", return_value=False), \
                     mock.patch.object(
                         sys, "argv",
                         ["run_review.py", "--in-place", "--no-auto-audit", "--base", base, "--external-test-report", rep_scoped],
                     ), \
                     mock.patch.object(rr, "launch_reviewer", side_effect=AssertionError("scoped ext must fail before LLM")):
                    rc_scoped_rej = rr.main()
            finally:
                os.chdir(old_cwd)
            self.assertEqual(rc_scoped_rej, 3)

            # 4. End-to-end `main()` on Mac WITH a valid `core_full` --external-test-report SUCCEEDS (exit 0)
            rep_core_full = _make_ext(
                "ext_core_full.json",
                {"test_tier": "core_full", "scoped": True, "core_critical_triggers": ["crates/eve-db/src/tx_engine.rs"]},
            )

            def _fake_parity(_r, _sd, ctx_dir, assume_tests_pass=False, out_name="parity.json", md_name="parity.md"):
                pdoc = {"summary": {"percent_closed": 99.0, "closed_rows": 10, "total_rows": 10, "complete": False}, "rows": {}}
                _write(os.path.join(ctx_dir, out_name), json.dumps(pdoc))
                _write(os.path.join(ctx_dir, md_name), "# Parity\n")
                return pdoc["summary"], "# Parity\n"

            def _fake_launch(*_a, **_kw):
                return (
                    "PASS",
                    {
                        "verdict": "PASS",
                        "summary": "verified on Linux core_full",
                        "blocking_findings": [],
                        "claims_assessment": [],
                        "open_findings_status": [],
                        "report_markdown": "# OK\n",
                    },
                    "conv-core-ok",
                    "gemini-pro-next",
                )

            orig_sh = rr.sh

            def _fast_metrics_sh(cmd, cwd, env=None, timeout=None):
                if cmd and os.path.basename(cmd[0]).startswith("python") and len(cmd) >= 2 and "/metrics/" in cmd[1]:
                    return 0, "(mocked metric)\n"
                return orig_sh(cmd, cwd, env=env, timeout=timeout)

            old_cwd = os.getcwd()
            try:
                os.chdir(repo)
                with mock.patch.object(rr, "_is_linux", return_value=False), \
                     mock.patch.object(
                         sys, "argv",
                         ["run_review.py", "--in-place", "--no-auto-audit", "--base", base, "--external-test-report", rep_core_full],
                     ), \
                     mock.patch.dict(os.environ, {"EVOMU_REVIEW_NO_CARRY": "1"}), \
                     mock.patch.object(rr, "sh", side_effect=_fast_metrics_sh), \
                     mock.patch.object(rr, "run_parity", side_effect=_fake_parity), \
                     mock.patch.object(rr, "launch_reviewer", side_effect=_fake_launch), \
                     mock.patch.object(rr, "run_compile_precheck", side_effect=AssertionError("no local cargo")), \
                     mock.patch.object(rr, "TestRun", side_effect=AssertionError("no local TestRun")), \
                     mock.patch.object(rl, "archive_review"):
                    rc_ok = rr.main()
            finally:
                os.chdir(old_cwd)
            self.assertEqual(rc_ok, 0)
            rec = rl.load_state(repo)["reviews"][-1]
            self.assertEqual(rec["verdict"], "PASS")
            tsum = json.loads(rec["test_summary"])
            self.assertEqual(tsum["test_tier"], "core_full")
            self.assertEqual(tsum["core_critical_triggers"], ["crates/eve-db/src/tx_engine.rs"])

    def test_parallel_stage3_ram_headroom_bounded_concurrency_failure_propagation_and_attest_merge(self):
        # 1. RAM headroom parser & `_stage3_parallel_workers` bounds/fallbacks
        with tempfile.TemporaryDirectory() as tmp:
            mem_ok = os.path.join(tmp, "meminfo_ok")
            _write(mem_ok, "MemTotal:       247000000 kB\nMemAvailable:   188743680 kB\n")  # 180 GiB
            mem_tight = os.path.join(tmp, "meminfo_tight")
            _write(mem_tight, "MemTotal:       247000000 kB\nMemAvailable:    33554432 kB\n")  # exactly 32.0 GiB
            mem_low = os.path.join(tmp, "meminfo_low")
            _write(mem_low, "MemTotal:       247000000 kB\nMemAvailable:    16777216 kB\n")  # 16.0 GiB
            mem_bad = os.path.join(tmp, "meminfo_bad")
            _write(mem_bad, "MemTotal:       247000000 kB\n")

            self.assertAlmostEqual(rr._read_linux_available_ram_gib(mem_ok), 180.0, places=2)
            self.assertAlmostEqual(rr._read_linux_available_ram_gib(mem_tight), 32.0, places=2)
            self.assertIsNone(rr._read_linux_available_ram_gib(mem_bad))
            self.assertIsNone(rr._read_linux_available_ram_gib(os.path.join(tmp, "nonexistent")))

            # Non-Linux ALWAYS returns 1 even when EVOMU_STAGE3_PARALLEL_SHARDS=4
            with mock.patch.object(rr, "_is_linux", return_value=False), \
                 mock.patch.dict(os.environ, {"EVOMU_STAGE3_PARALLEL_SHARDS": "4"}):
                self.assertEqual(rr._stage3_parallel_workers(mem_ok), 1)

            # Linux with > 32 GiB RAM: default 3, honors 2, 1, clamps 99 -> MAX
            clean_env = {k: v for k, v in os.environ.items() if k != "EVOMU_STAGE3_PARALLEL_SHARDS"}
            with mock.patch.object(rr, "_is_linux", return_value=True):
                with mock.patch.dict(os.environ, clean_env, clear=True):
                    self.assertEqual(rr._stage3_parallel_workers(mem_ok), rr.DEFAULT_STAGE3_PARALLEL_SHARDS_LINUX)
                with mock.patch.dict(os.environ, {"EVOMU_STAGE3_PARALLEL_SHARDS": "2"}):
                    self.assertEqual(rr._stage3_parallel_workers(mem_ok), 2)
                with mock.patch.dict(os.environ, {"EVOMU_STAGE3_PARALLEL_SHARDS": "1"}):
                    self.assertEqual(rr._stage3_parallel_workers(mem_ok), 1)
                with mock.patch.dict(os.environ, {"EVOMU_STAGE3_PARALLEL_SHARDS": "99"}):
                    self.assertEqual(rr._stage3_parallel_workers(mem_ok), rr.MAX_STAGE3_PARALLEL_SHARDS)
                # RAM <= 32 GiB or unreadable -> falls back to serial 1
                with mock.patch.dict(os.environ, {"EVOMU_STAGE3_PARALLEL_SHARDS": "3"}):
                    self.assertEqual(rr._stage3_parallel_workers(mem_tight), 1)
                    self.assertEqual(rr._stage3_parallel_workers(mem_low), 1)
                    self.assertEqual(rr._stage3_parallel_workers(mem_bad), 1)
                    self.assertEqual(rr._stage3_parallel_workers(os.path.join(tmp, "missing")), 1)

        # 2. Real multi-threaded parallel execution on Linux `core_full`:
        #    - proves bounded concurrency (max_in_flight == 2, >= 2 overlap)
        #    - proves deterministic log ordering despite reverse finish order
        #    - proves per-shard attest merging & cleanup
        #    - proves 2 exact Linux tooling exceptions are skipped even if returned by mocked --list
        #    - proves single failing shard propagates exit=101 -> FAIL
        with tempfile.TemporaryDirectory() as tmp:
            base = _init_server_repo(tmp, extracted_it=True)
            _git(tmp, "checkout", "-b", "feat/linux-parallel", base)
            _write(os.path.join(tmp, "crates/eve-db/src/tx_engine.rs"), "pub fn tx() -> i32 { 2 }\n")
            _git(tmp, "add", ".")
            _git(tmp, "commit", "-m", "touch tx_engine")

            sdir = os.path.join(tmp, ".evomu-reviews")
            attest_dir = os.path.join(sdir, "attest")
            ctx = os.path.join(sdir, "ctx")
            os.makedirs(ctx, exist_ok=True)

            # Build > EVE_SERVER_IT_SHARD_SIZE IT tests (including all IT canaries + the 2 skipped tooling tests)
            it_listed = (
                list(rr.SENTINEL_IT_CANARY_TESTS)
                + list(rr.LINUX_HOST_TOOLING_IT_SKIP_TESTS)
                + ["z_it_mod::t_%03d" % i for i in range(rr.EVE_SERVER_IT_SHARD_SIZE + 5)]
            )
            lib_listed = list(rr.SENTINEL_LIB_CANARY_TESTS) + ["z_lib_mod::t_001"]

            lock = threading.Lock()
            in_flight = 0
            max_in_flight = 0
            barrier = threading.Barrier(2, timeout=5.0)
            barrier_used = False
            executed_chunks = []

            def make_fake_parallel_sh(fail_test_name=None):
                def _fake_sh(cmd, cwd, env=None, timeout=None):
                    nonlocal in_flight, max_in_flight, barrier_used
                    if "--list" in cmd:
                        if "--test" in cmd and "it" in cmd:
                            return 0, "\n".join(n + ": test" for n in it_listed) + "\n\n%d tests, 0 benchmarks\n" % len(it_listed)
                        return 0, "\n".join(n + ": test" for n in lib_listed) + "\n\n%d tests, 0 benchmarks\n" % len(lib_listed)

                    with lock:
                        in_flight += 1
                        if in_flight > max_in_flight:
                            max_in_flight = in_flight
                        use_barrier = not barrier_used and in_flight <= 2
                    if use_barrier:
                        try:
                            barrier.wait()
                            with lock:
                                barrier_used = True
                        except threading.BrokenBarrierError:
                            pass

                    # Reverse timing slightly so later units can finish before earlier units
                    if "--lib" in cmd and "eve-server" in cmd:
                        time.sleep(0.05)

                    try:
                        # Write an attestation record into this worker's EVOMU_PARITY_ATTEST_DIR
                        adir = (env or {}).get("EVOMU_PARITY_ATTEST_DIR")
                        if adir and os.path.isdir(adir):
                            with open(os.path.join(adir, "eve-server.jsonl"), "a", encoding="utf-8") as afh:
                                afh.write(json.dumps({"cmd": cmd[3:7]}) + "\n")

                        if "--exact" in cmd:
                            chunk = cmd[cmd.index("--exact") + 1:]
                            with lock:
                                executed_chunks.append(list(chunk))
                            # Assert the 2 exact Linux tooling exceptions are NEVER in any executed shard!
                            for skip_t in rr.LINUX_HOST_TOOLING_IT_SKIP_TESTS:
                                assert skip_t not in chunk, "Skipped Linux tooling test leaked into shard: %s" % skip_t
                            lines = []
                            n_fail = 0
                            for n in chunk:
                                if fail_test_name and n == fail_test_name:
                                    lines.append("test %s ... FAILED" % n)
                                    n_fail += 1
                                else:
                                    lines.append("test %s ... ok" % n)
                            n_pass = len(chunk) - n_fail
                            status = "FAILED" if n_fail else "ok"
                            lines.append("test result: %s. %d passed; %d failed; 0 ignored; 0 measured" % (status, n_pass, n_fail))
                            return (101 if n_fail else 0), "\n".join(lines) + "\n"

                        if "-p" in cmd and cmd[cmd.index("-p") + 1] == "eve-server" and "--lib" in cmd:
                            lines = ["test %s ... ok" % n for n in lib_listed]
                            lines.append("test result: ok. %d passed; 0 failed; 0 ignored; 0 measured" % len(lib_listed))
                            return 0, "\n".join(lines) + "\n"

                        # abyssal_real_client_sync or eve-db
                        pkg = cmd[cmd.index("-p") + 1]
                        tname = "%s::unit_ok" % pkg.replace("-", "_")
                        return 0, "test %s ... ok\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured\n" % tname
                    finally:
                        with lock:
                            in_flight -= 1

                return _fake_sh

            # 2a. Passing parallel core_full run on Linux (2 workers)
            with mock.patch.object(rr, "_is_linux", return_value=True), \
                 mock.patch.object(rr, "_review_build_jobs", return_value=32), \
                 mock.patch.object(rr, "_stage3_parallel_workers", return_value=2), \
                 mock.patch.object(rr, "_acquire_cargo_test_slot", return_value=None), \
                 mock.patch.object(rr, "sh", side_effect=make_fake_parallel_sh()):
                txt_ok, meta_ok = rr.run_tests(tmp, sdir, 60, attest_dir=attest_dir, base=base, compile_prechecked=True)

            self.assertEqual(meta_ok["exit"], 0, txt_ok)
            self.assertEqual(meta_ok["failed"], 0)
            self.assertEqual(meta_ok["test_tier"], "core_full")
            self.assertEqual(meta_ok["parallel_workers"], 2)
            self.assertEqual(meta_ok["missing_canaries"], [])
            self.assertFalse(meta_ok["infra_error"])
            self.assertIn("executed=yes (core_full)", txt_ok)
            # Bounded parallel concurrency ACTUALLY occurred (2 concurrent workers, never > 2)
            self.assertEqual(max_in_flight, 2)
            # Deterministic output order: eve-server --lib appears before eve-server-it --test it,
            # which appears before abyssal_real_client_sync, which appears before eve-db
            pos_lib = txt_ok.index("-p eve-server --lib")
            pos_it = txt_ok.index("-p eve-server-it --test it")
            pos_aby = txt_ok.index("-p eve-server-it --test abyssal_real_client_sync")
            pos_db = txt_ok.index("-p eve-db --lib --tests")
            self.assertTrue(pos_lib < pos_it < pos_aby < pos_db, "Non-deterministic log order in parallel Stage 3")
            # Attest files merged cleanly & per-unit temp subdirs cleaned up
            merged_attest = os.path.join(attest_dir, "eve-server.jsonl")
            self.assertTrue(os.path.isfile(merged_attest))
            with open(merged_attest, encoding="utf-8") as afh:
                attest_lines = [json.loads(ln) for ln in afh if ln.strip()]
            self.assertGreaterEqual(len(attest_lines), 5)
            self.assertEqual([d for d in os.listdir(attest_dir) if d.startswith("_stage3_unit_")], [])

            # 2b. Single failing shard in parallel execution propagates exit=101 -> FAIL!
            in_flight = 0
            max_in_flight = 0
            barrier = threading.Barrier(2, timeout=5.0)
            barrier_used = False
            failing_test = "z_it_mod::t_124"  # sits in the 2nd IT shard
            with mock.patch.object(rr, "_is_linux", return_value=True), \
                 mock.patch.object(rr, "_review_build_jobs", return_value=32), \
                 mock.patch.object(rr, "_stage3_parallel_workers", return_value=2), \
                 mock.patch.object(rr, "_acquire_cargo_test_slot", return_value=None), \
                 mock.patch.object(rr, "sh", side_effect=make_fake_parallel_sh(fail_test_name=failing_test)):
                txt_fail, meta_fail = rr.run_tests(tmp, sdir, 60, base=base, compile_prechecked=True)
            self.assertEqual(meta_fail["exit"], 101)
            self.assertEqual(meta_fail["failed"], 1)
            self.assertFalse(meta_fail["infra_error"])
            so_fail = {"verdict": "PASS", "summary": "ok", "blocking_findings": [], "report_markdown": "body"}
            v_fail, _, _ = rr._evaluate_post_review_test_gate(
                tmp, base, _git(tmp, "rev-parse", "HEAD"), ctx, txt_fail, meta_fail, "PASS", so_fail, state_path=""
            )
            self.assertEqual(v_fail, "FAIL")

            # 2c. Known-red baseline with `failed_tests: []` subtracts 0 tests (status PASS and status FAIL)
            for status_val, p0_val in (("PASS", None), ("FAIL", {"number": 1668})):
                red_p = os.path.join(tmp, "hourly_state_%s.json" % status_val)
                _write(
                    red_p,
                    json.dumps({
                        "status": status_val,
                        "main_sha": base,
                        "p0_issue": p0_val,
                        "failed_tests": [],
                    }),
                )
                self.assertIsNone(rr._load_eligible_red_main_state(tmp, base, _git(tmp, "rev-parse", "HEAD"), state_path=red_p))
                so_zero = {"verdict": "PASS", "summary": "ok", "blocking_findings": [], "report_markdown": "body"}
                v_zero, _, tm_zero = rr._evaluate_post_review_test_gate(
                    tmp, base, _git(tmp, "rev-parse", "HEAD"), ctx, txt_fail, meta_fail, "PASS", so_zero, state_path=red_p
                )
                self.assertEqual(v_zero, "FAIL")
                self.assertFalse(tm_zero.get("red_main_subtracted"))

    def test_parallel_stage3_missing_canary_compile_abort_and_git_diff_fail_closed(self):
        with tempfile.TemporaryDirectory() as tmp:
            base = _init_server_repo(tmp, extracted_it=True)
            _git(tmp, "checkout", "-b", "feat/edge-guards", base)
            _write(os.path.join(tmp, "crates/eve-db/src/tx_engine.rs"), "pub fn tx() -> i32 { 3 }\n")
            _git(tmp, "add", ".")
            _git(tmp, "commit", "-m", "touch tx_engine")

            sdir = os.path.join(tmp, ".evomu-reviews")
            ctx = os.path.join(sdir, "ctx")
            os.makedirs(ctx, exist_ok=True)

            # 1. Invalid git ref in detect_core_critical_triggers fails closed (RuntimeError + run_tests exit=3)
            with self.assertRaises(RuntimeError):
                rr.detect_core_critical_triggers(tmp, "nonexistent_ref_xyz", head="HEAD")
            with mock.patch.object(rr, "_is_linux", return_value=True), \
                 mock.patch.object(rr, "sh", side_effect=AssertionError("must not run cargo on git diff failure")):
                err_txt, err_meta = rr.run_tests(tmp, sdir, 60, base="nonexistent_ref_xyz")
            self.assertEqual(err_meta["exit"], 3)
            self.assertTrue(err_meta["infra_error"])
            self.assertIn("core critical path diff check failed", err_txt)

            # 2. Missing sentinel canary in parallel core_full -> infra_error=True (ERROR, exit 3)
            dropped_canary = rr.SENTINEL_IT_CANARY_TESTS[0]
            it_without_one = [c for c in rr.SENTINEL_IT_CANARY_TESTS if c != dropped_canary] + [
                "z_it::t_%03d" % i for i in range(rr.EVE_SERVER_IT_SHARD_SIZE + 2)
            ]
            lib_ok = list(rr.SENTINEL_LIB_CANARY_TESTS)

            def fake_sh_missing_canary(cmd, cwd, env=None, timeout=None):
                if "--list" in cmd:
                    if "--test" in cmd and "it" in cmd:
                        return 0, "\n".join(n + ": test" for n in it_without_one) + "\n"
                    return 0, "\n".join(n + ": test" for n in lib_ok) + "\n"
                if "--exact" in cmd:
                    chunk = cmd[cmd.index("--exact") + 1:]
                    return 0, "\n".join("test %s ... ok" % n for n in chunk) + (
                        "\ntest result: ok. %d passed; 0 failed; 0 ignored; 0 measured\n" % len(chunk)
                    )
                if "-p" in cmd and cmd[cmd.index("-p") + 1] == "eve-server" and "--lib" in cmd:
                    return 0, "\n".join("test %s ... ok" % n for n in lib_ok) + (
                        "\ntest result: ok. %d passed; 0 failed; 0 ignored; 0 measured\n" % len(lib_ok)
                    )
                return 0, "test other::t_ok ... ok\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured\n"

            with mock.patch.object(rr, "_is_linux", return_value=True), \
                 mock.patch.object(rr, "_stage3_parallel_workers", return_value=2), \
                 mock.patch.object(rr, "_acquire_cargo_test_slot", return_value=None), \
                 mock.patch.object(rr, "sh", side_effect=fake_sh_missing_canary):
                mc_txt, mc_meta = rr.run_tests(tmp, sdir, 60, base=base, compile_prechecked=True)
            self.assertTrue(mc_meta["infra_error"])
            self.assertEqual(mc_meta["missing_canaries"], [dropped_canary])
            so_mc = {"verdict": "PASS", "summary": "ok", "blocking_findings": [], "report_markdown": "body"}
            v_mc, _, _ = rr._evaluate_post_review_test_gate(
                tmp, base, _git(tmp, "rev-parse", "HEAD"), ctx, mc_txt, mc_meta, "PASS", so_mc, state_path=""
            )
            self.assertEqual(v_mc, "ERROR")

            # 3. Compile failure in parallel mode sets compile_error=True and aborts remaining queued units
            compile_calls = []

            def fake_sh_compile_fail(cmd, cwd, env=None, timeout=None):
                compile_calls.append(list(cmd))
                if "--list" in cmd:
                    return 101, "error[E0308]: mismatched types\nerror: could not compile `eve-server`\n"
                return 0, "test ok ... ok\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured\n"

            with mock.patch.object(rr, "_is_linux", return_value=True), \
                 mock.patch.object(rr, "_stage3_parallel_workers", return_value=2), \
                 mock.patch.object(rr, "_acquire_cargo_test_slot", return_value=None), \
                 mock.patch.object(rr, "sh", side_effect=fake_sh_compile_fail):
                ce_txt, ce_meta = rr.run_tests(tmp, sdir, 60, base=base, compile_prechecked=True)
            self.assertTrue(ce_meta["compile_error"])
            self.assertEqual(ce_meta["exit"], 101)
            self.assertEqual(len(compile_calls), 1, "Compile error on first --list must abort remaining targets")
            self.assertIn("DOES_NOT_COMPILE", ce_txt)

    def test_architect_fixes_external_canary_bypass_strict_superset_threads_renamelimit_and_attest_newline(self):
        all_canaries = list(rr.SENTINEL_IT_CANARY_TESTS) + list(rr.SENTINEL_LIB_CANARY_TESTS)

        with tempfile.TemporaryDirectory() as tmp:
            repo = os.path.realpath(os.path.join(tmp, "repo"))
            os.makedirs(repo)
            base = _init_server_repo(repo, extracted_it=True)

            # --- Fix 1: External report canary union when expected_canaries=[] + contradictory tier guard ---
            _git(repo, "checkout", "-b", "feat/multi-commit-core", base)
            _write(os.path.join(repo, "crates/eve-db/src/tx_engine.rs"), "pub fn tx() -> i32 { 10 }\n")
            _git(repo, "add", ".")
            _git(repo, "commit", "-m", "commit 1: core tx_engine")
            commit1 = _git(repo, "rev-parse", "HEAD")

            # Commit 2 touches ONLY docs (non-Rust), so `git diff commit1...HEAD` has no Rust files
            # (`ext_expected_canaries == []`), yet `detect_core_critical_triggers` widens to trunk merge-base.
            _write(os.path.join(repo, "docs/note.md"), "# Note\n")
            _git(repo, "add", ".")
            _git(repo, "commit", "-m", "commit 2: docs only")
            head = _git(repo, "rev-parse", "HEAD")

            def _write_ext_doc(fname, raw_lines, passed, meta_overrides, rep_base):
                p = os.path.join(tmp, fname)
                meta_doc = {
                    "exit": 0,
                    "santa_blocks": 0,
                    "passed": passed,
                    "failed": 0,
                    "killed": False,
                    "scoped": True,
                    "test_tier": "core_full",
                    "compile_error": False,
                    "infra_error": False,
                    "non_test_failure": False,
                }
                meta_doc.update(meta_overrides)
                _write(
                    p,
                    json.dumps({
                        "host": "Linux build host",
                        "branch": "feat/multi-commit-core",
                        "expected_sha": head,
                        "verified_sha": head,
                        "base_sha": rep_base,
                        "infra_error": False,
                        "stage2": {"no_default_features_rc": 0, "workspace_tests_check_rc": 0},
                        "affected_tests": [
                            "".join(raw_lines)
                            + ("test result: ok. %d passed; 0 failed; 0 ignored; 0 measured\n" % passed),
                            meta_doc,
                        ],
                    }),
                )
                return p

            # 1a. Missing canaries MUST fail even when caller passes `expected_canaries=[]`
            rep_no_canaries = _write_ext_doc(
                "ext_no_canaries.json",
                ["test only_one::t ... ok\n"],
                1,
                {"test_tier": "core_full", "scoped": True},
                commit1,
            )
            with self.assertRaises(ValueError) as cm_nc:
                rr._load_and_validate_external_test_report(
                    rep_no_canaries,
                    head,
                    commit1,
                    expected_canaries=[],
                    require_core_full=True,
                    core_critical_triggers=["crates/eve-db/src/tx_engine.rs"],
                )
            self.assertIn("always-on sentinel canary matched 0 tests", str(cm_nc.exception))

            # End-to-end `main()` with `--base <commit1>` (where commit1..HEAD is docs-only -> ext_expected_canaries=[])
            # MUST STILL reject the canary-less external report with exit 3 before LLM!
            old_cwd = os.getcwd()
            try:
                os.chdir(repo)
                with mock.patch.object(rr, "_is_linux", return_value=False), \
                     mock.patch.object(
                         sys, "argv",
                         ["run_review.py", "--in-place", "--no-auto-audit", "--base", commit1, "--external-test-report", rep_no_canaries],
                     ), \
                     mock.patch.object(rr, "launch_reviewer", side_effect=AssertionError("must reject before LLM")):
                    rc_bypass = rr.main()
            finally:
                os.chdir(old_cwd)
            self.assertEqual(rc_bypass, 3)

            # 1b. Contradictory `{"test_tier": "scoped", "scoped": False}` MUST be rejected!
            canary_lines = ["test %s ... ok\n" % c for c in all_canaries]
            rep_contradictory = _write_ext_doc(
                "ext_contradictory.json",
                canary_lines,
                len(all_canaries),
                {"test_tier": "scoped", "scoped": False},
                base,
            )
            with self.assertRaises(ValueError) as cm_con:
                rr._load_and_validate_external_test_report(
                    rep_contradictory,
                    head,
                    base,
                    expected_canaries=[],
                    require_core_full=True,
                    core_critical_triggers=["crates/eve-db/src/tx_engine.rs"],
                )
            self.assertIn("ran scoped tests", str(cm_con.exception))

            # Legacy full-workspace report (`test_tier` omitted / None, `scoped: False`) with all 22 canaries succeeds
            rep_legacy_full = _write_ext_doc(
                "ext_legacy_full.json",
                canary_lines,
                len(all_canaries),
                {"scoped": False},
                base,
            )
            with open(rep_legacy_full, encoding="utf-8") as fh:
                doc_leg = json.load(fh)
            doc_leg["affected_tests"][1].pop("test_tier", None)
            _write(rep_legacy_full, json.dumps(doc_leg))
            _, leg_meta, _ = rr._load_and_validate_external_test_report(
                rep_legacy_full,
                head,
                base,
                expected_canaries=[],
                require_core_full=True,
                core_critical_triggers=["crates/eve-db/src/tx_engine.rs"],
            )
            self.assertFalse(leg_meta["scoped"])

            # --- Fix 2: Strict superset (eve-server --bins, cross-crate surgical targets, skip no-manifest dirs, leading cargo check) ---
            _git(repo, "checkout", "-b", "feat/strict-superset", base)
            _write(os.path.join(repo, "crates/eve-server/src/router/dispatch.rs"), "pub fn dispatch() -> i32 { 3 }\n")
            _write(os.path.join(repo, "crates/eve-server/src/system_actor/tick.rs"), "pub fn tick() -> i32 { 3 }\n")
            _write(os.path.join(repo, "crates/eve-server/src/quasar_gateway.rs"), "pub fn gw() -> i32 { 3 }\n")
            _write(os.path.join(repo, "crates/no_manifest_notes/src/orphan.rs"), "pub fn orphan() {}\n")
            _git(repo, "add", ".")
            _git(repo, "commit", "-m", "touch router, system_actor, quasar_gateway, and manifestless dir")

            with mock.patch.object(rr, "_is_linux", return_value=True), \
                 mock.patch.object(rr, "_review_build_jobs", return_value=32):
                sup_cmds = rr.derive_core_full_test_commands(repo, base, "cargo")

            self.assertIn(["cargo", "test", "-j", "32", "-p", "eve-server", "--bins", "--no-fail-fast"], sup_cmds)
            self.assertIn(
                [
                    "cargo", "test", "-j", "32", "-p", "eve-testkit", "--test",
                    "property_coverage_suite", "test_t5_server_dispatch_and_quasar_gateway_routing",
                ],
                sup_cmds,
            )
            self.assertIn(["cargo", "test", "-j", "32", "-p", "eve-destiny", "--lib"], sup_cmds)
            self.assertIn(["cargo", "test", "-j", "32", "-p", "eve-destiny", "--test", "t11_destiny_differential"], sup_cmds)
            self.assertIn(["cargo", "test", "-j", "32", "-p", "eve-proto", "--lib", rr.T6_PROTO_LIB_TEST], sup_cmds)
            # Directory under `crates/` without `Cargo.toml` MUST be skipped!
            self.assertFalse(any("no_manifest_notes" in c for c in sup_cmds), sup_cmds)
            # No duplicate commands
            self.assertEqual(len(sup_cmds), len({tuple(c) for c in sup_cmds}))

            # Leading `cargo check -j 32 --workspace --bins` runs in `core_full` when `compile_prechecked=False`
            seen_precheck_cmds = []
            seen_worker_threads = []

            def fake_sh_superset(cmd, cwd, env=None, timeout=None):
                seen_precheck_cmds.append(list(cmd))
                if cmd[1] == "test" and "--list" not in cmd:
                    seen_worker_threads.append((env or {}).get("RUST_TEST_THREADS"))
                if cmd[1] == "check":
                    return 0, "Finished dev profile\n"
                if "--list" in cmd:
                    if "--test" in cmd and "it" in cmd:
                        return 0, "\n".join(c + ": test" for c in rr.SENTINEL_IT_CANARY_TESTS) + "\n"
                    return 0, "\n".join(c + ": test" for c in rr.SENTINEL_LIB_CANARY_TESTS) + "\n"
                if "-p" in cmd and cmd[cmd.index("-p") + 1] == "eve-server" and "--lib" in cmd:
                    return 0, "\n".join("test %s ... ok" % c for c in rr.SENTINEL_LIB_CANARY_TESTS) + (
                        "\ntest result: ok. %d passed; 0 failed; 0 ignored; 0 measured\n" % len(rr.SENTINEL_LIB_CANARY_TESTS)
                    )
                if "--test" in cmd and "it" in cmd:
                    return 0, "\n".join("test %s ... ok" % c for c in rr.SENTINEL_IT_CANARY_TESTS) + (
                        "\ntest result: ok. %d passed; 0 failed; 0 ignored; 0 measured\n" % len(rr.SENTINEL_IT_CANARY_TESTS)
                    )
                return 0, "test sup::t_ok ... ok\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured\n"

            sdir = os.path.join(repo, ".evomu-reviews")
            os.makedirs(sdir, exist_ok=True)
            with mock.patch.object(rr, "_is_linux", return_value=True), \
                 mock.patch.object(rr, "_review_build_jobs", return_value=32), \
                 mock.patch.object(rr, "_review_test_threads", return_value=48), \
                 mock.patch.object(rr, "_stage3_parallel_workers", return_value=3), \
                 mock.patch.object(rr, "_acquire_cargo_test_slot", return_value=None), \
                 mock.patch.object(rr, "sh", side_effect=fake_sh_superset):
                _, sup_meta = rr.run_tests(repo, sdir, 60, base=base, compile_prechecked=False)
            self.assertEqual(sup_meta["exit"], 0)
            self.assertEqual(seen_precheck_cmds[0][1:], ["check", "-j", "32", "--workspace", "--bins"])

            # --- Fix 3a: Parallel worker RUST_TEST_THREADS scaling (48 // 3 == 16, floor 4) ---
            self.assertEqual(rr._scaled_parallel_test_threads("48", 3), "16")
            self.assertEqual(rr._scaled_parallel_test_threads("48", 2), "24")
            self.assertEqual(rr._scaled_parallel_test_threads("6", 3), "4")
            self.assertEqual(rr._scaled_parallel_test_threads("not-an-int", 3), "16")
            self.assertTrue(len(seen_worker_threads) >= 3)
            self.assertTrue(all(t == "16" for t in seen_worker_threads), seen_worker_threads)

            # --- Fix 3b: `-c diff.renameLimit=10000` passed to `git diff -M100% --name-status` ---
            recorded_git_cmds = []
            orig_subproc_run = rr.subprocess.run

            def spy_subproc_run(cmd, *args, **kwargs):
                if isinstance(cmd, (list, tuple)) and cmd and cmd[0] == "git" and "-M100%" in cmd:
                    recorded_git_cmds.append(list(cmd))
                return orig_subproc_run(cmd, *args, **kwargs)

            with mock.patch.object(rr.subprocess, "run", side_effect=spy_subproc_run):
                trigs = rr.detect_core_critical_triggers(repo, base)
            self.assertIn("crates/eve-server/src/router/dispatch.rs", trigs)
            self.assertEqual(len(recorded_git_cmds), 1)
            self.assertIn("diff.renameLimit=10000", recorded_git_cmds[0])
            idx_lim = recorded_git_cmds[0].index("diff.renameLimit=10000")
            self.assertEqual(recorded_git_cmds[0][idx_lim - 1], "-c")

            # --- Polish 4: `_merge_worker_attest_dirs` preserves newline separation when missing ---
            merge_root = os.path.join(tmp, "attest_merge")
            sub0 = os.path.join(merge_root, "_stage3_unit_0")
            sub1 = os.path.join(merge_root, "_stage3_unit_1")
            sub2 = os.path.join(merge_root, "_stage3_unit_2")
            _write(os.path.join(sub0, "eve-server.jsonl"), '{"test":"t0","rows":["r0"]}')  # no trailing newline
            _write(os.path.join(sub1, "eve-server.jsonl"), '{"test":"t1","rows":["r1"]}')  # no trailing newline
            _write(os.path.join(sub2, "eve-server.jsonl"), "")  # empty file ignored cleanly
            rr._merge_worker_attest_dirs(merge_root, {0: sub0, 1: sub1, 2: sub2})
            merged_p = os.path.join(merge_root, "eve-server.jsonl")
            with open(merged_p, "rb") as mfh:
                raw_bytes = mfh.read()
            self.assertTrue(raw_bytes.endswith(b"\n"))
            parsed_recs = [json.loads(ln) for ln in raw_bytes.decode("utf-8").splitlines()]
            self.assertEqual(parsed_recs, [{"test": "t0", "rows": ["r0"]}, {"test": "t1", "rows": ["r1"]}])
            self.assertFalse(os.path.exists(sub0))
            self.assertFalse(os.path.exists(sub1))
            self.assertFalse(os.path.exists(sub2))

    def test_agents_md_documents_tiered_gate_with_clean_public_hygiene(self):
        with open(os.path.join(REPO_ROOT, "AGENTS.md"), encoding="utf-8") as fh:
            agents_txt = fh.read()
        self.assertIn("Option 1 Tiered Stage 3 Gate", agents_txt)
        self.assertIn("git diff -M100% --name-status", agents_txt)
        self.assertIn("the Linux build host", agents_txt)
        self.assertIn("--external-test-report", agents_txt)
        self.assertIn("EVOMU_STAGE3_PARALLEL_SHARDS", agents_txt)
        # Public-repo hygiene: zero hardcoded local home paths or user@host SSH targets
        import re

        self.assertIsNone(re.search(r"(?<![A-Za-z0-9_.\-/])/(?:Users|home)/[A-Za-z0-9_.-]+", agents_txt))
        self.assertIsNone(re.search(r"[A-Za-z]:\\+Users\\+[A-Za-z0-9_.-]+", agents_txt))
        self.assertIsNone(re.search(r"\b[a-z0-9_.-]+@[a-z0-9.-]+\.[a-z]{2,}\b", agents_txt, re.I))


if __name__ == "__main__":
    unittest.main()
