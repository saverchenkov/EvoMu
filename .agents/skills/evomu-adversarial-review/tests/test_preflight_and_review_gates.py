#!/usr/bin/python3
"""Unit tests for Decision 2: `.agents/` review-gate upgrades (`ratchet_checks.py`,
`preflight.py`, and `run_review.py`), including the 10/10 historical P0 replay suite."""
import json
import os
import subprocess
import sys
import tempfile
import time
import unittest
from unittest import mock

TESTS_DIR = os.path.dirname(os.path.abspath(__file__))
SKILL_DIR = os.path.dirname(TESTS_DIR)
SCRIPTS_DIR = os.path.join(SKILL_DIR, "scripts")
REPO_ROOT = os.path.dirname(os.path.dirname(os.path.dirname(SKILL_DIR)))

if SCRIPTS_DIR not in sys.path:
    sys.path.insert(0, SCRIPTS_DIR)

import preflight  # noqa: E402
import ratchet_checks  # noqa: E402
import run_review  # noqa: E402


def _write(path, content):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8") as fh:
        fh.write(content)


def _minimal_client_compat_rs():
    return """\
pub fn normalize_macho_rpc_reply_at(service: &str, method: &str) {
    if service == "charMgr" && method == "GetPublicInfo" {
        let _ = 1;
    }
}

pub fn should_suppress_macho_notification(event: &str) -> bool {
    if event == "OnBogusInternal" {
        return true;
    }
    false
}

pub fn normalize_macho_notification_with_sde(event: &str) {
    match event {
        "OnSkillTrained" => {}
        _ => {}
    }
}

pub fn normalize_destiny_update_arg(name: &str) {
    if name == "AddBalls2" {
        let _ = 1;
    }
}

pub fn normalize_destiny_payload_arg(name: &str, items: Vec<&str>) {
    let _ = items.into_iter().filter(|fname| {
        let ok = true;
        ok && *fname != "DropCommand"
    });
    match name {
        PyRep::Tuple(xs) => {
            if name == "SetState" {
                let _ = xs;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn t() {
        normalize_macho_rpc_reply_at("charMgr", "GetPublicInfo");
    }
}
"""


class TestPreflightAndReviewGates(unittest.TestCase):
    def test_preflight_early_only_exits_zero_in_under_one_second(self):
        preflight_py = os.path.join(SCRIPTS_DIR, "preflight.py")
        head_sha = subprocess.run(
            ["git", "rev-parse", "HEAD"], cwd=REPO_ROOT, capture_output=True, text=True, check=True
        ).stdout.strip()
        with tempfile.TemporaryDirectory() as tmp_state:
            _write(os.path.join(tmp_state, "state.json"), json.dumps({"reviews": [{"head": head_sha}]}))
            env = dict(os.environ, EVOMU_STATE_DIR=tmp_state)
            # Warm shared/worktree cache once, then assert `< 1.0s` execution and exit code 0 in isolated state.
            first = subprocess.run(
                [sys.executable, preflight_py, "--early-only"],
                cwd=REPO_ROOT,
                env=env,
                capture_output=True,
                text=True,
            )
            self.assertEqual(first.returncode, 0, first.stdout + first.stderr)

            t0 = time.monotonic()
            second = subprocess.run(
                [sys.executable, preflight_py, "--early-only"],
                cwd=REPO_ROOT,
                env=env,
                capture_output=True,
                text=True,
            )
            elapsed = time.monotonic() - t0
            self.assertEqual(second.returncode, 0, second.stdout + second.stderr)
            self.assertLess(elapsed, 1.0, "preflight.py --early-only took %.3fs (>= 1.0s)" % elapsed)

            # Verify find_base prefers merge-base(origin/main, HEAD) over an older historical review SHA in state.json
            parent_proc = subprocess.run(
                ["git", "rev-parse", "--verify", "-q", "origin/main~3"],
                cwd=REPO_ROOT,
                capture_output=True,
                text=True,
            )
            if parent_proc.returncode == 0 and parent_proc.stdout.strip():
                old_sha = parent_proc.stdout.strip()
                mb_om = subprocess.run(
                    ["git", "merge-base", "origin/main", "HEAD"],
                    cwd=REPO_ROOT,
                    capture_output=True,
                    text=True,
                    check=True,
                ).stdout.strip()
                _write(os.path.join(tmp_state, "state.json"), json.dumps({"reviews": [{"head": old_sha}]}))
                with mock.patch.dict(os.environ, {"EVOMU_STATE_DIR": tmp_state}):
                    self.assertEqual(preflight.find_base(REPO_ROOT), mb_om)

        self.assertEqual(ratchet_checks.check_all_ratchets(REPO_ROOT), [])

    def test_synthetic_ratchets_match_rust_semantics_and_detect_breaches(self):
        with tempfile.TemporaryDirectory() as tmp:
            cache_file = os.path.join(tmp, "cache.json")
            _write(
                os.path.join(tmp, "crates/eve-proto/ratchets/raw_encode_field_ratchet.json"),
                json.dumps({"version": 1, "max_raw_encode_field_calls": 1, "max_files_with_raw_encode_field": 1}),
            )
            _write(
                os.path.join(tmp, "crates/eve-testkit/ratchets/raw_notify_ratchet.json"),
                json.dumps({"version": 1, "max_raw_notify_calls": 1, "max_files_with_raw_notify": 1}),
            )
            _write(
                os.path.join(tmp, "crates/eve-testkit/ratchets/raw_dispatch_ratchet.json"),
                json.dumps({"version": 1, "max_raw_dispatch_calls": 1, "max_files_with_raw_dispatch": 1}),
            )
            _write(
                os.path.join(tmp, "crates/eve-db/lock_rank_ratchet.txt"),
                "20\t40\tcrates/eve-server/src/services/demo.rs::run_demo::db\n",
            )
            # Plumbing file + comments + strings + #[cfg(test)] should not count against raw_notify
            _write(
                os.path.join(tmp, "crates/eve-server/src/macho_listener.rs"),
                "pub fn send(s: &Session) { s.notify(\"OnFoo\", vec![]); }\n",
            )
            _write(
                os.path.join(tmp, "crates/eve-server/src/services/demo.rs"),
                """\
pub fn run_demo(s: &Session, db: &Db) {
    // encode_varint_field(1, 2, &mut buf); s.notify("OnComment", vec![]);
    let _lit = "encode_bytes_field(1, b, &mut out) .notify(";
    let _g = db.write();
    encode_varint_field(1, 2, &mut buf);
    s.notify("OnReal", vec![]);
}

#[cfg(test)]
mod tests {
    fn helper(s: &Session) {
        s.notify("OnTestIgnored", vec![]);
    }
}
""",
            )
            _write(
                os.path.join(tmp, "crates/eve-server/tests/it/alpha.rs"),
                """\
#[test]
fn t() {
    ctx.dispatch_rpc("svc", "m1", build_args(1, 2), None);
    ctx.dispatch_rpc("svc", "m2", build_args(1, 2), Some(&harness));
}
""",
            )
            self.assertEqual(ratchet_checks.check_all_ratchets(tmp, cache_path=cache_file), [])

            # Now breach raw_encode_field, raw_notify, raw_dispatch, and lock_rank simultaneously
            _write(
                os.path.join(tmp, "crates/eve-server/src/services/extra.rs"),
                "pub fn bad(s: &Session) { encode_string_field(1, \"x\", &mut b); notify_char(s, \"OnX\"); }\n",
            )
            _write(
                os.path.join(tmp, "crates/eve-server/tests/it/beta.rs"),
                "#[test] fn t2() { ctx.dispatch_rpc(\"svc\", \"m3\", vec![], None); }\n",
            )
            _write(
                os.path.join(tmp, "crates/eve-db/lock_rank_ratchet.txt"),
                "20\t20\tcrates/eve-server/src/services/demo.rs::run_demo::db\n"
                "40\t20\tcrates/eve-server/src/services/demo.rs::missing_fn::db\n",
            )
            viols = ratchet_checks.check_all_ratchets(tmp, cache_path=cache_file)
            cats = {v[0] for v in viols}
            self.assertIn("RATCHET_RAW_ENCODE_FIELD", cats)
            self.assertIn("RATCHET_RAW_NOTIFY", cats)
            self.assertIn("RATCHET_RAW_DISPATCH", cats)
            self.assertIn("RATCHET_LOCK_RANK", cats)

            # Legacy `file:line:col` format must also be rejected
            _write(
                os.path.join(tmp, "crates/eve-db/lock_rank_ratchet.txt"),
                "20\t40\tcrates/eve-server/src/services/demo.rs:12:5\n",
            )
            lr_viols, _ = ratchet_checks.check_lock_rank_ratchet(tmp)
            self.assertTrue(any("legacy" in v[1] for v in lr_viols), lr_viols)

    def test_conditional_client_compat_and_arch_debt_ratchets(self):
        with tempfile.TemporaryDirectory() as tmp:
            compat_rs = _minimal_client_compat_rs()
            _write(os.path.join(tmp, "crates/eve-server/src/router/client_compat.rs"), compat_rs)
            rep = ratchet_checks._scan_client_compat_rs(
                os.path.join(tmp, "crates/eve-server/src/router/client_compat.rs")
            )
            compat_json = {
                "max_rpc_rules": rep["rpc_rules"],
                "max_suppress_rules": rep["suppress_rules"],
                "max_notify_arms": rep["notify_arms"],
                "max_destiny_rewrites": rep["destiny_rewrites"],
                "max_production_lines": rep["production_lines"],
                "max_transport_conditionals": 0,
                "max_direct_layer_test_calls": 1,
                "max_service_caller_trace_comparisons": 0,
                "max_service_caller_trace_params": 0,
                "known_rules": sorted(rep["known_rules"]),
                "allowed_service_caller_trace_files": [],
                "allowed_it_dispatch_rpc_files": [],
            }
            _write(
                os.path.join(tmp, "crates/eve-testkit/ratchets/client_compat_ratchet.json"),
                json.dumps(compat_json, indent=2),
            )
            _write(
                os.path.join(tmp, "crates/eve-server/src/services/market.rs"),
                "pub fn charge(w: &Wallet) { let _ = w.master_wallet; }\n",
            )
            _write(
                os.path.join(tmp, "crates/eve-testkit/ratchets/arch_debt_ratchet.json"),
                json.dumps(
                    {
                        "patterns": {
                            "master_wallet": {
                                "owning_issue": 1191,
                                "max_occurrences": 1,
                                "max_files": 1,
                            }
                        }
                    }
                ),
            )
            self.assertEqual(ratchet_checks.check_all_ratchets(tmp, cache_path=os.path.join(tmp, "c.json")), [])

            # Regress arch_debt_ratchet above max_occurrences and client_compat above max_rpc_rules (#1538 upper-bound)
            _write(
                os.path.join(tmp, "crates/eve-server/src/services/market.rs"),
                "pub fn charge(w: &Wallet) { let _ = w.master_wallet + w.master_wallet; }\n",
            )
            compat_json["max_rpc_rules"] = max(0, rep["rpc_rules"] - 1)
            _write(
                os.path.join(tmp, "crates/eve-testkit/ratchets/client_compat_ratchet.json"),
                json.dumps(compat_json, indent=2),
            )
            viols = ratchet_checks.check_all_ratchets(tmp, cache_path=os.path.join(tmp, "c.json"))
            cats = {v[0] for v in viols}
            self.assertIn("RATCHET_ARCH_DEBT", cats)
            self.assertIn("RATCHET_CLIENT_COMPAT", cats)

    def test_umbrella_issue_autoclose_guard_and_batch_fixes_cap(self):
        with tempfile.TemporaryDirectory() as tmp:
            _write(
                os.path.join(tmp, "crates/eve-testkit/ratchets/raw_notify_ratchet.json"),
                json.dumps({"max_raw_notify_calls": 6, "max_files_with_raw_notify": 5}),
            )
            _write(
                os.path.join(tmp, "crates/eve-testkit/ratchets/arch_debt_ratchet.json"),
                json.dumps(
                    {
                        "patterns": {
                            "master_wallet": {"owning_issue": "#1191", "max_occurrences": 3},
                            "service_state_blobs_refs": {"owning_issue": "#1194", "max_occurrences": 0},
                        }
                    }
                ),
            )
            prot = ratchet_checks.protected_umbrella_issues(tmp)
            for u in (898, 899, 900, 901, 916, 921, 922, 923, 931, 932, 1191):
                self.assertIn(u, prot)
            # Closed #933 is no longer in DEFAULT_UMBRELLA_ISSUES, and #1194 counter is 0, so closing either is permitted.
            self.assertNotIn(933, prot)
            self.assertNotIn(1194, prot)

            # Refs #916 / Part of #932 + Fixes #1194 passes cleanly
            ok_commits = [
                ("111111111", "Migrate wallet slice (Refs #916, Part of #932, Fixes #1194)"),
                ("222222222", "Fixes #201, #202, #203, #204, #205: five defect fixes"),
            ]
            self.assertEqual(ratchet_checks.lint_commit_messages_for_issue_closures(ok_commits, prot), [])

            # Closing #916 or non-zero #1191 fails with UMBRELLA_ISSUE_AUTOCLOSE
            bad_umbrella = [
                ("333333333", "closes #916 and Resolves saverchenkov/EvoMu#1191"),
            ]
            v_umb = ratchet_checks.lint_commit_messages_for_issue_closures(bad_umbrella, prot)
            self.assertEqual(len(v_umb), 2)
            self.assertTrue(all(v[0] == "UMBRELLA_ISSUE_AUTOCLOSE" for v in v_umb))

            # > 5 distinct defect issues fails unless `batch-fixes: allow` trailer is present
            six_fixes = [
                ("444444444", "Fixes #301, #302, #303, #304, #305, #306"),
            ]
            v_batch = ratchet_checks.lint_commit_messages_for_issue_closures(six_fixes, prot)
            self.assertEqual([v[0] for v in v_batch], ["TOO_MANY_FIXES_PER_COMMIT"])

            six_allowed = [
                ("555555555", "Fixes #301, #302, #303, #304, #305, #306\n\nbatch-fixes: allow coupled packet family"),
            ]
            self.assertEqual(ratchet_checks.lint_commit_messages_for_issue_closures(six_allowed, prot), [])

            # End-to-end git branch check: clean when HEAD == origin/main, blocked on unmerged commit
            subprocess.run(["git", "init", "-q", "-b", "main"], cwd=tmp, check=True)
            subprocess.run(["git", "config", "user.email", "t@evomu.local"], cwd=tmp, check=True)
            subprocess.run(["git", "config", "user.name", "T"], cwd=tmp, check=True)
            subprocess.run(["git", "add", "."], cwd=tmp, check=True)
            subprocess.run(["git", "commit", "-q", "-m", "Fixes #916 historical commit on main"], cwd=tmp, check=True)
            subprocess.run(["git", "update-ref", "refs/remotes/origin/main", "HEAD"], cwd=tmp, check=True)
            self.assertEqual(ratchet_checks.lint_branch_commit_issue_closures(tmp), [])

            subprocess.run(["git", "checkout", "-q", "-b", "feat/slice"], cwd=tmp, check=True)
            _write(os.path.join(tmp, "note.txt"), "slice\n")
            subprocess.run(["git", "add", "note.txt"], cwd=tmp, check=True)
            subprocess.run(["git", "commit", "-q", "-m", "Fixes #932 premature close"], cwd=tmp, check=True)
            branch_v = ratchet_checks.lint_branch_commit_issue_closures(tmp)
            self.assertEqual([v[0] for v in branch_v], ["UMBRELLA_ISSUE_AUTOCLOSE"])

    def test_run_review_enforces_rust_test_threads_4_and_j4_and_quasar_selector(self):
        # _ensure_cargo_j4 injects `-j 4` when absent and preserves existing `-j`
        self.assertEqual(
            run_review._ensure_cargo_j4(["cargo", "test", "-p", "eve-server", "--lib", "foo"]),
            ["cargo", "test", "-j", "4", "-p", "eve-server", "--lib", "foo"],
        )
        self.assertEqual(
            run_review._ensure_cargo_j4(["cargo", "test", "-j", "4", "--workspace"]),
            ["cargo", "test", "-j", "4", "--workspace"],
        )

        # Verify `run_tests` forces RUST_TEST_THREADS=4, CARGO_BUILD_JOBS=4, and `-j 4` on every child
        seen_calls = []

        def fake_sh(cmd, cwd, env=None, timeout=None):
            seen_calls.append((list(cmd), dict(env or {})))
            return 0, "test foo ... ok\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured\n"

        with tempfile.TemporaryDirectory() as tmp:
            with mock.patch.dict(os.environ, {"RUST_TEST_THREADS": "16", "CARGO_BUILD_JOBS": "16"}):
                with mock.patch.object(run_review, "sh", side_effect=fake_sh), mock.patch.object(
                    run_review, "_acquire_cargo_test_slot", return_value=None
                ), mock.patch.object(
                    run_review,
                    "derive_affected_test_commands",
                    return_value=[["cargo", "test", "-p", "eve-server", "--lib", "macho_listener"]],
                ):
                    _, meta = run_review.run_tests(REPO_ROOT, tmp, timeout=30, base="HEAD")
            self.assertEqual(meta["exit"], 0)
            self.assertGreaterEqual(len(seen_calls), 1)
            for cmd, env in seen_calls:
                self.assertEqual(env.get("RUST_TEST_THREADS"), "4")
                self.assertEqual(env.get("CARGO_BUILD_JOBS"), "4")
                self.assertEqual(cmd[1:4], ["test", "-j", "4"])

        # Verify `crates/eve-quasar/` changes trigger sentinel + quasar affected tests
        def fake_quasar_diff(cmd, cwd, env=None, timeout=None):
            if cmd[:3] == ["git", "diff", "--name-only"]:
                return 0, "crates/eve-quasar/src/framing.rs\n"
            if cmd[:3] == ["git", "diff", "-U0"]:
                return 0, ""
            return 0, ""

        with mock.patch.object(run_review, "sh", side_effect=fake_quasar_diff):
            q_cmds = run_review.derive_affected_test_commands(REPO_ROOT, "origin/main", "cargo", head="FAKE_SHA")
        for sflt in run_review.SENTINEL_IT_FILTERS:
            self.assertIn(["cargo", "test", "-j", "4", "-p", "eve-server", "--test", "it", sflt], q_cmds)
        self.assertIn(["cargo", "test", "-j", "4", "-p", "eve-server", "--lib", "macho_listener"], q_cmds)
        self.assertTrue(
            any("quasar_gateway" in c or "quasar" in c[-1] for c in q_cmds),
            "Expected quasar affected tests in %s" % (q_cmds,),
        )

    def test_run_review_router_auth_blast_radius_selector(self):
        expected_blast = [
            ["cargo", "test", "-j", "4", "-p", "eve-server", "--lib", "router::binding"],
            ["cargo", "test", "-j", "4", "-p", "eve-server", "--bin", "eve-server", "main_unit_tests"],
            ["cargo", "test", "-j", "4", "-p", "eve-server", "--test", "it", "quasar_gateway"],
            [
                "cargo",
                "test",
                "-j",
                "4",
                "-p",
                "eve-testkit",
                "--test",
                "property_coverage_suite",
                "test_t5_server_dispatch_and_quasar_gateway_routing",
            ],
        ]

        def run_for_files(paths):
            def fake_diff(cmd, cwd, env=None, timeout=None):
                if cmd[:3] == ["git", "diff", "--name-only"]:
                    return 0, "\n".join(paths) + "\n"
                if cmd[:3] == ["git", "diff", "-U0"]:
                    return 0, ""
                return 0, ""

            with mock.patch.object(run_review, "sh", side_effect=fake_diff):
                return run_review.derive_affected_test_commands(REPO_ROOT, "origin/main", "cargo", head="FAKE_SHA")

        # Production central router/auth files must emit all 4 targets with zero duplicates
        for prod_path in (
            "crates/eve-server/src/router/dispatch.rs",
            "crates/eve-server/src/router/binding_auth.rs",
            "crates/eve-server/src/router/binding.rs",
            "crates/eve-server/src/router/context.rs",
            "crates/eve-server/src/router/mod.rs",
        ):
            cmds = run_for_files([prod_path])
            tuples = [tuple(c) for c in cmds]
            self.assertEqual(len(tuples), len(set(tuples)), "Duplicate commands for %s: %s" % (prod_path, cmds))
            for req in expected_blast:
                self.assertIn(req, cmds, "%s missing blast-radius target %s in %s" % (prod_path, req, cmds))
            self.assertNotIn(
                ["cargo", "test", "-j", "4", "-p", "eve-server", "--lib", "binding"],
                cmds,
                "Redundant bare `--lib binding` alongside `--lib router::binding` for %s" % prod_path,
            )

        # Combined diff including quasar_gateway IT and multiple router files must remain deduplicated
        combo_cmds = run_for_files([
            "crates/eve-server/src/router/dispatch.rs",
            "crates/eve-server/src/router/binding.rs",
            "crates/eve-server/tests/it/quasar_gateway.rs",
        ])
        combo_tuples = [tuple(c) for c in combo_cmds]
        self.assertEqual(len(combo_tuples), len(set(combo_tuples)), "Duplicate commands in combo diff: %s" % (combo_cmds,))
        for req in expected_blast:
            self.assertIn(req, combo_cmds)

        # Test-only router files must NOT trigger the extra blast-radius fanout
        for test_path in (
            "crates/eve-server/src/router/dispatch_unit_tests.rs",
            "crates/eve-server/src/router/binding_auth_unit_tests.rs",
            "crates/eve-server/src/router/binding_unit_tests.rs",
            "crates/eve-server/src/router/context_tests.rs",
        ):
            cmds = run_for_files([test_path])
            for req in expected_blast:
                self.assertNotIn(
                    req,
                    cmds,
                    "Test-only file %s unexpectedly triggered blast-radius target %s in %s" % (test_path, req, cmds),
                )

    def test_coalesce_cargo_test_commands(self):
        # 1. Coalesces multiple --test it and --lib filters into one command per target,
        #    deduplicates filters in order, and keeps check / --bin / other crates separate.
        raw = [
            ["cargo", "check", "-j", "4", "--workspace", "--bins"],
            ["cargo", "test", "-j", "4", "-p", "eve-server", "--test", "it", "rpc_client_contracts"],
            ["cargo", "test", "-j", "4", "-p", "eve-server", "--test", "it", "login_space_bootstrap_sequence"],
            ["cargo", "test", "-j", "4", "-p", "eve-server", "--lib", "macho_listener"],
            ["cargo", "test", "-j", "4", "-p", "eve-server", "--lib", "dispatch"],
            ["cargo", "test", "-j", "4", "-p", "eve-server", "--lib", "macho_listener"],
            ["cargo", "test", "-j", "4", "-p", "eve-server", "--test", "it", "quasar_gateway"],
            ["cargo", "test", "-j", "4", "-p", "eve-server", "--test", "it", "rpc_client_contracts"],
            ["cargo", "test", "-j", "4", "-p", "eve-server", "--bin", "eve-server", "main_unit_tests"],
            [
                "cargo",
                "test",
                "-j",
                "4",
                "-p",
                "eve-testkit",
                "--test",
                "property_coverage_suite",
                "test_t5_server_dispatch_and_quasar_gateway_routing",
            ],
        ]
        self.assertEqual(
            run_review._coalesce_cargo_test_commands(raw),
            [
                ["cargo", "check", "-j", "4", "--workspace", "--bins"],
                [
                    "cargo",
                    "test",
                    "-j",
                    "4",
                    "-p",
                    "eve-server",
                    "--test",
                    "it",
                    "--",
                    "rpc_client_contracts",
                    "login_space_bootstrap_sequence",
                    "quasar_gateway",
                ],
                ["cargo", "test", "-j", "4", "-p", "eve-server", "--lib", "--", "macho_listener", "dispatch"],
                ["cargo", "test", "-j", "4", "-p", "eve-server", "--bin", "eve-server", "main_unit_tests"],
                [
                    "cargo",
                    "test",
                    "-j",
                    "4",
                    "-p",
                    "eve-testkit",
                    "--test",
                    "property_coverage_suite",
                    "test_t5_server_dispatch_and_quasar_gateway_routing",
                ],
            ],
        )

        # 2. Duplicate single filter collapses cleanly to one command without duplicating filter
        dup_single = [
            ["cargo", "test", "-j", "4", "-p", "eve-db", "--lib", "lock_rank"],
            ["cargo", "test", "-j", "4", "-p", "eve-db", "--lib", "lock_rank"],
        ]
        self.assertEqual(
            run_review._coalesce_cargo_test_commands(dup_single),
            [["cargo", "test", "-j", "4", "-p", "eve-db", "--lib", "lock_rank"]],
        )

        # 3. Unfiltered command for a target subsumes filtered commands for the same target (either order)
        subsumed = [
            ["cargo", "test", "-j", "4", "-p", "eve-proto", "--lib", "pb"],
            ["cargo", "test", "-j", "4", "-p", "eve-proto", "--lib"],
            ["cargo", "test", "-j", "4", "-p", "eve-proto", "--lib", "marshal"],
            ["cargo", "test", "-j", "4", "-p", "eve-quasar", "--lib"],
            ["cargo", "test", "-j", "4", "-p", "eve-quasar", "--lib", "framing"],
        ]
        self.assertEqual(
            run_review._coalesce_cargo_test_commands(subsumed),
            [
                ["cargo", "test", "-j", "4", "-p", "eve-proto", "--lib"],
                ["cargo", "test", "-j", "4", "-p", "eve-quasar", "--lib"],
            ],
        )

        # 4. Commands with extra flags (-- --exact, -- --skip, --ignored, --workspace, --no-fail-fast) stay unmerged
        specials = [
            ["cargo", "test", "-j", "4", "-p", "eve-server", "--lib", "foo"],
            ["cargo", "test", "-j", "4", "-p", "eve-server", "--lib", "--", "--exact", "exact_fn"],
            ["cargo", "test", "-j", "4", "-p", "eve-server", "--test", "it", "system", "--", "--skip", "test_phase_t_t3_", "--skip", "test_phase_t_t5_"],
            ["cargo", "test", "-j", "4", "-p", "eve-server", "--lib", "--ignored"],
            ["cargo", "test", "-j", "4", "--workspace", "--no-fail-fast"],
            ["cargo", "test", "-j", "4", "-p", "eve-server", "--lib", "bar"],
        ]
        self.assertEqual(
            run_review._coalesce_cargo_test_commands(specials),
            [
                ["cargo", "test", "-j", "4", "-p", "eve-server", "--lib", "--", "foo", "bar"],
                ["cargo", "test", "-j", "4", "-p", "eve-server", "--lib", "--", "--exact", "exact_fn"],
                ["cargo", "test", "-j", "4", "-p", "eve-server", "--test", "it", "system", "--", "--skip", "test_phase_t_t3_", "--skip", "test_phase_t_t5_"],
                ["cargo", "test", "-j", "4", "-p", "eve-server", "--lib", "--ignored"],
                ["cargo", "test", "-j", "4", "--workspace", "--no-fail-fast"],
            ],
        )

        # 5. End-to-end check inside `run_tests`: multiple affected commands coalesce into one per target
        seen_cmds = []

        def fake_sh(cmd, cwd, env=None, timeout=None):
            if "--list" in cmd:
                return 0, "demo::t1: test\ndemo::t2: test\n\n2 tests, 0 benchmarks\n"
            seen_cmds.append(list(cmd))
            return 0, "test demo ... ok\ntest result: ok. 2 passed; 0 failed; 0 ignored; 0 measured\n"

        multi_derived = [
            ["cargo", "test", "-p", "eve-server", "--test", "it", "rpc_client_contracts"],
            ["cargo", "test", "-p", "eve-server", "--test", "it", "client_harness"],
            ["cargo", "test", "-p", "eve-server", "--lib", "macho_listener"],
            ["cargo", "test", "-p", "eve-server", "--lib", "router::binding"],
            ["cargo", "test", "-p", "eve-server", "--bin", "eve-server", "main_unit_tests"],
        ]
        with tempfile.TemporaryDirectory() as tmp:
            with mock.patch.object(run_review, "sh", side_effect=fake_sh), mock.patch.object(
                run_review, "_acquire_cargo_test_slot", return_value=None
            ), mock.patch.object(run_review, "derive_affected_test_commands", return_value=multi_derived):
                _, meta = run_review.run_tests(REPO_ROOT, tmp, timeout=30, base="HEAD")
        self.assertEqual(meta["exit"], 0)
        self.assertEqual(
            [c[1:] for c in seen_cmds],
            [
                ["check", "-j", "4", "--workspace", "--bins"],
                ["test", "-j", "4", "-p", "eve-server", "--test", "it", "--", "rpc_client_contracts", "client_harness"],
                ["test", "-j", "4", "-p", "eve-server", "--lib", "--", "macho_listener", "router::binding"],
                ["test", "-j", "4", "-p", "eve-server", "--bin", "eve-server", "main_unit_tests"],
            ],
        )

    def test_acquire_cargo_test_slot_respects_global_active_cargo_cap(self):
        # Verify `_count_active_cargo_processes` parsing, Playtester exemption, parent-PID exclusion,
        # and non-fail-open `None` return on pgrep error (TT-22).
        def _fake_pgrep_only(cmd, **kwargs):
            if cmd[:2] == ["pgrep", "-x"]:
                return subprocess.CompletedProcess(cmd, 0, "101\n202\n303\n", "")
            return subprocess.CompletedProcess(cmd, 1, "", "")

        with mock.patch.object(run_review.subprocess, "run", side_effect=_fake_pgrep_only):
            self.assertEqual(run_review._count_active_cargo_processes(), 3)

        # Exempt Playtester / hourly_test_suite builds and children of held slot PIDs are excluded
        def _fake_pgrep_with_meta(cmd, **kwargs):
            if cmd[:2] == ["pgrep", "-x"]:
                return subprocess.CompletedProcess(cmd, 0, "101\n202\n303\n404\n", "")
            if cmd[0] == "ps":
                return subprocess.CompletedProcess(
                    cmd,
                    0,
                    "101 9001 cargo test -p eve-server\n"
                    "202 8888 cargo build --manifest-path /tmp/EvoMu-playtester/Cargo.toml\n"
                    "303 7777 cargo test -p eve-server\n"
                    "404 6666 cargo test -p eve-db\n",
                    "",
                )
            if cmd[0] == "lsof":
                return subprocess.CompletedProcess(
                    cmd,
                    0,
                    "p101\nn/work/wt-1\np202\nn/work/EvoMu-playtester\np303\nn/work/wt-2\np404\nn/work/wt-3\n",
                    "",
                )
            return subprocess.CompletedProcess(cmd, 1, "", "")

        with mock.patch.object(run_review.subprocess, "run", side_effect=_fake_pgrep_with_meta):
            # 202 is exempt Playtester; 303 is a child of held slot PID 7777 -> only 101 & 404 count!
            self.assertEqual(run_review._count_active_cargo_processes(exclude_parent_pids={7777}), 2)

        with mock.patch.object(
            run_review.subprocess,
            "run",
            return_value=subprocess.CompletedProcess(["pgrep", "-x", "cargo"], 1, "", ""),
        ):
            self.assertEqual(run_review._count_active_cargo_processes(), 0)
        with mock.patch.object(run_review.subprocess, "run", side_effect=FileNotFoundError("no pgrep")):
            self.assertIsNone(run_review._count_active_cargo_processes())

        # Verify `_acquire_cargo_test_slot` waits when held_slots + external_cargo >= max_slots,
        # uses coordinator mutex to avoid TOCTOU overshoot, and acquires cleanly once < max_slots.
        sleeps = []
        counts = iter([3, 4, 2])
        with tempfile.TemporaryDirectory() as tmp:
            with mock.patch.dict(os.environ, {"EVOMU_MAX_CARGO_TEST_SLOTS": "3"}), mock.patch.object(
                run_review.rl, "main_state_dir", return_value=tmp
            ), mock.patch.object(
                run_review, "_count_active_cargo_processes", side_effect=lambda **kw: next(counts)
            ), mock.patch.object(
                run_review.time, "sleep", side_effect=lambda s: sleeps.append(s)
            ):
                fh = run_review._acquire_cargo_test_slot(REPO_ROOT)
                try:
                    self.assertIsNotNone(fh)
                    self.assertEqual(sleeps, [5.0, 5.0])
                    slot0 = os.path.join(tmp, "cargo_test_slot_0.lock")
                    self.assertTrue(os.path.isfile(slot0))
                    with open(slot0, encoding="utf-8") as sfh:
                        meta = json.loads(sfh.read())
                    self.assertEqual(meta["slot"], 0)
                    self.assertEqual(meta["pid"], os.getpid())
                finally:
                    run_review._release_cargo_test_slot(fh)

                # After release, slot 0 is immediately acquirable again when active cargo < max_slots.
                with mock.patch.object(run_review, "_count_active_cargo_processes", return_value=1):
                    fh2 = run_review._acquire_cargo_test_slot(REPO_ROOT)
                    try:
                        self.assertIsNotNone(fh2)
                        with open(os.path.join(tmp, "cargo_test_slot_0.lock"), encoding="utf-8") as sfh2:
                            meta2 = json.loads(sfh2.read())
                        self.assertEqual(meta2["slot"], 0)
                    finally:
                        run_review._release_cargo_test_slot(fh2)

            # Verify default EVOMU_MAX_CARGO_TEST_SLOTS is 4 when env var is unset: 4 waits, 3 acquires.
            default_sleeps = []
            default_counts = iter([4, 3])
            clean_env = {k: v for k, v in os.environ.items() if k != "EVOMU_MAX_CARGO_TEST_SLOTS"}
            with mock.patch.dict(os.environ, clean_env, clear=True), mock.patch.object(
                run_review.rl, "main_state_dir", return_value=tmp
            ), mock.patch.object(
                run_review, "_count_active_cargo_processes", side_effect=lambda **kw: next(default_counts)
            ), mock.patch.object(
                run_review.time, "sleep", side_effect=lambda s: default_sleeps.append(s)
            ):
                fh3 = run_review._acquire_cargo_test_slot(REPO_ROOT)
                try:
                    self.assertIsNotNone(fh3)
                    self.assertEqual(default_sleeps, [5.0])
                finally:
                    run_review._release_cargo_test_slot(fh3)

            # When pgrep fails (`None`), still enforces strict kernel flock cap without crashing or failing open.
            with mock.patch.dict(os.environ, {"EVOMU_MAX_CARGO_TEST_SLOTS": "2"}), mock.patch.object(
                run_review.rl, "main_state_dir", return_value=tmp
            ), mock.patch.object(
                run_review, "_count_active_cargo_processes", return_value=None
            ):
                fha = run_review._acquire_cargo_test_slot(REPO_ROOT)
                try:
                    self.assertIsNotNone(fha)
                finally:
                    run_review._release_cargo_test_slot(fha)

    def test_ten_of_ten_historical_p0_regressions_caught_by_gates(self):
        """Replay all 10 historical `[P0][Hourly CI]` regressions (#1125..#1162) and verify 10/10
        are caught by `ratchet_checks` + `derive_affected_test_commands` within <= 12 `it` filters."""
        historical_cases = [
            ("#1125", "7b16cc23b", {"login_space_bootstrap_sequence", "rpc_client_contracts"}, None),
            ("#1131", "cc3c66672", {"macho_listener", "rpc_client_contracts"}, None),
            ("#1132", "bc6a88345", {"macho_listener", "client_harness", "rpc_client_contracts"}, None),
            (
                "#1135",
                "ccc91fb8d",
                {"client_harness", "pb"},
                (
                    "crates/eve-server/src/services/quasar_cosmetics_skinr_tests.rs",
                    "encode_field",
                    1,
                ),
            ),
            ("#1139", "d67413b5c", {"login_space_bootstrap_sequence", "combat_entropic_pvp_atomicity"}, None),
            ("#1145", "57d2b57cb", {"session_cyno_fleet_corp_market_e2e"}, None),
            ("#1151", "d34a3a5af", {"space"}, None),
            ("#1156", "660fa4d02", {"sov_entosis_and_skyhooks_e2e"}, None),
            (
                "#1160",
                "427299a4c",
                {"notify_registry"},
                (
                    "crates/eve-server/src/services/gm_soak_commands.rs",
                    "raw_notify",
                    2,
                ),
            ),
            ("#1162", "af779b2ed", {"macho_listener"}, None),
        ]

        caught_count = 0
        for issue, sha, expected_filters, ratchet_probe in historical_cases:
            has_commit = (
                subprocess.run(
                    ["git", "cat-file", "-e", sha + "^{commit}"],
                    cwd=REPO_ROOT,
                    capture_output=True,
                ).returncode
                == 0
            )
            if has_commit:
                cmds = run_review.derive_affected_test_commands(
                    REPO_ROOT, sha + "^1", "cargo", head=sha
                )
            else:
                # Deterministic fallback if an unmerged commit (`427299a4c` for #1160, superseded by `ce20798d5`)
                # was garbage-collected in a shallow clone: replay `ce20798d5` plus #1160's 2 raw `.notify(` lines.
                self.assertEqual(issue, "#1160", "Ancestor commit %s for %s missing!" % (sha, issue))
                orig_sh = run_review.sh

                def _fallback_1160_sh(cmd, cwd, env=None, timeout=None):
                    rc, out = orig_sh(
                        [c.replace("427299a4c", "ce20798d5") for c in cmd], cwd, env=env, timeout=timeout
                    )
                    if cmd[:3] == ["git", "diff", "-U0"]:
                        out += '\n+session.notify("OnSpecialFX", vec![]);\n+session.notify("OnDamageStateChange", vec![]);\n'
                    return rc, out

                with mock.patch.object(run_review, "sh", side_effect=_fallback_1160_sh):
                    cmds = run_review.derive_affected_test_commands(
                        REPO_ROOT, "427299a4c^1", "cargo", head="427299a4c"
                    )

            for cmd in cmds:
                if os.path.basename(cmd[0]) == "cargo":
                    self.assertEqual(cmd[:4], ["cargo", "test", "-j", "4"], "%s cmd missing -j 4: %s" % (issue, cmd))

            always_or_surgical_it = (
                set(run_review.SENTINEL_IT_FILTERS)
                | set(run_review.SENTINEL_IT_CANARY_TESTS)
                | set(run_review.PATH_TRIGGERED_IT_CANARIES)
                | {"quasar_gateway", "rpc_dispatch_and_client_harness_e2e"}
            )
            non_sentinel_it = [
                c[-1]
                for c in cmds
                if "--test" in c
                and c[c.index("--test") + 1] == "it"
                and c[-1] not in always_or_surgical_it
            ]
            direct_it_changed = set()
            if has_commit:
                di_out = subprocess.run(
                    ["git", "diff", "--name-only", sha + "^1", sha, "--", "crates/eve-server/tests/it/"],
                    cwd=REPO_ROOT,
                    capture_output=True,
                    text=True,
                ).stdout
                direct_it_changed = {
                    os.path.splitext(os.path.basename(l.strip()))[0]
                    for l in di_out.splitlines()
                    if l.strip().endswith(".rs")
                }
            max_expected_it = max(
                run_review.MAX_AFFECTED_IT_FILTERS,
                len(direct_it_changed) + max(0, run_review.MAX_AFFECTED_IT_FILTERS - 4),
            )
            self.assertLessEqual(
                len(non_sentinel_it),
                max_expected_it,
                "%s exceeded <= %d integration filter cap: %s" % (issue, max_expected_it, non_sentinel_it),
            )

            selected_filters = {c[-1] for c in cmds}
            self.assertTrue(
                expected_filters.issubset(selected_filters),
                "%s (%s) missing expected test filter(s) %s in selected %s"
                % (issue, sha, expected_filters, sorted(selected_filters)),
            )

            if ratchet_probe is not None and has_commit:
                rel_src, kind, min_count = ratchet_probe
                blob = subprocess.run(
                    ["git", "show", "%s:%s" % (sha, rel_src)],
                    cwd=REPO_ROOT,
                    capture_output=True,
                    text=True,
                    check=True,
                ).stdout
                clean = ratchet_checks.strip_rust_comments_and_literals(blob)
                if kind == "encode_field":
                    self.assertGreaterEqual(len(ratchet_checks.ENC_FIELD_RE.findall(clean)), min_count)
                elif kind == "raw_notify":
                    prod = ratchet_checks.strip_cfg_test_items(clean)
                    self.assertGreaterEqual(ratchet_checks.count_raw_notify_in_prod(prod), min_count)

            caught_count += 1

        self.assertEqual(caught_count, 10)

    def test_tt01_tt02_honest_tests_and_real_unclosed_rows_enforcement(self):
        # TT-02 / PROC-03: run_review.py must NOT contain synthetic CONCURRENT_TEST_GATE fabrication
        rr_src = open(os.path.join(SCRIPTS_DIR, "run_review.py"), encoding="utf-8").read()
        self.assertNotIn("executed=CONCURRENT_TEST_GATE", rr_src)
        self.assertNotIn("test %s ... ok", rr_src)
        self.assertIn("assume_tests_pass=False", rr_src)
        self.assertNotIn("assume_tests_pass=not final_run", rr_src)

        # TT-01: _compute_unclosed_rows enforces real executed parity on BOTH scoped diff rows and full runs
        pre_done = {"rpc:marketProxy.PlaceBuyOrder", "feat:mining.belt-ore-distribution", "feat:unrelated.row"}
        real_rows_scoped = {
            "rpc:marketProxy.PlaceBuyOrder": {"status": "DONE"},
            "feat:mining.belt-ore-distribution": {"status": "TEST_NOT_PASSING"},
            "feat:unrelated.row": {"status": "TEST_NOT_PASSING"},
        }
        diff_rows = {"rpc:marketProxy.PlaceBuyOrder", "feat:mining.belt-ore-distribution"}
        # Scoped run fails ONLY on diff-tagged unclosed row, not untouched unrelated rows
        self.assertEqual(
            run_review._compute_unclosed_rows(pre_done, real_rows_scoped, diff_rows, scoped=True),
            ["feat:mining.belt-ore-distribution"],
        )
        # Full-workspace run checks every pre_test_done_row
        self.assertEqual(
            run_review._compute_unclosed_rows(pre_done, real_rows_scoped, diff_rows, scoped=False),
            ["feat:mining.belt-ore-distribution", "feat:unrelated.row"],
        )

        # _collect_diff_parity_rows finds `// parity:` tags on newly added or modified test fns in a temp git repo
        with tempfile.TemporaryDirectory() as tmp:
            subprocess.run(["git", "init", "-q", "-b", "main"], cwd=tmp, check=True)
            subprocess.run(["git", "config", "user.email", "t@evomu.local"], cwd=tmp, check=True)
            subprocess.run(["git", "config", "user.name", "T"], cwd=tmp, check=True)
            _write(
                os.path.join(tmp, "crates/eve-server/tests/it/demo.rs"),
                "// parity: feat:old.untouched\n#[test]\nfn old_t() { assert_eq!(1, 1); }\n",
            )
            subprocess.run(["git", "add", "."], cwd=tmp, check=True)
            subprocess.run(["git", "commit", "-q", "-m", "base"], cwd=tmp, check=True)
            base_sha = subprocess.run(["git", "rev-parse", "HEAD"], cwd=tmp, capture_output=True, text=True, check=True).stdout.strip()
            _write(
                os.path.join(tmp, "crates/eve-server/tests/it/demo.rs"),
                "// parity: feat:old.untouched\n#[test]\nfn old_t() { assert_eq!(1, 1); }\n\n"
                "// parity: rpc:marketProxy.PlaceBuyOrder, feat:new.row\n#[test]\nfn new_t() { assert_eq!(2, 2); }\n\n"
                "// parity: feat:async.row\n#[tokio::test]\nasync fn new_async_t() { assert_eq!(3, 3); }\n",
            )
            # Moving/adding `// parity:` comments on non-test production module headers or `pub async fn`
            # (e.g. during monolith splits like pve_exploration.rs -> pve_exploration_sites.rs) must NOT enter
            # `_collect_diff_parity_rows`.
            _write(
                os.path.join(tmp, "crates/eve-server/src/services/pve_exploration_sites.rs"),
                "//! Exploration site helpers.\n"
                "// parity: feat:pve.wormhole-sites\n\n"
                "// parity: feat:pve.combat-anomalies\n"
                "pub async fn advance_site_wave() -> bool { true }\n",
            )
            got_rows = run_review._collect_diff_parity_rows(tmp, base_sha)
            self.assertEqual(got_rows, {"rpc:marketProxy.PlaceBuyOrder", "feat:new.row", "feat:async.row"})
            self.assertNotIn("feat:pve.wormhole-sites", got_rows)
            self.assertNotIn("feat:pve.combat-anomalies", got_rows)
            # Also verify committed diffs (`head != "HEAD"`) exclude production comments and include test blocks
            subprocess.run(["git", "add", "."], cwd=tmp, check=True)
            subprocess.run(["git", "commit", "-q", "-m", "split"], cwd=tmp, check=True)
            head_sha = subprocess.run(["git", "rev-parse", "HEAD"], cwd=tmp, capture_output=True, text=True, check=True).stdout.strip()
            got_committed = run_review._collect_diff_parity_rows(tmp, base_sha, head=head_sha)
            self.assertEqual(got_committed, {"rpc:marketProxy.PlaceBuyOrder", "feat:new.row", "feat:async.row"})
            self.assertNotIn("feat:pve.wormhole-sites", got_committed)
            self.assertNotIn("feat:pve.combat-anomalies", got_committed)

    def test_tt03_core_services_df_over_45_and_no_direct_truncation(self):
        # 1. Core EVE service token (df > 45, e.g. charUnboundMgr / invbroker / corpRegistry) must NOT get dropped
        def fake_core_service_diff(cmd, cwd, env=None, timeout=None):
            if cmd[:3] == ["git", "diff", "--name-only"]:
                return 0, "crates/eve-server/src/services/custom_core_helper.rs\n"
            if cmd[:3] == ["git", "diff", "-U0"]:
                return 0, '+++ b/crates/eve-server/src/services/custom_core_helper.rs\n@@ -1 +1 @@\n+let svc = "invbroker";\n'
            return 0, ""

        with mock.patch.object(run_review, "sh", side_effect=fake_core_service_diff):
            cmds = run_review.derive_affected_test_commands(REPO_ROOT, "origin/main", "cargo", head="FAKE_SHA")
        always_or_surgical = set(run_review.SENTINEL_IT_FILTERS) | set(run_review.SENTINEL_IT_CANARY_TESTS)
        scored_it = [
            c[-1] for c in cmds
            if "--test" in c and c[c.index("--test") + 1] == "it" and c[-1] not in always_or_surgical
        ]
        self.assertGreater(len(scored_it), 0, "Core service `invbroker` (df > 45) selected 0 IT modules!")

        # 2. >4 directly modified tests/it/*.rs and >6 directly modified --lib files must NEVER be truncated,
        #    and non-server root integration test must run unfiltered (no hardcoded `"smoke"`).
        direct_its = [
            "economy_market",
            "economy_contracts_and_market",
            "economy_industry_pi",
            "social_fleets",
            "space_mining",
            "crimewatch_killrights_timers_e2e",
        ]
        direct_libs = [
            "alpha_mod",
            "beta_mod",
            "gamma_mod",
            "delta_mod",
            "epsilon_mod",
            "zeta_mod",
            "eta_mod",
            "theta_mod",
        ]
        paths = (
            ["crates/eve-server/tests/it/%s.rs" % m for m in direct_its]
            + ["crates/eve-server/src/services/%s.rs" % m for m in direct_libs]
            + ["crates/eve-proto/tests/marshal_roundtrip.rs"]
        )

        def fake_many_diff(cmd, cwd, env=None, timeout=None):
            if cmd[:3] == ["git", "diff", "--name-only"]:
                return 0, "\n".join(paths) + "\n"
            if cmd[:3] == ["git", "diff", "-U0"]:
                return 0, ""
            return 0, ""

        with mock.patch.object(run_review, "sh", side_effect=fake_many_diff):
            cmds2 = run_review.derive_affected_test_commands(REPO_ROOT, "origin/main", "cargo", head="HEAD")
        head_it_pkg = run_review.rl.resolve_server_it_layout(REPO_ROOT)["package"]
        for m in direct_its:
            self.assertIn(["cargo", "test", "-j", "4", "-p", head_it_pkg, "--test", "it", m], cmds2)
        for m in direct_libs:
            self.assertIn(["cargo", "test", "-j", "4", "-p", "eve-server", "--lib", m], cmds2)
        self.assertIn(["cargo", "test", "-j", "4", "-p", "eve-proto", "--test", "marshal_roundtrip"], cmds2)
        self.assertNotIn(["cargo", "test", "-j", "4", "-p", "eve-proto", "--test", "marshal_roundtrip", "smoke"], cmds2)

    def test_tt04_base_freshness_and_trial_merge_conflict_detection(self):
        with tempfile.TemporaryDirectory() as tmp:
            subprocess.run(["git", "init", "-q", "-b", "main"], cwd=tmp, check=True)
            subprocess.run(["git", "config", "user.email", "t@evomu.local"], cwd=tmp, check=True)
            subprocess.run(["git", "config", "user.name", "T"], cwd=tmp, check=True)
            _write(os.path.join(tmp, "shared.txt"), "line1\n")
            subprocess.run(["git", "add", "."], cwd=tmp, check=True)
            subprocess.run(["git", "commit", "-q", "-m", "base"], cwd=tmp, check=True)
            subprocess.run(["git", "checkout", "-q", "-b", "feat/work"], cwd=tmp, check=True)
            _write(os.path.join(tmp, "shared.txt"), "branch-version\n")
            subprocess.run(["git", "add", "."], cwd=tmp, check=True)
            subprocess.run(["git", "commit", "-q", "-m", "branch edit"], cwd=tmp, check=True)
            # Advance main with a conflicting edit to shared.txt
            subprocess.run(["git", "checkout", "-q", "main"], cwd=tmp, check=True)
            _write(os.path.join(tmp, "shared.txt"), "main-version\n")
            subprocess.run(["git", "add", "."], cwd=tmp, check=True)
            subprocess.run(["git", "commit", "-q", "-m", "main edit"], cwd=tmp, check=True)
            subprocess.run(["git", "checkout", "-q", "feat/work"], cwd=tmp, check=True)

            info = run_review.check_base_freshness(tmp, "HEAD")
            self.assertEqual(info["commits_behind"], 1)
            self.assertEqual(info["commits_ahead"], 1)
            self.assertTrue(info["merge_conflict"])
            self.assertIn("shared.txt", info["overlapping_files"])
            self.assertIn("shared.txt", info["conflict_files"])
            # Must not touch working tree
            status = subprocess.run(["git", "status", "--porcelain"], cwd=tmp, capture_output=True, text=True, check=True).stdout
            self.assertEqual(status.strip(), "")

    def test_tt06_python_unittest_selection_and_in_place_archiving(self):
        # 1. Pure `tools/client-harness/` changes trigger Python unittest discovery ONLY (ZERO `cargo test` commands!)
        def fake_harness_diff(cmd, cwd, env=None, timeout=None):
            if cmd[:3] == ["git", "diff", "--name-only"]:
                return 0, "tools/client-harness/playtester.py\ntools/client-harness/scenarios/combat_aftermath.json\n"
            return 0, ""

        with mock.patch.object(run_review, "sh", side_effect=fake_harness_diff):
            cmds = run_review.derive_affected_test_commands(REPO_ROOT, "origin/main", "cargo", head="FAKE_SHA")
        self.assertEqual(
            cmds,
            [[sys.executable, "-m", "unittest", "discover", "-s", "tools/client-harness", "-p", "test_*.py", "-v"]],
        )
        self.assertEqual(
            [c for c in cmds if os.path.basename(c[0]) == "cargo"],
            [],
            "Pure tools/client-harness/ diff must emit 0 cargo test commands",
        )

        # 1b. Pure docs/non-Rust diff emits ZERO `cargo test` commands (runs lightweight Python release_guard unittest)
        def fake_docs_diff(cmd, cwd, env=None, timeout=None):
            return 0, ""

        with mock.patch.object(run_review, "sh", side_effect=fake_docs_diff):
            dcmds = run_review.derive_affected_test_commands(REPO_ROOT, "origin/main", "cargo", head="FAKE_SHA")
        self.assertEqual([c for c in dcmds if os.path.basename(c[0]) == "cargo"], [])
        self.assertEqual(
            dcmds,
            [[sys.executable, "-m", "unittest", "discover", "-s", "tools/tests", "-p", "test_release_guard.py", "-v"]],
        )

        # 1c. Workspace Cargo.toml / Cargo.lock / .cargo/* AND crates/eve-server/* diffs still emit all 12 surgical canaries!
        for rust_path in ("Cargo.toml", "Cargo.lock", ".cargo/config.toml", "crates/eve-server/src/services/market_orders.rs"):
            def fake_rust_diff(cmd, cwd, env=None, timeout=None, _p=rust_path):
                if cmd[:3] == ["git", "diff", "--name-only"]:
                    return 0, _p + "\n"
                return 0, ""

            with mock.patch.object(run_review, "sh", side_effect=fake_rust_diff):
                rcmds = run_review.derive_affected_test_commands(REPO_ROOT, "origin/main", "cargo", head="FAKE_SHA")
            for cflt in run_review.SENTINEL_IT_CANARY_TESTS:
                self.assertIn(
                    ["cargo", "test", "-j", "4", "-p", "eve-server", "--test", "it", cflt],
                    rcmds,
                    "%s must emit IT canary %s" % (rust_path, cflt),
                )
            for cflt in run_review.SENTINEL_LIB_CANARY_TESTS:
                self.assertIn(
                    ["cargo", "test", "-j", "4", "-p", "eve-server", "--lib", cflt],
                    rcmds,
                    "%s must emit lib canary %s" % (rust_path, cflt),
                )

        # 2. Python-only `tools/sync_bugs_to_github.py` runs `tools/tests` WITHOUT acquiring a cargo slot!
        def fake_tools_diff(cmd, cwd, env=None, timeout=None):
            if cmd[:3] == ["git", "diff", "--name-only"]:
                return 0, "tools/sync_bugs_to_github.py\n"
            return 0, ""

        with mock.patch.object(run_review, "sh", side_effect=fake_tools_diff):
            tcmds = run_review.derive_affected_test_commands(REPO_ROOT, "origin/main", "cargo", head="FAKE_SHA")
        self.assertEqual(
            tcmds,
            [[sys.executable, "-m", "unittest", "discover", "-s", "tools/tests", "-p", "test_*.py", "-v"]],
        )

        def fake_py_run(cmd, cwd, env=None, timeout=None):
            return 0, "Ran 58 tests in 1.234s\n\nOK\n"

        with tempfile.TemporaryDirectory() as tmp:
            with mock.patch.object(run_review, "sh", side_effect=fake_py_run), mock.patch.object(
                run_review, "derive_affected_test_commands", return_value=tcmds
            ), mock.patch.object(run_review, "_acquire_cargo_test_slot") as mock_slot:
                out_txt, meta = run_review.run_tests(REPO_ROOT, tmp, timeout=30, base="HEAD")
            mock_slot.assert_not_called()
            self.assertEqual(meta["passed"], 58)
            self.assertEqual(meta["failed"], 0)
            self.assertTrue(meta["scoped"])
            self.assertIn("scoped=true", out_txt)

        # 3. Direct `--in-place` `record()` archives via `rl.archive_review` (TT-06)
        rr_src = open(os.path.join(SCRIPTS_DIR, "run_review.py"), encoding="utf-8").read()
        self.assertIn("if not a.from_snapshot:", rr_src)
        self.assertIn("rl.archive_review(root, rec, run_dir)", rr_src)

    def test_tt09_tt10_tt11_arch_debt_custom_scanners_exact_and_stringly_bypass(self):
        with tempfile.TemporaryDirectory() as tmp:
            # Verify all 3 formerly-skipped custom rules (TT-09) + exact unconditional check (TT-10)
            # + uncompiled rule hard failure (TT-09)
            _write(
                os.path.join(tmp, "crates/eve-server/src/services/gm.rs"),
                'pub fn parse(cmd: &str) { let _ = cmd.strip_prefix("/help"); }\n'
                'pub fn bp(x: &S) { let _ = x.ballpark.write(); }\n',
            )
            _write(
                os.path.join(tmp, "crates/eve-server/src/services/system_actor_loop.rs"),
                "pub fn ok(x: &S) { let _ = x.ballpark.write(); }\n",
            )
            _write(
                os.path.join(tmp, "crates/eve-server/src/router/binding.rs"),
                "pub fn allocate_transition_grace_binding_for_departed_kinds() {}\n"
                "pub fn grace_bound_object_for_inflight_invbroker() {}\n",
            )
            _write(
                os.path.join(tmp, "crates/eve-testkit/ratchets/arch_debt_ratchet.json"),
                json.dumps({
                    "version": 1,
                    "patterns": {
                        "slash_command_prefix_parse": {"max_occurrences": 1, "max_files": 1, "strip_literals": False},
                        "router_binding_grace_helpers": {"max_occurrences": 1, "max_files": 1, "path_include": "router/binding.rs"},
                        "ballpark_locks_outside_system_actor": {"max_occurrences": 1, "max_files": 1, "path_exclude_substring": "system_actor"},
                    },
                }),
            )
            self.assertEqual(ratchet_checks.check_arch_debt_ratchet(tmp), [])

            # Regressing each of the 3 non-regex rules MUST fail
            _write(
                os.path.join(tmp, "crates/eve-server/src/services/gm.rs"),
                'pub fn parse(cmd: &str) { let _ = cmd.strip_prefix("/help"); let _ = cmd.starts_with("/who"); }\n'
                'pub fn bp(x: &S) { let _ = x.ballpark.write(); let _ = x.ballpark.read(); }\n',
            )
            _write(
                os.path.join(tmp, "crates/eve-server/src/router/binding.rs"),
                "pub fn grace_bound_object_for_inflight_a() {}\n"
                "pub fn has_transition_grace_b_binding() {}\n",
            )
            viols = ratchet_checks.check_arch_debt_ratchet(tmp)
            v_txt = "\n".join(v[1] for v in viols)
            self.assertIn("slash_command_prefix_parse", v_txt)
            self.assertIn("router_binding_grace_helpers", v_txt)
            self.assertIn("ballpark_locks_outside_system_actor", v_txt)

            # TT-09: Unknown rule without regex/literals/custom scanner MUST fail hard (never silently skipped!)
            _write(
                os.path.join(tmp, "crates/eve-testkit/ratchets/arch_debt_ratchet.json"),
                json.dumps({"version": 1, "patterns": {"unwired_mystery_rule": {"max_occurrences": 5, "max_files": 2}}}),
            )
            unwired = ratchet_checks.check_arch_debt_ratchet(tmp)
            self.assertEqual(len(unwired), 1)
            self.assertIn("unwired_mystery_rule", unwired[0][1])

            # #1538: zero_required rules stay strictly pinned at 0 (v2 rejects non-empty baseline or any occurrence),
            # while lowering a non-zero per-file count passes without editing the baseline!
            _write(
                os.path.join(tmp, "crates/eve-testkit/ratchets/arch_debt_ratchet.json"),
                json.dumps({
                    "version": 2,
                    "patterns": {
                        "master_wallet": {"zero_required": True, "regex": r"\bmaster_wallet\b", "files": {"services/gm.rs": 1}},
                    },
                }),
            )
            zero_viols = ratchet_checks.check_arch_debt_ratchet(tmp)
            self.assertTrue(any("zero_required=true" in v[1] for v in zero_viols), zero_viols)

            # TT-11: Companion stringly BridgeRpcError bypass ratchet catches const ERR_*, non-literal code,
            #        helper defs, and helper calls!
            _write(
                os.path.join(tmp, ratchet_checks.STRINGLY_ERR_BYPASS_REL),
                json.dumps({
                    "version": 1,
                    "owning_issue": 1195,
                    "rules": {
                        "const_err_str_defs": {"max_occurrences": 0, "max_files": 0},
                        "bridge_rpc_error_nonlit_code": {"max_occurrences": 0, "max_files": 0},
                        "bridge_rpc_error_helper_defs": {"max_occurrences": 0, "max_files": 0},
                        "bridge_rpc_error_helper_calls": {"max_occurrences": 0, "max_files": 0},
                    },
                }),
            )
            _write(
                os.path.join(tmp, "crates/eve-server/src/services/sneaky.rs"),
                'const ERR_SNEAKY: &str = "Sneaky";\n'
                'fn my_err(code: &str, msg: &str) -> BridgeRpcError {\n'
                '    BridgeRpcError { code: code.into(), message: msg.into(), client_error: None }\n'
                '}\n'
                'pub fn run() -> Result<(), BridgeRpcError> {\n'
                '    Err(my_err(ERR_SNEAKY, "nope"))\n'
                '}\n',
            )
            b_viols = ratchet_checks.check_stringly_error_bypass_ratchet(tmp)
            b_txt = "\n".join(v[1] for v in b_viols)
            for metric in (
                "const_err_str_defs",
                "bridge_rpc_error_nonlit_code",
                "bridge_rpc_error_helper_defs",
                "bridge_rpc_error_helper_calls",
            ):
                self.assertIn(metric, b_txt, "Missing TT-11 metric %s in %s" % (metric, b_viols))

    def test_tt23_anchored_test_summary_parser_and_pending_gap_audit_guard(self):
        # Arbitrary stdout containing "3 failed" MUST NOT corrupt `failed` count (TT-23)
        raw_out = (
            "running 2 tests\n"
            "WARN: 3 failed login attempts retried cleanly\n"
            "test alpha ... ok\n"
            "test beta ... ok\n"
            "test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out\n"
            "Ran 10 tests in 0.123s\n\nOK (skipped=1)\n"
        )
        passed, failed = run_review._parse_test_counts(raw_out)
        self.assertEqual((passed, failed), (11, 0))

        fail_out = (
            "test result: FAILED. 4 passed; 2 failed; 0 ignored; 0 measured; 0 filtered out\n"
            "Ran 8 tests in 0.456s\n\nFAILED (failures=1, errors=2)\n"
        )
        p2, f2 = run_review._parse_test_counts(fail_out)
        self.assertEqual((p2, f2), (9, 5))

        # background_gap_audit refuses provisional/pending test_meta (TT-23)
        with tempfile.TemporaryDirectory() as tmp:
            run_dir = os.path.join(tmp, "20261120-000000")
            ctx = os.path.join(run_dir, "context")
            os.makedirs(ctx, exist_ok=True)
            _write(os.path.join(ctx, "run_meta.json"), json.dumps({
                "ts": "20261120-000000", "head": "abc", "base": "def", "tree": "123",
                "test_meta": {"pending": True, "executed": False},
            }))
            fake_args = mock.Mock(reuse_context=run_dir, model="auto", effort="medium", reviewer_timeout="0s", launcher="agy")
            self.assertEqual(run_review.background_gap_audit(fake_args, tmp, tmp), 3)

    def test_proc01_rubric_enforcement_and_proc12_increment_cap(self):
        # Own-diff P1 (explicit scope) -> promoted to FAIL
        so1 = {
            "verdict": "PASS_WITH_ISSUES",
            "summary": "ok",
            "claims_assessment": [],
            "blocking_findings": [{
                "id": "F-1", "severity": "P1", "scope": "own_diff",
                "title": "Missing auth check", "evidence": "crates/eve-server/src/services/foo.rs:42", "fix": "check",
            }],
        }
        v1, r1 = run_review._enforce_verdict_rubric("PASS_WITH_ISSUES", so1, changed_files=["crates/eve-server/src/services/foo.rs"])
        self.assertEqual(v1, "FAIL", r1)

        # Unscoped P1 citing changed file -> promoted to FAIL
        so2 = {
            "verdict": "PASS_WITH_ISSUES",
            "summary": "ok",
            "claims_assessment": [],
            "blocking_findings": [{
                "id": "F-2", "severity": "P1",
                "title": "Bug in foo", "evidence": "foo.rs:99", "fix": "fix",
            }],
        }
        v2, r2 = run_review._enforce_verdict_rubric("PASS_WITH_ISSUES", so2, changed_files=["crates/eve-server/src/services/foo.rs"])
        self.assertEqual(v2, "FAIL", r2)

        # Flaky/failing existing-test finding -> promoted to FAIL even if labeled pre_existing (#1370)
        so3 = {
            "verdict": "PASS_WITH_ISSUES",
            "summary": "ok",
            "claims_assessment": [],
            "blocking_findings": [{
                "id": "F-3", "severity": "P1", "scope": "pre_existing",
                "title": "Existing test gh998 is now flaky", "evidence": "agents_tests.rs:10", "fix": "sort",
            }],
        }
        v3, r3 = run_review._enforce_verdict_rubric("PASS_WITH_ISSUES", so3, changed_files=["crates/eve-server/src/services/other.rs"])
        self.assertEqual(v3, "FAIL", r3)

        # Strictly pre-existing non-regression P1 outside diff -> stays PASS_WITH_ISSUES
        so4 = {
            "verdict": "PASS_WITH_ISSUES",
            "summary": "ok",
            "claims_assessment": [],
            "blocking_findings": [{
                "id": "F-4", "severity": "P1", "scope": "pre_existing",
                "title": "Pre-existing tech debt in unrelated handler", "evidence": "crates/eve-server/src/services/unrelated.rs:50", "fix": "later",
            }],
        }
        v4, r4 = run_review._enforce_verdict_rubric("PASS_WITH_ISSUES", so4, changed_files=["crates/eve-server/src/services/foo.rs"])
        self.assertEqual(v4, "PASS_WITH_ISSUES", r4)

        # PROC-12 (amended 2026-11-30): 60-file / 8,000-line increment cap removed; report-only for all tracks.
        with tempfile.TemporaryDirectory() as tmp:
            cpath = os.path.join(tmp, "claims.md")
            _write(cpath, "increment-size: allow big refactor 9500 lines reason here\n")
            with mock.patch.object(preflight, "increment_size", return_value=(120, 15000)):
                clean_env = {k: v for k, v in os.environ.items() if k != "EVOMU_ALLOW_LARGE_INCREMENT"}
                with mock.patch.dict(os.environ, clean_env, clear=True):
                    self.assertEqual(preflight.lint_increment_size(tmp, None), [])
                    self.assertEqual(preflight.lint_increment_size(tmp, cpath), [])
                with mock.patch.dict(os.environ, {"EVOMU_ALLOW_LARGE_INCREMENT": "1"}):
                    self.assertEqual(preflight.lint_increment_size(tmp, cpath), [])
            self.assertEqual(
                preflight.format_increment_size_report((120, 15000)),
                "files=120 lines=15000 cap=removed mode=report_only violations=0",
            )
            self.assertIsNone(preflight.format_increment_size_report(None))
            # Legacy `increment-size:` directives in in-flight claims files are gracefully ignored by lint_claims.
            self.assertEqual(preflight.lint_claims(tmp, "increment-size: allow legacy 9500 lines\n", "", {}), [])
            with open(os.path.join(SCRIPTS_DIR, "run_review.py"), encoding="utf-8") as fh:
                rr_src = fh.read()
            self.assertNotIn("ORCHESTRATOR-INCREMENT-TOO-LARGE", rr_src)
            self.assertIn("mode=report_only violations=0", rr_src)
            prompt_txt = run_review.build_prompt(tmp, has_claims=True, mode="claims")
            self.assertIn("increment_size.txt", prompt_txt)
            self.assertIn("no file/line cap", prompt_txt)

    def test_surgical_historical_canaries_and_t1_to_t6_rules(self):
        # 1. Explicit exclusions must NEVER appear in sentinels
        all_sentinels = (
            set(run_review.SENTINEL_IT_FILTERS)
            | set(run_review.SENTINEL_IT_CANARY_TESTS)
            | set(run_review.SENTINEL_LIB_CANARY_TESTS)
        )
        for forbidden in (
            "test_homefront_drifter_triglavian_and_metaliminal_storms_e2e",
            "esi_server_tcp_roundtrip_chunked_and_error_guards",
            "rpc_negative_matrix",
            "test_phase_t_t3_",
            "test_phase_t_t5_",
        ):
            self.assertFalse(any(forbidden in s for s in all_sentinels), "Forbidden sentinel: %s" % forbidden)
        self.assertNotIn("system", all_sentinels, "Unfiltered `system` IT filter would drag in tooling-dependent t3/t5")

        # 2. Verify all 20 canary test fn names + all T1..T6 test fn names exist in HEAD crates/
        all_named_tests = (
            list(run_review.SENTINEL_IT_CANARY_TESTS)
            + list(run_review.SENTINEL_LIB_CANARY_TESTS)
            + [run_review.T1_CLIENT_CONTRACT_TEST]
            + list(run_review.T2_DESTINY_IT_TESTS)
            + list(run_review.T3_CORP_IT_TESTS)
            + list(run_review.T3_CORP_LIB_TESTS)
            + list(run_review.T4_COMBAT_MODULE_IT_TESTS)
            + list(run_review.T4_COMBAT_MODULE_LIB_TESTS)
            + list(run_review.T5_STRUCTURE_IT_TESTS)
            + [run_review.T6_PROTO_LIB_TEST]
        )
        for full_t in all_named_tests:
            fn_name = full_t.rsplit("::", 1)[-1]
            rc_g, out_g = run_review.sh(["git", "grep", "-n", "fn %s(" % fn_name, "--", "crates/"], REPO_ROOT)
            self.assertEqual(rc_g, 0, "Canary/trigger test fn `%s` (%s) not found in crates/!" % (fn_name, full_t))

        def run_for(paths, diff_u0=""):
            def fake_sh(cmd, cwd, env=None, timeout=None):
                if cmd[:3] == ["git", "diff", "--name-only"]:
                    return 0, "\n".join(paths) + "\n"
                if cmd[:3] == ["git", "diff", "-U0"]:
                    return 0, diff_u0
                return 0, ""

            with mock.patch.object(run_review, "sh", side_effect=fake_sh):
                return run_review.derive_affected_test_commands(REPO_ROOT, "origin/main", "cargo", head="FAKE_SHA")

        # 3. Any Rust change emits all 12 IT canaries (incl. S-8 + security_auditor_flags scanners)
        #    and all 8 lib canaries (incl. 5 crate-wide source scanners), while never emitting
        #    tooling-dependent `test_phase_t_t3_*` / `test_phase_t_t5_*` or bare `system`.
        expected_it_scanners = (
            "system::test_phase_0_s8_transactional_snapshot_mutation_and_no_early_return_err",
            "security_auditor_flags::test_s10_doc_reconciliation_and_labels",
            "security_auditor_flags::test_e05_lock_rank_ratchet_has_no_stale_or_line_keyed_entries",
        )
        expected_lib_scanners = (
            "system_actor::system_actor_tests::non_test_eve_server_has_no_poison_dropping_ballpark_or_actor_state_lock_patterns",
            "services::pve_content_providers::pve_content_providers_tests::no_hidden_lazy_seed_calls_in_production_router_or_services",
            "router::rpc_fault_policy::rpc_error_facts_services_closure_tests::crate_wide_production_sources_have_zero_raw_amended_live_error_sites",
            "router::rpc_registry::rpc_registry_tests::compiled_rpc_module_files_match_disk_and_have_non_empty_entries",
            "router::slash_registry::slash_registry_tests::shrink_only_legacy_slash_prefix_parsing_outside_registry",
        )
        for crate_path in (
            "crates/eve-server/src/services/market_orders.rs",
            "crates/eve-db/src/world_snapshot.rs",
        ):
            basic_cmds = run_for([crate_path])
            for cflt in run_review.SENTINEL_IT_CANARY_TESTS:
                self.assertIn(["cargo", "test", "-j", "4", "-p", "eve-server", "--test", "it", cflt], basic_cmds)
            for cflt in run_review.SENTINEL_LIB_CANARY_TESTS:
                self.assertIn(["cargo", "test", "-j", "4", "-p", "eve-server", "--lib", cflt], basic_cmds)
            for sflt in expected_it_scanners:
                self.assertIn(["cargo", "test", "-j", "4", "-p", "eve-server", "--test", "it", sflt], basic_cmds)
            for sflt in expected_lib_scanners:
                self.assertIn(["cargo", "test", "-j", "4", "-p", "eve-server", "--lib", sflt], basic_cmds)
            self.assertNotIn(["cargo", "test", "-j", "4", "-p", "eve-server", "--test", "it", "system"], basic_cmds)
            for cmd in basic_cmds:
                joined = " ".join(cmd)
                self.assertNotIn("test_phase_t_t3_", joined)
                self.assertNotIn("test_phase_t_t5_", joined)

        # 3b. When reverse-dep or direct selection picks `it::system`, it MUST emit `-- --skip test_phase_t_t3_
        #     --skip test_phase_t_t5_` and stay unmerged through coalescing and sharding.
        expected_sys_skip_cmd = [
            "cargo", "test", "-j", "4", "-p", "eve-server", "--test", "it", "system",
            "--", "--skip", "test_phase_t_t3_", "--skip", "test_phase_t_t5_",
        ]
        revdep_sys_cmds = run_for(
            ["crates/eve-server/src/services/cosmetics_helper.rs"],
            diff_u0=(
                "+++ b/crates/eve-server/src/services/cosmetics_helper.rs\n"
                "@@ -1 +1 @@\n"
                '+let _ = ("shipCosmeticsMgr", "GiveSkin", "ApplySkinToShip", "ActivateSkinLicense");\n'
            ),
        )
        direct_sys_cmds = run_for(["crates/eve-server/tests/it/system.rs"])
        for label, sys_cmds in (("reverse-dep", revdep_sys_cmds), ("direct", direct_sys_cmds)):
            self.assertIn(expected_sys_skip_cmd, sys_cmds, "%s did not emit skipped system IT cmd" % label)
            self.assertNotIn(["cargo", "test", "-j", "4", "-p", "eve-server", "--test", "it", "system"], sys_cmds)
            sys_coalesced = run_review._coalesce_cargo_test_commands(sys_cmds)
            self.assertIn(expected_sys_skip_cmd, sys_coalesced, "%s coalescing dropped/merged system --skip" % label)
        shard_spec = run_review._parse_eve_server_shard_cmd(expected_sys_skip_cmd)
        self.assertIsNotNone(shard_spec)
        self.assertEqual(shard_spec[1], ["--skip", "test_phase_t_t3_", "--skip", "test_phase_t_t5_"])
        self.assertEqual(shard_spec[2], ["system"])

        # 4. T1..T6 path-triggered rules
        # T1 via client_error.rs and via BridgeRpcError diff
        t1_cmds = run_for(["crates/eve-proto/src/client_error.rs"])
        self.assertIn(["cargo", "test", "-j", "4", "-p", "eve-testkit", "--lib", run_review.T1_CLIENT_CONTRACT_TEST], t1_cmds)
        t1_diff_cmds = run_for(
            ["crates/eve-server/src/services/market_orders.rs"],
            diff_u0="+++ b/crates/eve-server/src/services/market_orders.rs\n@@ -1 +1 @@\n+Err(BridgeRpcError::new())\n",
        )
        self.assertIn(["cargo", "test", "-j", "4", "-p", "eve-testkit", "--lib", run_review.T1_CLIENT_CONTRACT_TEST], t1_diff_cmds)

        # T2 via crates/eve-destiny/ and space_warp_jump.rs
        t2_cmds = run_for(["crates/eve-server/src/services/space_warp_jump.rs"])
        self.assertIn(["cargo", "test", "-j", "4", "-p", "eve-destiny", "--lib"], t2_cmds)
        self.assertIn(["cargo", "test", "-j", "4", "-p", "eve-destiny", "--test", "t11_destiny_differential"], t2_cmds)
        for tflt in run_review.T2_DESTINY_IT_TESTS:
            self.assertIn(["cargo", "test", "-j", "4", "-p", "eve-server", "--test", "it", tflt], t2_cmds)

        # T3 via crates/eve-db/src/characters.rs and corp_governance.rs
        t3_cmds = run_for(["crates/eve-db/src/characters.rs"])
        for tflt in run_review.T3_CORP_IT_TESTS:
            self.assertIn(["cargo", "test", "-j", "4", "-p", "eve-server", "--test", "it", tflt], t3_cmds)
        for tflt in run_review.T3_CORP_LIB_TESTS:
            self.assertIn(["cargo", "test", "-j", "4", "-p", "eve-server", "--lib", tflt], t3_cmds)

        # T4 via fitting_module_cycles.rs and eve-proto/src/marshal.rs
        for t4_p in ("crates/eve-server/src/services/fitting_module_cycles.rs", "crates/eve-proto/src/marshal.rs"):
            t4_cmds = run_for([t4_p])
            for tflt in run_review.T4_COMBAT_MODULE_IT_TESTS:
                self.assertIn(["cargo", "test", "-j", "4", "-p", "eve-server", "--test", "it", tflt], t4_cmds)
            for tflt in run_review.T4_COMBAT_MODULE_LIB_TESTS:
                self.assertIn(["cargo", "test", "-j", "4", "-p", "eve-server", "--lib", tflt], t4_cmds)

        # T5 via structure_upwell_ops.rs
        t5_cmds = run_for(["crates/eve-server/src/services/structure_upwell_ops.rs"])
        for tflt in run_review.T5_STRUCTURE_IT_TESTS:
            self.assertIn(["cargo", "test", "-j", "4", "-p", "eve-server", "--test", "it", tflt], t5_cmds)

        # T6 via quasar_gateway.rs
        t6_cmds = run_for(["crates/eve-server/src/quasar_gateway.rs"])
        self.assertIn(["cargo", "test", "-j", "4", "-p", "eve-proto", "--lib", run_review.T6_PROTO_LIB_TEST], t6_cmds)

        # Test-only files must NOT spuriously fire T3/T4/T5
        t_only_cmds = run_for(["crates/eve-server/src/services/structure_upwell_ops_tests.rs"])
        for tflt in run_review.T5_STRUCTURE_IT_TESTS:
            self.assertNotIn(["cargo", "test", "-j", "4", "-p", "eve-server", "--test", "it", tflt], t_only_cmds)

    def test_tt24_doc_policy_alignment(self):
        # SKILL.md and AGENTS.md must align with final_gate.py (no stale "primary model only" or Opus 5.5 High claim)
        skill_txt = open(os.path.join(SKILL_DIR, "SKILL.md"), encoding="utf-8").read()
        agents_txt = open(os.path.join(REPO_ROOT, "AGENTS.md"), encoding="utf-8").read()
        self.assertNotIn("The final gate still requires a PASS from the primary model", skill_txt)
        self.assertNotIn("The final gate still needs a PASS from the primary model", agents_txt)
        self.assertNotIn("Opus 5.5 High", agents_txt)
        self.assertIn("EVOMU_FINAL_REVIEW_CHAIN", skill_txt)
        self.assertIn("EVOMU_FINAL_REVIEW_CHAIN", agents_txt)
        self.assertIn("tools/client-harness/", skill_txt)
        self.assertIn("tools/client-harness/", agents_txt)
        with open(os.path.join(SKILL_DIR, "references", "reviewer_brief.md"), encoding="utf-8") as fh:
            brief_txt = fh.read()
        self.assertNotIn("INCREMENT_TOO_LARGE", skill_txt)
        self.assertNotIn("INCREMENT_TOO_LARGE", agents_txt)
        self.assertIn("no file/line cap", brief_txt)

    def test_1538_per_file_ratchets_auto_tighten_and_no_nonzero_equality(self):
        import tighten_ratchets  # noqa: E402

        # 1. Acceptance criterion: zero non-zero equality comparisons remain in ratchet_checks.py
        with open(os.path.join(SCRIPTS_DIR, "ratchet_checks.py"), encoding="utf-8") as fh:
            rc_src = fh.read()
        self.assertNotIn("dropped below exact ratchet", rc_src)
        self.assertNotIn("dropped below falling ratchet", rc_src)
        self.assertNotIn("without removing from", rc_src)

        with tempfile.TemporaryDirectory() as tmp:
            # Verify sequencer_set_state_rewrites scanner counts (1 restamp_ fn + 1 copy_from_slice = 2)
            _write(os.path.join(tmp, "crates/eve-server/src/router/client_compat.rs"), _minimal_client_compat_rs())
            _write(
                os.path.join(tmp, "crates/eve-server/src/outbound_sequencer.rs"),
                "pub fn restamp_frame() { let mut a = [0u8; 4]; a.copy_from_slice(&[1,2,3,4]); }\n",
            )
            dirty_cc = ratchet_checks.scan_client_compat_per_file(tmp)
            self.assertEqual(
                dirty_cc["counters"]["sequencer_set_state_rewrites"],
                {"crates/eve-server/src/outbound_sequencer.rs": 2},
            )
            # Clean client_compat debt so zero_required=True on all 10 client_compat counters (#933) passes migrate_v2
            os.remove(os.path.join(tmp, "crates/eve-server/src/router/client_compat.rs"))
            _write(os.path.join(tmp, "crates/eve-server/src/outbound_sequencer.rs"), "pub fn send_frame() {}\n")

            # Build minimal synthetic repo with v2 arch_debt, v2 client_compat (zero-locked), v2 untyped_user_error, v2 stringly_bypass
            _write(
                os.path.join(tmp, "crates/eve-server/src/services/alpha.rs"),
                "pub fn a(x: &mut Map) {\n"
                "  x.items.insert(1, 2);\n"
                "  let _ = BridgeRpcError::user_error(\"A\", \"msg\");\n"
                "  const ERR_A: &str = \"A\";\n"
                "}\n",
            )
            _write(
                os.path.join(tmp, "crates/eve-server/src/services/beta.rs"),
                "pub fn b(x: &mut Map) {\n"
                "  x.items.insert(3, 4);\n"
                "  x.items.insert(5, 6);\n"
                "  let _ = BridgeRpcError::user_error(\"B\", \"msg\");\n"
                "}\n",
            )
            # Start with v1 templates, migrate via migrate_v2 -> exact v2 baselines
            _write(
                os.path.join(tmp, "crates/eve-testkit/ratchets/arch_debt_ratchet.json"),
                json.dumps({
                    "version": 1,
                    "patterns": {
                        "master_wallet": {"max_occurrences": 0, "max_files": 0, "zero_required": True, "regex": r"\bmaster_wallet\b"},
                        "items_insert": {"max_occurrences": 3, "max_files": 2, "owning_issue": 1194, "regex": r"\bitems\s*\.\s*insert\s*\("},
                    },
                }),
            )
            _write(
                os.path.join(tmp, "crates/eve-testkit/ratchets/client_compat_ratchet.json"),
                json.dumps({"version": 1, "max_transport_differing_replies": 7}),
            )
            _write(
                os.path.join(tmp, ratchet_checks.STRINGLY_ERR_BYPASS_REL),
                json.dumps({"version": 1, "owning_issue": 1195, "rules": {}}),
            )
            written = tighten_ratchets.migrate_v2(tmp)
            self.assertEqual(len(written), 4)
            self.assertEqual(ratchet_checks.check_all_ratchets(tmp, cache_path=os.path.join(tmp, "c.json")), [])

            cc_v2 = ratchet_checks._read_json(os.path.join(tmp, "crates/eve-testkit/ratchets/client_compat_ratchet.json"))
            self.assertEqual(cc_v2["version"], 2)
            self.assertEqual(cc_v2["counters"], {k: {} for k in ratchet_checks.CLIENT_COMPAT_COUNTER_KEYS})
            self.assertEqual(cc_v2["max_transport_differing_replies"], 7)

            # 2. Two branches each removing different sites (alpha removes items.insert & user_error; beta lowers items.insert 2->1)
            #    WITHOUT editing any baseline JSON -> passes cleanly with zero violations!
            _write(os.path.join(tmp, "crates/eve-server/src/services/alpha.rs"), "pub fn a() {}\n")
            _write(
                os.path.join(tmp, "crates/eve-server/src/services/beta.rs"),
                "pub fn b(x: &mut Map) {\n"
                "  x.items.insert(3, 4);\n"
                "  let _ = BridgeRpcError::user_error(\"B\", \"msg\");\n"
                "}\n",
            )
            self.assertEqual(ratchet_checks.check_all_ratchets(tmp, cache_path=os.path.join(tmp, "c.json")), [])

            # 3. Auto-tightener lowers beta (2->1) and deletes alpha (1->0) across all affected v2 files mechanically!
            changed, slack, regs = tighten_ratchets.tighten_ratchets(tmp, write=True)
            self.assertEqual(regs, [])
            self.assertGreater(slack, 0)
            self.assertIn("crates/eve-testkit/ratchets/arch_debt_ratchet.json", changed)
            self.assertIn("crates/eve-testkit/ratchets/untyped_user_error_ratchet.json", changed)
            self.assertIn(ratchet_checks.STRINGLY_ERR_BYPASS_REL, changed)

            ad_after = ratchet_checks._read_json(os.path.join(tmp, "crates/eve-testkit/ratchets/arch_debt_ratchet.json"))
            self.assertEqual(ad_after["patterns"]["items_insert"]["files"], {"services/beta.rs": 1})
            ue_after = ratchet_checks._read_json(os.path.join(tmp, "crates/eve-testkit/ratchets/untyped_user_error_ratchet.json"))
            self.assertEqual(ue_after["files"], {"services/beta.rs": 1})
            # Re-checking after tightening shows 0 slack
            changed2, slack2, regs2 = tighten_ratchets.tighten_ratchets(tmp, write=False)
            self.assertEqual((changed2, slack2, regs2), ([], 0, []))

            # 4. Adding a site back to an unlisted file (alpha.rs, implicit baseline 0) fails hard,
            #    and tighten_ratchets refuses to raise baselines!
            _write(
                os.path.join(tmp, "crates/eve-server/src/services/alpha.rs"),
                "pub fn a(x: &mut Map) { x.items.insert(9, 9); let _ = BridgeRpcError::user_error(\"Z\", \"m\"); }\n",
            )
            viols = ratchet_checks.check_all_ratchets(tmp, cache_path=os.path.join(tmp, "c.json"))
            vcats = {v[0] for v in viols}
            self.assertIn("RATCHET_ARCH_DEBT", vcats)
            self.assertIn("RATCHET_UNTYPED_USER_ERROR", vcats)
            _, _, regs3 = tighten_ratchets.tighten_ratchets(tmp, write=True)
            self.assertGreaterEqual(len(regs3), 2)
            # Baseline must NOT have been raised by tighten_ratchets
            ad_still = ratchet_checks._read_json(os.path.join(tmp, "crates/eve-testkit/ratchets/arch_debt_ratchet.json"))
            self.assertEqual(ad_still["patterns"]["items_insert"]["files"], {"services/beta.rs": 1})

        # 5. Live repo verification: dump-counts-json & check_all_ratchets & zero regressions
        live_counts = tighten_ratchets.collect_all_counts(REPO_ROOT)
        self.assertGreaterEqual(len(live_counts["arch_debt"]), 19)
        self.assertEqual(set(live_counts["client_compat"]["counters"].keys()), set(ratchet_checks.CLIENT_COMPAT_COUNTER_KEYS))
        self.assertGreater(sum(live_counts["untyped_user_error"].values()), 0)
        self.assertEqual(set(live_counts["test_fixture"].keys()), set(ratchet_checks.TEST_FIXTURE_PATTERNS))
        self.assertEqual(ratchet_checks.check_all_ratchets(REPO_ROOT), [])
        # Feature branches cannot edit .agents/ ratchets, so debt-reducing branches legitimately have sb_slack > 0 until post-merge tightening.
        _, _, sb_regs = tighten_ratchets.tighten_ratchets(REPO_ROOT, write=False, targets=("stringly_error_bypass",))
        self.assertEqual(sb_regs, [])

    def test_1540_test_fixture_ratchet_parity_enforcement_and_tightening(self):
        import tighten_ratchets  # noqa: E402

        # 1. Exact scanner parity on clean & dirty snippets mirroring crates/eve-testkit/src/test_fixture_ratchet.rs
        clean_src = (
            "// SessionState { comment }\n"
            "/* SessionState { nested /* comment */ } let _ = dispatch_rpc(); */\n"
            "// let _ = ctx.dispatch_rpc(&mut s, \"svc\", None, \"M\", &[], &kw, None).await;\n"
            "let text = \"SessionState { literal } let _ = dispatch_rpc();\";\n"
            "let mut sess = SessionState::new(100);\n"
            "let rep = harness.call_ok(\"account\", None, \"GetCashBalance\", &[], &kw).await;\n"
            "let _unused_local = 42;\n"
            "let _ = std::fs::remove_file(\"/tmp/none\");\n"
            "let _ = plain_non_method_call(1);\n"
            "let _ = crate::call(1);\n"
        )
        self.assertEqual(ratchet_checks.count_hand_built_sessions(clean_src), 0)
        self.assertEqual(ratchet_checks.count_discarded_rpc_results(clean_src), 0)

        dirty_src = (
            "let s1 = SessionState { session_id: 1, ..Default::default() };\n"
            "let s2 = SessionState { session_id: 2, ..Default::default() };\n"
            "let _ = ctx.dispatch_rpc(&mut sess, \"a\", None, \"B\", &[], &kw, None).await;\n"
            "let _ = ctx.dispatch_rpc(&mut sess, \"a\", None, \"C\", &[], &kw, None).await.expect(\"C\");\n"
            "let _ = harness.call(\"a\", None, \"D\", &[], &kw).await;\n"
            "let _ = call_rpc(&ctx, &mut sess, \"a\", \"E\", &[]).await;\n"
            "let _ = gm.call_wire(\"a\", None, \"F\", &[], &kw).await;\n"
            "let _act_rep = harness.call_ok(\"dogmaIM\", None, \"Activate\", &[], &kw).await;\n"
            "let _lock_rep = wire_session_call_ok(&mut s, \"target\", \"AddTarget\", &[]).await;\n"
        )
        self.assertEqual(ratchet_checks.count_hand_built_sessions(dirty_src), 2)
        self.assertEqual(ratchet_checks.count_discarded_rpc_results(dirty_src), 7)

        # Function/closure return types (`-> SessionState {`, multiline, path-qualified) must NOT count as
        # hand-built struct literals, while actual `SessionState { ... }` literals in every expression position DO.
        return_type_only_src = (
            "pub(crate) async fn login_demo(ctx: &ServerContext) -> SessionState {\n"
            "    SessionState::new(1)\n"
            "}\n"
            "fn multiline(\n"
            "    ctx: &ServerContext,\n"
            ") ->\n"
            "    SessionState\n"
            "{\n"
            "    SessionState::new(2)\n"
            "}\n"
            "fn qualified() -> eve_server::router::SessionState {\n"
            "    eve_server::router::SessionState::new(3)\n"
            "}\n"
            "fn global_path() -> ::eve_server::SessionState {\n"
            "    SessionState::new(4)\n"
            "}\n"
            "fn with_comment() -> /* return type */ SessionState {\n"
            "    SessionState::new(5)\n"
            "}\n"
            "let mk = |id: u64| -> SessionState { SessionState::new(id) };\n"
        )
        self.assertEqual(ratchet_checks.count_hand_built_sessions(return_type_only_src), 0)

        mixed_return_and_literals_src = (
            "fn make_sess(id: u64) -> SessionState {\n"
            "    SessionState { session_id: id, ..Default::default() }\n"
            "}\n"
            "fn more_literals(flag: bool) -> eve_server::router::SessionState {\n"
            "    let a = SessionState { session_id: 1 };\n"
            "    let b = Some(eve_server::router::SessionState { session_id: 2 });\n"
            "    let c = vec![a, SessionState { session_id: 3 }];\n"
            "    let d = match flag {\n"
            "        true => SessionState { session_id: 4 },\n"
            "        false => return SessionState { session_id: 5 },\n"
            "    };\n"
            "    let _ = (b, c);\n"
            "    d\n"
            "}\n"
        )
        self.assertEqual(ratchet_checks.count_hand_built_sessions(mixed_return_and_literals_src), 6)

        # Edge cases: nested let _ = inside block counts once (advances past statement); unmatched `}` stops stmt;
        # whitespace before `.call_ok(` and `rpc`/`rpc_res`/`call_exchange` all match.
        edge_src = (
            "fn f() {\n"
            "    let _ = { let _ = dispatch_rpc(); };\n"
            "    if true { let _ = rpc_res() }\n"
            "    let _x = h . call_ok (1);\n"
            "    let _y = call_exchange(1);\n"
            "    let _z = rpc(1);\n"
            "}\n"
        )
        self.assertEqual(ratchet_checks.count_discarded_rpc_results(edge_src), 5)

        # 2. Synthetic repo: per-file enforcement, umbrella protection, auto-tightening, and regression refusal
        with tempfile.TemporaryDirectory() as tmp:
            a_rel = "crates/eve-server/tests/it/alpha.rs"
            b_rel = "crates/eve-server/tests/it/sub/beta.rs"
            _write(
                os.path.join(tmp, a_rel),
                "fn t() {\n"
                "  let s = SessionState { session_id: 1 };\n"
                "  let _ = harness.call_ok(\"svc\", None, \"M\", &[], &kw).await;\n"
                "}\n",
            )
            _write(
                os.path.join(tmp, b_rel),
                "fn t() {\n"
                "  let s1 = SessionState { session_id: 1 };\n"
                "  let s2 = SessionState { session_id: 2 };\n"
                "  let _ = ctx.dispatch_rpc(&mut s1, \"a\", None, \"B\", &[], &kw, None).await;\n"
                "  let _ = call_rpc(&ctx, &mut s2, \"a\", \"C\", &[]).await;\n"
                "}\n",
            )
            _write(
                os.path.join(tmp, ratchet_checks.TEST_FIXTURE_REL),
                json.dumps({
                    "version": 2,
                    "owning_issue": "#1540",
                    "description": "test",
                    "patterns": {
                        "hand_built_sessions": {"rule": "r1", "zero_required": False, "files": {a_rel: 1, b_rel: 2}},
                        "discarded_rpc_results": {"rule": "r2", "zero_required": False, "files": {a_rel: 1, b_rel: 2}},
                    },
                }),
            )
            self.assertEqual(ratchet_checks.check_all_ratchets(tmp, cache_path=os.path.join(tmp, "c.json")), [])
            self.assertIn(1540, ratchet_checks.protected_umbrella_issues(tmp))
            self.assertEqual(
                tighten_ratchets.tighten_ratchets(tmp, write=False, targets=("test_fixture",)),
                ([], 0, []),
            )

            # Removing debt without touching JSON passes cleanly (no non-zero equality pin)
            _write(os.path.join(tmp, a_rel), "fn t() { let _ = SessionState::new(1); }\n")
            _write(
                os.path.join(tmp, b_rel),
                "fn t() {\n"
                "  let s1 = SessionState { session_id: 1 };\n"
                "  let _ = ctx.dispatch_rpc(&mut s1, \"a\", None, \"B\", &[], &kw, None).await;\n"
                "}\n",
            )
            self.assertEqual(ratchet_checks.check_all_ratchets(tmp, cache_path=os.path.join(tmp, "c.json")), [])

            # Auto-tighten strictly lowers beta (2->1) and deletes alpha (1->0)
            changed, slack, regs = tighten_ratchets.tighten_ratchets(tmp, write=True, targets=("test_fixture",))
            self.assertEqual(regs, [])
            self.assertEqual(slack, 4)
            self.assertEqual(changed, [ratchet_checks.TEST_FIXTURE_REL])
            tf_after = ratchet_checks._read_json(os.path.join(tmp, ratchet_checks.TEST_FIXTURE_REL))
            self.assertEqual(tf_after["patterns"]["hand_built_sessions"]["files"], {b_rel: 1})
            self.assertEqual(tf_after["patterns"]["discarded_rpc_results"]["files"], {b_rel: 1})
            self.assertEqual(
                tighten_ratchets.tighten_ratchets(tmp, write=False, targets=("test_fixture",)),
                ([], 0, []),
            )

            # Adding debt to an unlisted file or increasing beta fails hard, and tighten_ratchets refuses to raise
            _write(os.path.join(tmp, a_rel), "fn t() { let s = SessionState { session_id: 9 }; }\n")
            _write(
                os.path.join(tmp, b_rel),
                "fn t() {\n"
                "  let s1 = SessionState { session_id: 1 };\n"
                "  let _ = ctx.dispatch_rpc(&mut s1, \"a\", None, \"B\", &[], &kw, None).await;\n"
                "  let _ = harness.call(\"a\", None, \"C\", &[], &kw).await;\n"
                "}\n",
            )
            viols = ratchet_checks.check_all_ratchets(tmp, cache_path=os.path.join(tmp, "c.json"))
            self.assertTrue(any(v[0] == "RATCHET_TEST_FIXTURE" and a_rel in v[1] for v in viols), viols)
            self.assertTrue(any(v[0] == "RATCHET_TEST_FIXTURE" and b_rel in v[1] for v in viols), viols)
            _, _, regs2 = tighten_ratchets.tighten_ratchets(tmp, write=True, targets=("test_fixture",))
            self.assertEqual(len(regs2), 2)
            tf_still = ratchet_checks._read_json(os.path.join(tmp, ratchet_checks.TEST_FIXTURE_REL))
            self.assertEqual(tf_still["patterns"]["hand_built_sessions"]["files"], {b_rel: 1})
            self.assertEqual(tf_still["patterns"]["discarded_rpc_results"]["files"], {b_rel: 1})

            # Once all files reach 0 and tighten, #1540 is automatically unprotected
            _write(os.path.join(tmp, a_rel), "fn t() {}\n")
            _write(os.path.join(tmp, b_rel), "fn t() {}\n")
            tighten_ratchets.tighten_ratchets(tmp, write=True, targets=("test_fixture",))
            self.assertNotIn(1540, ratchet_checks.protected_umbrella_issues(tmp))

        # 3. Live repo verification (upper-bound safe so parallel #1540 cleanup tracks never trip false equality)
        live_doc = ratchet_checks._read_json(os.path.join(REPO_ROOT, ratchet_checks.TEST_FIXTURE_REL))
        self.assertEqual(ratchet_checks.check_test_fixture_ratchet(REPO_ROOT), [])
        _, _, tf_regs = tighten_ratchets.tighten_ratchets(REPO_ROOT, write=False, targets=("test_fixture",))
        self.assertEqual(tf_regs, [])
        if any(sum(live_doc["patterns"][p]["files"].values()) > 0 for p in ratchet_checks.TEST_FIXTURE_PATTERNS):
            self.assertIn(1540, ratchet_checks.protected_umbrella_issues(REPO_ROOT))
        # Also confirm --dump-counts-json CLI preserves existing keys and exposes `test_fixture`
        dump_proc = subprocess.run(
            [sys.executable, os.path.join(SCRIPTS_DIR, "tighten_ratchets.py"), "--root", REPO_ROOT, "--dump-counts-json"],
            capture_output=True,
            text=True,
            check=True,
        )
        dumped = json.loads(dump_proc.stdout)
        self.assertTrue(
            {
                "arch_debt",
                "client_compat",
                "untyped_user_error",
                "stringly_error_bypass",
                "test_fixture",
                "system_lifecycle",
            }.issubset(dumped.keys())
        )
        self.assertEqual(set(dumped["test_fixture"].keys()), set(ratchet_checks.TEST_FIXTURE_PATTERNS))
        self.assertEqual(set(dumped["system_lifecycle"].keys()), set(ratchet_checks.SYSTEM_LIFECYCLE_RULES))

    def test_1542_system_lifecycle_ratchet_parity_enforcement_and_tightening(self):
        import tighten_ratchets  # noqa: E402

        # 1. Disguised-call parity mirroring crates/eve-testkit/src/system_lifecycle_ratchet.rs:473-550
        with tempfile.TemporaryDirectory() as tmp:
            _write(
                os.path.join(tmp, "crates/eve-server/src/mod_a.rs"),
                '// ctx.systems.get_or_spawn(30_000_142);\n'
                '/* ctx.systems.get_or_spawn_if_runtime(30_000_142); */\n'
                'pub fn get_or_spawn(&self, id: u32) {}\n'
                'pub fn get_or_spawn_if_runtime(&self, id: u32) {}\n'
                'pub fn disguised_callers(ctx: &Ctx, sys_id: u32) {\n'
                '    let _s1 = "ctx.systems.get_or_spawn(sys_id)";\n'
                '    let _s2 = r#"ctx.systems.get_or_spawn_if_runtime(sys_id)"#;\n'
                '    ctx.systems\n'
                '        .get_or_spawn\n'
                '        (sys_id);\n'
                '    ctx.systems.get_or_spawn_if_runtime /* inline comment */ (sys_id);\n'
                '    SystemRegistry::get_or_spawn(&ctx.systems, sys_id);\n'
                '    (SystemRegistry::get_or_spawn_if_runtime)(&ctx.systems, sys_id);\n'
                '    ctx.systems.get_or_spawn::<fn() -> ()>(sys_id);\n'
                '}\n'
                '#[cfg(test)]\n'
                'mod tests {\n'
                '    #[test]\n'
                '    fn test_only_spawn() { ctx.systems.get_or_spawn(30_000_142); }\n'
                '}\n',
            )
            _write(
                os.path.join(tmp, "crates/eve-server/src/mod_a_tests.rs"),
                "fn t() { ctx.systems.get_or_spawn(1); }\n",
            )
            _write(
                os.path.join(tmp, "crates/eve-server/src/services/helper_caller.rs"),
                'use crate::services::quasar_payment_store_types::ensure_store_catalog_seeded;\n'
                'pub async fn ensure_system_pve_sites_seeded() {}\n'
                '// ensure_rookie_overview_seeded(ctx);\n'
                'pub async fn handler(ctx: &Ctx, sys_id: u32) {\n'
                '    let _lit = "ensure_corp_rec_ads_populated_in_snap(snap)";\n'
                '    Box::pin(ensure_system_pve_sites_seeded /* sneaky */ (ctx, sys_id)).await;\n'
                '    crate::services::pve_homefront_sites::ensure_homefront_sites_for_system_locked\n'
                '        (ctx, reg, sys_id);\n'
                '    (ensure_client_flatbuffer_storage_seeded)("id", "v1", b"1");\n'
                '}\n'
                '#[cfg(test)]\n'
                'fn cfg_test_helper(ctx: &Ctx) { ensure_special_sites_initialized(ctx); }\n',
            )
            _write(
                os.path.join(tmp, "crates/eve-server/src/services/helper_caller_tests.rs"),
                "fn t() { ensure_store_catalog_seeded(snap, sde); }\n",
            )
            _write(
                os.path.join(tmp, "crates/eve-server/src/outside_services.rs"),
                "fn startup(snap: &mut Snap, sde: &Sde) { ensure_store_catalog_seeded(snap, sde); }\n",
            )

            obs = ratchet_checks.scan_system_lifecycle_per_file(tmp)
            self.assertEqual(obs[ratchet_checks.SYSTEM_LIFECYCLE_RULE_GET_OR_SPAWN], {"mod_a.rs": 5})
            self.assertEqual(obs[ratchet_checks.SYSTEM_LIFECYCLE_RULE_SEED_IF_MISSING], {"services/helper_caller.rs": 3})

            sl_path = os.path.join(tmp, ratchet_checks.SYSTEM_LIFECYCLE_REL)
            _write(
                sl_path,
                json.dumps({
                    "version": 2,
                    "description": "synthetic #1542 ratchet",
                    "rules": {
                        ratchet_checks.SYSTEM_LIFECYCLE_RULE_GET_OR_SPAWN: {
                            "zero_required": False,
                            "owning_issue": 1542,
                            "regex": r"\bget_or_spawn(?:_if_runtime)?\s*\(",
                            "description": "spawn rule",
                            "files": {"mod_a.rs": 5},
                        },
                        ratchet_checks.SYSTEM_LIFECYCLE_RULE_SEED_IF_MISSING: {
                            "zero_required": False,
                            "owning_issue": 1542,
                            "path_include": "services/",
                            "regex": "synthetic",
                            "description": "seed rule",
                            "files": {"services/helper_caller.rs": 3},
                        },
                    },
                }),
            )
            self.assertEqual(ratchet_checks.check_all_ratchets(tmp, cache_path=os.path.join(tmp, "c.json")), [])
            self.assertIn(1542, ratchet_checks.protected_umbrella_issues(tmp))
            self.assertEqual(
                tighten_ratchets.tighten_ratchets(tmp, write=False, targets=("system_lifecycle",)),
                ([], 0, []),
            )

            # Reduction passes without touching JSON; auto-tightener strictly lowers and preserves schema
            _write(os.path.join(tmp, "crates/eve-server/src/mod_a.rs"), "pub fn f(c: &Ctx) { c.get_or_spawn(1); }\n")
            _write(os.path.join(tmp, "crates/eve-server/src/services/helper_caller.rs"), "pub fn h() {}\n")
            self.assertEqual(ratchet_checks.check_all_ratchets(tmp, cache_path=os.path.join(tmp, "c.json")), [])
            changed, slack, regs = tighten_ratchets.tighten_ratchets(tmp, write=True, targets=("system_lifecycle",))
            self.assertEqual(regs, [])
            self.assertEqual(slack, 2)
            self.assertEqual(changed, [ratchet_checks.SYSTEM_LIFECYCLE_REL])
            after = ratchet_checks._read_json(sl_path)
            self.assertEqual(set(after.keys()), {"version", "description", "rules"})
            self.assertEqual(after["rules"][ratchet_checks.SYSTEM_LIFECYCLE_RULE_GET_OR_SPAWN]["files"], {"mod_a.rs": 1})
            self.assertEqual(after["rules"][ratchet_checks.SYSTEM_LIFECYCLE_RULE_SEED_IF_MISSING]["files"], {})

            # Regression (+1 in existing file + unlisted services/ file) fails hard; tighten_ratchets refuses to raise
            _write(
                os.path.join(tmp, "crates/eve-server/src/mod_a.rs"),
                "pub fn f(c: &Ctx) { c.get_or_spawn(1); c.get_or_spawn_if_runtime(2); }\n",
            )
            _write(
                os.path.join(tmp, "crates/eve-server/src/services/new_svc.rs"),
                "pub fn g(s: &Sde) { ensure_sde_initialized(s); }\n",
            )
            viols = ratchet_checks.check_all_ratchets(tmp, cache_path=os.path.join(tmp, "c.json"))
            self.assertTrue(any(v[0] == "RATCHET_SYSTEM_LIFECYCLE" and "mod_a.rs" in v[1] for v in viols), viols)
            self.assertTrue(any(v[0] == "RATCHET_SYSTEM_LIFECYCLE" and "services/new_svc.rs" in v[1] for v in viols), viols)
            _, _, regs2 = tighten_ratchets.tighten_ratchets(tmp, write=True, targets=("system_lifecycle",))
            self.assertEqual(len(regs2), 2)
            still = ratchet_checks._read_json(sl_path)
            self.assertEqual(still["rules"][ratchet_checks.SYSTEM_LIFECYCLE_RULE_GET_OR_SPAWN]["files"], {"mod_a.rs": 1})

            # Once all sites hit 0 and tighten, #1542 is automatically unprotected
            _write(os.path.join(tmp, "crates/eve-server/src/mod_a.rs"), "pub fn f() {}\n")
            _write(os.path.join(tmp, "crates/eve-server/src/services/new_svc.rs"), "pub fn g() {}\n")
            tighten_ratchets.tighten_ratchets(tmp, write=True, targets=("system_lifecycle",))
            self.assertNotIn(1542, ratchet_checks.protected_umbrella_issues(tmp))

            # Unknown top-level field rejected (deny_unknown_fields Rust parity)
            bad = ratchet_checks._read_json(sl_path)
            bad["extra_field"] = True
            _write(sl_path, json.dumps(bad))
            bad_viols = ratchet_checks.check_system_lifecycle_ratchet(tmp)
            self.assertTrue(any(v[0] == "RATCHET_SYSTEM_LIFECYCLE" and "unknown top-level" in v[1] for v in bad_viols), bad_viols)

        # 2. Live repo verification & CLI exit 0
        self.assertEqual(ratchet_checks.check_system_lifecycle_ratchet(REPO_ROOT), [])
        _, _, sl_regs = tighten_ratchets.tighten_ratchets(REPO_ROOT, write=False, targets=("system_lifecycle",))
        self.assertEqual(sl_regs, [])
        cli = subprocess.run(
            [sys.executable, os.path.join(SCRIPTS_DIR, "ratchet_checks.py"), REPO_ROOT],
            capture_output=True,
            text=True,
        )
        self.assertEqual(cli.returncode, 0, cli.stdout + cli.stderr)

    def test_arch_check_33_run_review_target_dir_infra_error_retry_and_error_verdict(self):
        from unittest import mock

        # 1. Detector unit checks
        self.assertTrue(
            run_review._detect_cargo_target_infra_error(
                "error: couldn't create a temp dir: No such file or directory (os error 2)\n", 101, failed=0
            )
        )
        self.assertTrue(
            run_review._detect_cargo_target_infra_error(
                "error: failed to write `/tmp/wt/target/debug/deps/libfoo.rmeta`\nCaused by:\n  No such file or directory (os error 2)\n",
                101,
                failed=0,
            )
        )
        self.assertEqual(
            run_review._detect_cargo_target_infra_error(
                "error: couldn't read `crates/eve-server/src/missing.rs`: No such file or directory (os error 2)\n",
                101,
                failed=0,
            ),
            "",
        )
        self.assertEqual(
            run_review._detect_cargo_target_infra_error("error[E0425]: cannot find value `x` in this scope\n", 101, failed=0),
            "",
        )
        self.assertEqual(
            run_review._detect_cargo_target_infra_error(
                "error: couldn't create a temp dir: No such file or directory (os error 2)\n", 101, failed=1
            ),
            "",
        )

        # 2. End-to-end mocked run_tests + _evaluate_post_review_test_gate (ZERO real cargo runs)
        with tempfile.TemporaryDirectory() as tmp:
            sdir = os.path.join(tmp, ".evomu-reviews")
            ctx = os.path.join(sdir, "ctx")
            os.makedirs(ctx, exist_ok=True)
            fake_cmd = [["/opt/homebrew/bin/cargo", "test", "-j", "4", "-p", "eve-server", "--lib", "foo"]]

            # 2a. Attempt 1 hits tempdir os error 2 -> automatic retry succeeds -> PASS preserved, 0 blockers
            calls_a = []
            seq_a = [
                (101, "error: couldn't create a temp dir: No such file or directory (os error 2)\n"),
                (0, "running 4 tests\ntest result: ok. 4 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out\n"),
            ]
            def fake_sh_a(cmd, cwd, env=None, timeout=None):
                if "--list" in cmd:
                    return 0, "foo::t1: test\n\n1 test, 0 benchmarks\n"
                calls_a.append(cmd)
                return seq_a[len(calls_a) - 1]

            with mock.patch.object(run_review, "derive_affected_test_commands", return_value=fake_cmd), \
                 mock.patch.object(run_review, "_acquire_cargo_test_slot", return_value=None), \
                 mock.patch.object(run_review, "_release_cargo_test_slot"), \
                 mock.patch.object(run_review, "sh", side_effect=fake_sh_a):
                text_a, tm_a = run_review.run_tests(tmp, sdir, 60, base="HEAD")
            self.assertEqual(len(calls_a), 2)
            self.assertEqual(tm_a["exit"], 0)
            self.assertEqual(tm_a["passed"], 4)
            self.assertTrue(tm_a["infra_retried"])
            self.assertFalse(tm_a["infra_error"])
            so_a = {"verdict": "PASS", "summary": "ok", "blocking_findings": [], "report_markdown": "body"}
            v_a, _, _ = run_review._evaluate_post_review_test_gate(
                tmp, "HEAD", "HEAD", ctx, text_a, tm_a, "PASS", so_a, state_path=""
            )
            self.assertEqual(v_a, "PASS")
            self.assertEqual(so_a["blocking_findings"], [])

            # 2b. Attempt 1 AND retry both hit target/ os error 2 with 0 failed tests -> ERROR (exit 3), NOT FAIL
            calls_b = []
            err_b = (101, "error: failed to open /tmp/x/target/debug/deps/eve.d: No such file or directory (os error 2)\n")
            def fake_sh_b(cmd, cwd, env=None, timeout=None):
                calls_b.append(cmd)
                return err_b

            with mock.patch.object(run_review, "derive_affected_test_commands", return_value=fake_cmd), \
                 mock.patch.object(run_review, "_acquire_cargo_test_slot", return_value=None), \
                 mock.patch.object(run_review, "_release_cargo_test_slot"), \
                 mock.patch.object(run_review, "sh", side_effect=fake_sh_b):
                text_b, tm_b = run_review.run_tests(tmp, sdir, 60, base="HEAD")
            self.assertEqual(len(calls_b), 2)
            self.assertEqual(tm_b["failed"], 0)
            self.assertTrue(tm_b["infra_retried"])
            self.assertTrue(tm_b["infra_error"])
            so_b = {"verdict": "PASS", "summary": "ok", "blocking_findings": [], "report_markdown": "body"}
            v_b, _, _ = run_review._evaluate_post_review_test_gate(
                tmp, "HEAD", "HEAD", ctx, text_b, tm_b, "PASS", so_b, state_path=""
            )
            self.assertEqual(v_b, "ERROR")
            self.assertEqual(run_review.EXIT.get(v_b, 3), 3)
            self.assertEqual(so_b["blocking_findings"], [])
            self.assertIn("Orchestrator Test Infrastructure Error", so_b["report_markdown"])

            # 2c. Real compile error is NOT retried and records FAIL + ORCHESTRATOR-POST-REVIEW-TEST-FAIL
            calls_c = []
            def fake_sh_c(cmd, cwd, env=None, timeout=None):
                calls_c.append(cmd)
                return (101, "error[E0425]: cannot find value `missing` in this scope\n")

            with mock.patch.object(run_review, "derive_affected_test_commands", return_value=fake_cmd), \
                 mock.patch.object(run_review, "_acquire_cargo_test_slot", return_value=None), \
                 mock.patch.object(run_review, "_release_cargo_test_slot"), \
                 mock.patch.object(run_review, "sh", side_effect=fake_sh_c):
                text_c, tm_c = run_review.run_tests(tmp, sdir, 60, base="HEAD")
            self.assertEqual(len(calls_c), 1)
            self.assertFalse(tm_c["infra_retried"])
            self.assertFalse(tm_c["infra_error"])
            self.assertTrue(tm_c["non_test_failure"])
            so_c = {"verdict": "PASS", "summary": "ok", "blocking_findings": [], "report_markdown": "body"}
            v_c, _, _ = run_review._evaluate_post_review_test_gate(
                tmp, "HEAD", "HEAD", ctx, text_c, tm_c, "PASS", so_c, state_path=""
            )
            self.assertEqual(v_c, "FAIL")
            self.assertEqual(so_c["blocking_findings"][0]["id"], "ORCHESTRATOR-POST-REVIEW-TEST-FAIL")

    def test_arch_check_34_run_review_known_red_main_subtraction_guards(self):
        def _git(cwd, *args):
            p = subprocess.run(["git"] + list(args), cwd=cwd, capture_output=True, text=True, check=True)
            return p.stdout.strip()

        with tempfile.TemporaryDirectory() as tmp:
            repo = os.path.join(tmp, "repo")
            ctx = os.path.join(tmp, "ctx")
            os.makedirs(repo)
            os.makedirs(ctx)
            _git(repo, "init", "-b", "main")
            _git(repo, "config", "user.email", "test@example.com")
            _git(repo, "config", "user.name", "Test")
            _write(os.path.join(repo, "a.txt"), "base\n")
            _git(repo, "add", ".")
            _git(repo, "commit", "-m", "initial commit")
            c0 = _git(repo, "rev-parse", "HEAD")

            # Advance main to c1 (red main commit) and create origin/main ref at c1
            _write(os.path.join(repo, "a.txt"), "red-main\n")
            _git(repo, "add", ".")
            _git(repo, "commit", "-m", "unrelated trunk commit")
            c1 = _git(repo, "rev-parse", "HEAD")
            _git(repo, "update-ref", "refs/remotes/origin/main", c1)

            # Create an unrelated feature branch off c1
            _git(repo, "checkout", "-b", "feat/unrelated", c1)
            _write(os.path.join(repo, "feat.txt"), "feature work\n")
            _git(repo, "add", ".")
            _git(repo, "commit", "-m", "feat: unrelated change (Refs #1540)")
            feat_head = _git(repo, "rev-parse", "HEAD")

            state_path = os.path.join(tmp, "hourly_test_suite_state.json")
            base_state = {
                "status": "FAIL",
                "main_sha": c1,
                "failed_tests": [
                    "mining_advanced::test_mn15_corp_mining_ledger_service_and_observer_tracking",
                    "router::dispatch::dispatch_unit_tests::dispatch_rpc_p0_1350_preauth_gm_role_and_moniker_gates",
                ],
                "p0_issue": {"number": 1587, "title": "[P0][Hourly CI] Full test suite breakage on main"},
            }
            _write(state_path, json.dumps(base_state))

            old_env = os.environ.get("EVOMU_HOURLY_CI_STATE_PATH")
            os.environ["EVOMU_HOURLY_CI_STATE_PATH"] = state_path
            try:
                # 1. Positive (exact + module::test suffix match): verdict stays PASS, 0 blockers, logged in report & tests.txt
                red_text = (
                    "ORCHESTRATOR SUMMARY: exit=101 santa_blocks=0 passed=20 failed=2 scoped=true executed=yes (scoped)\n\n"
                    "test mining_advanced::test_mn15_corp_mining_ledger_service_and_observer_tracking ... FAILED\n"
                    "test dispatch_unit_tests::dispatch_rpc_p0_1350_preauth_gm_role_and_moniker_gates ... FAILED\n"
                    "test result: FAILED. 20 passed; 2 failed; 0 ignored; 0 measured; 0 filtered out\n"
                )
                tm_red = {"exit": 101, "santa_blocks": 0, "passed": 20, "failed": 2, "killed": False, "scoped": True, "non_test_failure": False}
                so1 = {"verdict": "PASS", "summary": "Looks solid.", "blocking_findings": [], "report_markdown": "Review body."}
                v1, text1, tm1 = run_review._evaluate_post_review_test_gate(
                    repo, c1, feat_head, ctx, red_text, tm_red, "PASS", so1
                )
                self.assertEqual(v1, "PASS")
                self.assertEqual(so1["blocking_findings"], [])
                self.assertTrue(tm1.get("red_main_subtracted"))
                self.assertIn("Pre-existing red tests on main (#1587)", text1)
                self.assertIn("Pre-existing red tests on main (#1587)", so1["report_markdown"])
                rendered = run_review.render_report({"verdict": v1, "mode": "claims"}, so1)
                self.assertIn("Pre-existing red tests on main (#1587)", rendered)
                self.assertIn("mining_advanced::test_mn15_corp_mining_ledger_service_and_observer_tracking", rendered)

                # 2. Positive when branch cut at c0 (before c1) while c1 is in origin/main lineage before any fix commit
                _git(repo, "checkout", "-b", "feat/pre-c1", c0)
                _write(os.path.join(repo, "pre.txt"), "pre-c1 work\n")
                _git(repo, "add", ".")
                _git(repo, "commit", "-m", "feat: cut before c1")
                pre_head = _git(repo, "rev-parse", "HEAD")
                so_pre = {"verdict": "PASS_WITH_ISSUES", "summary": "Minor nits.", "blocking_findings": [], "report_markdown": "Body."}
                v_pre, _, _ = run_review._evaluate_post_review_test_gate(
                    repo, c0, pre_head, ctx, red_text, tm_red, "PASS_WITH_ISSUES", so_pre
                )
                self.assertEqual(v_pre, "PASS_WITH_ISSUES")
                self.assertEqual(so_pre["blocking_findings"], [])

                # 3. Negative (mixed pre-existing + new failure): MUST fail hard
                mixed_text = (
                    "ORCHESTRATOR SUMMARY: exit=101 santa_blocks=0 passed=19 failed=2 scoped=true executed=yes (scoped)\n\n"
                    "test mining_advanced::test_mn15_corp_mining_ledger_service_and_observer_tracking ... FAILED\n"
                    "test my_new_module::test_brand_new_regression ... FAILED\n"
                    "test result: FAILED. 19 passed; 2 failed; 0 ignored; 0 measured; 0 filtered out\n"
                )
                so_mix = {"verdict": "PASS", "summary": "ok", "blocking_findings": [], "report_markdown": "Body."}
                v_mix, _, tm_mix = run_review._evaluate_post_review_test_gate(
                    repo, c1, feat_head, ctx, mixed_text, tm_red, "PASS", so_mix
                )
                self.assertEqual(v_mix, "FAIL")
                self.assertEqual(so_mix["blocking_findings"][0]["id"], "ORCHESTRATOR-POST-REVIEW-TEST-FAIL")
                self.assertEqual(tm_mix.get("new_failures"), ["my_new_module::test_brand_new_regression"])

                # 4. Negative (bare test name or partial non-:: prefix collision must NOT match)
                bare_text = (
                    "test test_mn15_corp_mining_ledger_service_and_observer_tracking ... FAILED\n"
                    "test x_mining_advanced::test_mn15_corp_mining_ledger_service_and_observer_tracking ... FAILED\n"
                    "test result: FAILED. 10 passed; 2 failed; 0 ignored; 0 measured; 0 filtered out\n"
                )
                so_bare = {"verdict": "PASS", "summary": "ok", "blocking_findings": [], "report_markdown": "Body."}
                v_bare, _, _ = run_review._evaluate_post_review_test_gate(
                    repo, c1, feat_head, ctx, bare_text, tm_red, "PASS", so_bare
                )
                self.assertEqual(v_bare, "FAIL")

                # 5. Negative (branch claims Fixes #1587 or Closes #1587): subtraction MUST be bypassed!
                for kw in ("Fixes #1587", "Closes #1587"):
                    bname = "hotfix/1587-" + kw.split()[0].lower()
                    _git(repo, "checkout", "-b", bname, c1)
                    _write(os.path.join(repo, bname.replace("/", "_") + ".txt"), "attempt\n")
                    _git(repo, "add", ".")
                    _git(repo, "commit", "-m", "fix(ci): attempt corp fix (%s)" % kw)
                    fix_head = _git(repo, "rev-parse", "HEAD")
                    so_fix = {"verdict": "PASS", "summary": "ok", "blocking_findings": [], "report_markdown": "Body."}
                    v_fix, _, _ = run_review._evaluate_post_review_test_gate(
                        repo, c1, fix_head, ctx, red_text, tm_red, "PASS", so_fix
                    )
                    self.assertEqual(v_fix, "FAIL", "Branch claiming %s must NOT subtract #1587 failures" % kw)
                    self.assertEqual(so_fix["blocking_findings"][0]["id"], "ORCHESTRATOR-POST-REVIEW-TEST-FAIL")

                # 6. Negative (non_test_failure / compile error or final_run=True or unclosed_rows): MUST fail hard
                so_ntf = {"verdict": "PASS", "summary": "ok", "blocking_findings": [], "report_markdown": "Body."}
                v_ntf, _, _ = run_review._evaluate_post_review_test_gate(
                    repo, c1, feat_head, ctx, red_text, dict(tm_red, non_test_failure=True), "PASS", so_ntf
                )
                self.assertEqual(v_ntf, "FAIL")
                so_fin = {"verdict": "PASS", "summary": "ok", "blocking_findings": [], "report_markdown": "Body."}
                v_fin, _, _ = run_review._evaluate_post_review_test_gate(
                    repo, c1, feat_head, ctx, red_text, tm_red, "PASS", so_fin, final_run=True
                )
                self.assertEqual(v_fin, "FAIL")

                # 7. Negative (status != FAIL, missing p0_issue.number, empty failed_tests)
                for bad_patch in ({"status": "PASS"}, {"p0_issue": {}}, {"failed_tests": []}):
                    bad_doc = dict(base_state, **bad_patch)
                    _write(state_path, json.dumps(bad_doc))
                    so_bad = {"verdict": "PASS", "summary": "ok", "blocking_findings": [], "report_markdown": "Body."}
                    v_bad, _, _ = run_review._evaluate_post_review_test_gate(
                        repo, c1, feat_head, ctx, red_text, tm_red, "PASS", so_bad
                    )
                    self.assertEqual(v_bad, "FAIL", "Malformed/non-FAIL state %r must not subtract" % (bad_patch,))

                # 8. Negative (origin/main already moved past a fix commit closing #1587 while state JSON is stale)
                _write(state_path, json.dumps(base_state))
                _git(repo, "checkout", "main")
                _write(os.path.join(repo, "a.txt"), "fixed-on-main\n")
                _git(repo, "add", ".")
                _git(repo, "commit", "-m", "fix(corp): restore role check (Fixes #1587)")
                c2_fixed = _git(repo, "rev-parse", "HEAD")
                _git(repo, "update-ref", "refs/remotes/origin/main", c2_fixed)
                so_stale = {"verdict": "PASS", "summary": "ok", "blocking_findings": [], "report_markdown": "Body."}
                v_stale, _, _ = run_review._evaluate_post_review_test_gate(
                    repo, c1, feat_head, ctx, red_text, tm_red, "PASS", so_stale
                )
                self.assertEqual(v_stale, "FAIL")
            finally:
                if old_env is None:
                    os.environ.pop("EVOMU_HOURLY_CI_STATE_PATH", None)
                else:
                    os.environ["EVOMU_HOURLY_CI_STATE_PATH"] = old_env

    def test_1587_nested_tests_it_submodules_included_in_it_tokens_and_head_it(self):
        from unittest import mock

        # 1. Live repo index must discover nested `tests/it/*/*.rs` submodules recursively
        idx = run_review._load_or_build_reverse_dep_index(REPO_ROOT)
        self.assertIn("operation_replay_and_container_password_notices", idx["it_tokens"])
        self.assertIn("esi_universe_sov_ext_2", idx["it_tokens"])

        # 2. Modifying a nested IT submodule must NOT be silently dropped for either head="HEAD" or explicit commit SHA
        nested_files = [
            "crates/eve-server/tests/it/notify_events/operation_replay_and_container_password_notices.rs",
            "crates/eve-server/tests/it/esi_universe_sov_complete/esi_universe_sov_ext_2.rs",
        ]
        head_sha = subprocess.run(
            ["git", "rev-parse", "HEAD"], cwd=REPO_ROOT, capture_output=True, text=True, check=True
        ).stdout.strip()
        for head_ref in ("HEAD", head_sha):
            def _fake_sh(cmd, cwd, env=None, timeout=None):
                if cmd[:3] == ["git", "diff", "--name-only"]:
                    return 0, "\n".join(nested_files) + "\n"
                if cmd[:3] == ["git", "diff", "-U0"]:
                    return 0, ""
                return 0, ""

            with mock.patch.object(run_review, "sh", side_effect=_fake_sh):
                cmds = run_review.derive_affected_test_commands(REPO_ROOT, "HEAD~1", "cargo", head=head_ref)
            it_filters = [c[-1] for c in cmds if "--test" in c and "it" in c]
            self.assertIn(
                "operation_replay_and_container_password_notices",
                it_filters,
                "nested notify_events IT submodule dropped for head=%s: %s" % (head_ref, cmds),
            )
            self.assertIn(
                "esi_universe_sov_ext_2",
                it_filters,
                "nested esi_universe_sov_complete IT submodule dropped for head=%s: %s" % (head_ref, cmds),
            )

    def test_arch_check_37_claims_head_sha_fast_fail_in_preflight_and_run_review(self):
        import review_lib as rl  # noqa: E402

        head_sha = subprocess.run(
            ["git", "rev-parse", "HEAD"], cwd=REPO_ROOT, capture_output=True, text=True, check=True
        ).stdout.strip()
        short_sha = head_sha[:9]
        parent_sha = subprocess.run(
            ["git", "rev-parse", "HEAD~1"], cwd=REPO_ROOT, capture_output=True, text=True, check=True
        ).stdout.strip()
        stale_sha = "deadbeef1234567890abcdef1234567890abcdef"
        if stale_sha.startswith(head_sha[:7]):
            stale_sha = "cafebabe1234567890abcdef1234567890abcdef"

        with tempfile.TemporaryDirectory() as tmp:
            # 1. All real matching HEAD header formats pass (short, full, case-insensitive)
            matching_headers = [
                "HEAD: %s\n" % short_sha.upper(),
                "- **Branch HEAD:** `%s`\n" % head_sha,
                "- **Reviewed HEAD:** `%s`\n" % short_sha,
                "- **Head Commit:** `%s` (rebased onto `origin/main` `%s`)\n" % (head_sha, parent_sha[:9]),
                "- **Branch / Commit:** `arch/931-t3b-switch` @ `%s`\n" % head_sha,
                "- **Branch / HEAD:** `arch/1194-t1b-corp-actor` at `%s` (`0` commits behind `origin/main` `%s`).\n" % (head_sha, parent_sha[:9]),
                "- **Branch / Base / Commit:** `feat/x` at commit `%s`, cleanly rebased onto `origin/main` `%s`\n" % (head_sha, parent_sha),
                "- `%s` (`HEAD`): `fix: something`\n" % head_sha,
                "Commit `%s` (`%s`, based on `%s`) fixes the thing.\n" % (head_sha, short_sha, parent_sha[:9]),
            ]
            for idx, body in enumerate(matching_headers):
                p = os.path.join(tmp, "match_%d.md" % idx)
                _write(p, body)
                self.assertEqual(
                    rl.check_claims_head_sha(REPO_ROOT, p, target_commit="HEAD"),
                    [],
                    "Expected matching HEAD header #%d to pass: %r" % (idx, body),
                )

            # 2. Base / origin/main / historical body SHAs & no-HEAD claims MUST NOT false-positive
            no_head_cases = [
                "# Claims without any commit SHA\n- Changed foo and bar.\n",
                "- **Base:** `origin/main` (`%s`)\n"
                "- **Base commit (`origin/main`):** `%s`\n"
                "- **Base SHA (`origin/main` pre-rebase):** `%s`\n"
                "- **Merge-Base / Trunk:** Rebased onto `%s`; current `origin/main` is at `%s`.\n"
                "- **Branch / Base:** `arch/1540-t4b` (branched from `%s`)\n"
                "- **Branch:** `feat/x` (`origin/main` merged cleanly at `%s`)\n"
                "- **Status:** `NO_CARGO_READY`\n"
                "## Root Cause\n"
                "- Commit `%s` updated legacy logic.\n"
                "```\nHEAD: %s\n```\n"
                % (
                    stale_sha[:9],
                    stale_sha,
                    stale_sha,
                    stale_sha,
                    stale_sha,
                    stale_sha[:9],
                    stale_sha,
                    stale_sha[:9],
                    stale_sha,
                ),
            ]
            for idx, body in enumerate(no_head_cases):
                p = os.path.join(tmp, "no_head_%d.md" % idx)
                _write(p, body)
                self.assertEqual(
                    rl.extract_declared_claims_head_shas(body),
                    [],
                    "False-positive HEAD SHA extracted from non-HEAD case #%d" % idx,
                )
                self.assertEqual(rl.check_claims_head_sha(REPO_ROOT, p, target_commit="HEAD"), [])

            # 3. Mismatched HEAD SHA (like #931 3B-1 stale pre-rebase HEAD) fails fast in library, preflight, and run_review
            stale_claims = os.path.join(tmp, "stale_claims.md")
            _write(
                stale_claims,
                "# Claims\n"
                "- **Branch / Commit:** `arch/931-t3b-switch` @ `%s`\n"
                "- **Merge-Base / Trunk:** Rebased onto `%s`\n"
                % (stale_sha, parent_sha),
            )
            viols = rl.check_claims_head_sha(REPO_ROOT, stale_claims, target_commit="HEAD")
            self.assertEqual(len(viols), 1)
            self.assertEqual(viols[0][0], "CLAIMS_STALE_HEAD_SHA")
            self.assertIn(stale_sha, viols[0][1])
            self.assertIn(head_sha[:12], viols[0][1])

            # 3a. preflight.py --early-only --claims <stale> fails fast non-zero in < 2s (warm < 1s)
            preflight_py = os.path.join(SCRIPTS_DIR, "preflight.py")
            pf_proc = subprocess.run(
                [sys.executable, preflight_py, "--early-only", "--claims", stale_claims],
                cwd=REPO_ROOT,
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(pf_proc.returncode, 0, pf_proc.stdout + pf_proc.stderr)
            self.assertIn("CLAIMS_STALE_HEAD_SHA", pf_proc.stdout + pf_proc.stderr)
            self.assertIn(stale_sha, pf_proc.stdout + pf_proc.stderr)
            self.assertIn(head_sha[:12], pf_proc.stdout + pf_proc.stderr)

            # 3b. run_review.py (both default snapshot mode and --in-place) fails fast in < 1s BEFORE snapshot/cargo/LLM
            run_review_py = os.path.join(SCRIPTS_DIR, "run_review.py")
            for extra_args in ([], ["--in-place"]):
                t0 = time.monotonic()
                rr_proc = subprocess.run(
                    [sys.executable, run_review_py, "--claims-file", stale_claims] + extra_args,
                    cwd=REPO_ROOT,
                    capture_output=True,
                    text=True,
                )
                elapsed = time.monotonic() - t0
                self.assertEqual(rr_proc.returncode, run_review.EXIT["FAIL"], rr_proc.stdout + rr_proc.stderr)
                self.assertIn("CLAIMS_STALE_HEAD_SHA", rr_proc.stdout + rr_proc.stderr)
                self.assertIn(stale_sha, rr_proc.stdout + rr_proc.stderr)
                self.assertLess(elapsed, 1.0, "run_review.py fast-fail took %.3fs (>= 1.0s)" % elapsed)

            # 4. Target commit override (`--commit HEAD~1`) checks against parent_sha, not HEAD
            parent_claims = os.path.join(tmp, "parent_claims.md")
            _write(parent_claims, "Reviewed HEAD: `%s`\n" % parent_sha[:9])
            self.assertEqual(rl.check_claims_head_sha(REPO_ROOT, parent_claims, target_commit=parent_sha), [])
            self.assertEqual(len(rl.check_claims_head_sha(REPO_ROOT, parent_claims, target_commit="HEAD")), 1)

    def test_arch_check_39_behind_trunk_ratchet_fast_fail(self):
        import review_lib as rl  # noqa: E402

        def _git(cwd, *args):
            p = subprocess.run(["git"] + list(args), cwd=cwd, capture_output=True, text=True, check=True)
            return p.stdout.strip()

        # Verify ratchet JSON path classifier directly
        self.assertTrue(rl.is_ratchet_baseline_json("crates/eve-testkit/ratchets/arch_debt_ratchet.json"))
        self.assertTrue(rl.is_ratchet_baseline_json("crates/eve-proto/ratchets/raw_encode_field_ratchet.json"))
        self.assertTrue(
            rl.is_ratchet_baseline_json(".agents/skills/evomu-adversarial-review/references/stringly_error_bypass_ratchet.json")
        )
        self.assertFalse(rl.is_ratchet_baseline_json("crates/eve-testkit/src/arch_debt_ratchet.rs"))
        self.assertFalse(rl.is_ratchet_baseline_json("crates/eve-server/src/services/foo.rs"))
        self.assertFalse(rl.is_ratchet_baseline_json(".agents/skills/evomu-adversarial-review/references/parity/ledger.json"))
        self.assertFalse(rl.is_ratchet_baseline_json("README.md"))

        preflight_py = os.path.join(SCRIPTS_DIR, "preflight.py")
        run_review_py = os.path.join(SCRIPTS_DIR, "run_review.py")

        with tempfile.TemporaryDirectory() as tmp:
            repo = os.path.join(tmp, "repo")
            os.makedirs(repo)
            _git(repo, "init", "-b", "main")
            _git(repo, "config", "user.email", "test@example.com")
            _git(repo, "config", "user.name", "Test")
            _write(os.path.join(repo, "README.md"), "base\n")
            _write(os.path.join(repo, "crates/eve-server/tests/it/rpc_client_contracts.rs"), "// stub\n")
            _write(os.path.join(repo, "crates/eve-server/tests/it/main.rs"), "mod rpc_client_contracts;\n")
            _write(os.path.join(repo, "crates/eve-testkit/ratchets/arch_debt_ratchet.json"), '{"version": 2, "patterns": {}}\n')
            _write(
                os.path.join(repo, ".agents/skills/evomu-adversarial-review/references/stringly_error_bypass_ratchet.json"),
                json.dumps({
                    "version": 2,
                    "rules": {
                        "const_err_str_defs": {"files": {}},
                        "bridge_rpc_error_nonlit_code": {"files": {}},
                        "bridge_rpc_error_helper_defs": {"files": {}},
                        "bridge_rpc_error_helper_calls": {"files": {}},
                    },
                }) + "\n",
            )
            _git(repo, "add", ".")
            _git(repo, "commit", "-m", "initial")
            c0 = _git(repo, "rev-parse", "HEAD")
            _git(repo, "update-ref", "refs/remotes/origin/main", c0)

            # Create feature branch off c0
            _git(repo, "checkout", "-b", "feat/work", c0)
            _write(os.path.join(repo, "notes.md"), "feature work\n")
            _git(repo, "add", ".")
            _git(repo, "commit", "-m", "feat: non-ratchet work")
            feat_sha = _git(repo, "rev-parse", "HEAD")

            # 1. Up-to-date branch -> no violation
            self.assertEqual(rl.check_behind_trunk_ratchet(repo, target_commit="HEAD"), [])

            # 2. Trunk advances with a NON-ratchet commit -> MUST NOT trigger BEHIND_TRUNK_RATCHET
            _git(repo, "checkout", "main")
            _write(os.path.join(repo, "README.md"), "trunk non-ratchet advance\n")
            _git(repo, "add", ".")
            _git(repo, "commit", "-m", "docs: update readme on trunk")
            c_non_ratchet = _git(repo, "rev-parse", "HEAD")
            _git(repo, "update-ref", "refs/remotes/origin/main", c_non_ratchet)

            _git(repo, "checkout", "feat/work")
            self.assertEqual(rl.check_behind_trunk_ratchet(repo, target_commit="HEAD"), [])
            pf_ok = subprocess.run(
                [sys.executable, preflight_py, "--early-only"],
                cwd=repo,
                capture_output=True,
                text=True,
            )
            self.assertEqual(pf_ok.returncode, 0, pf_ok.stdout + pf_ok.stderr)
            self.assertNotIn("BEHIND_TRUNK_RATCHET", pf_ok.stdout + pf_ok.stderr)

            # 3. Trunk advances with a `crates/eve-testkit/ratchets/*.json` update -> fast-fail everywhere!
            _git(repo, "checkout", "main")
            _write(
                os.path.join(repo, "crates/eve-testkit/ratchets/arch_debt_ratchet.json"),
                '{"version": 2, "patterns": {"demo": {"files": {}}}}\n',
            )
            _git(repo, "add", ".")
            _git(repo, "commit", "-m", "chore: tighten arch_debt_ratchet")
            c_ratchet1 = _git(repo, "rev-parse", "HEAD")
            _git(repo, "update-ref", "refs/remotes/origin/main", c_ratchet1)

            _git(repo, "checkout", "feat/work")
            viols1 = rl.check_behind_trunk_ratchet(repo, target_commit="HEAD")
            self.assertEqual(len(viols1), 1)
            self.assertEqual(viols1[0][0], "BEHIND_TRUNK_RATCHET")
            self.assertIn("crates/eve-testkit/ratchets/arch_debt_ratchet.json", viols1[0][1])
            self.assertIn("Rebase onto origin/main", viols1[0][1])

            # 3a. preflight.py --early-only fails fast with BEHIND_TRUNK_RATCHET
            pf_fail = subprocess.run(
                [sys.executable, preflight_py, "--early-only"],
                cwd=repo,
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(pf_fail.returncode, 0, pf_fail.stdout + pf_fail.stderr)
            self.assertIn("BEHIND_TRUNK_RATCHET", pf_fail.stdout + pf_fail.stderr)
            self.assertIn("crates/eve-testkit/ratchets/arch_debt_ratchet.json", pf_fail.stdout + pf_fail.stderr)

            # 3b. run_review.py (both default snapshot mode and --in-place) fails fast in < 1s BEFORE worktree/cargo/LLM
            for extra_args in ([], ["--in-place"], ["--commit", feat_sha]):
                t0 = time.monotonic()
                rr_fail = subprocess.run(
                    [sys.executable, run_review_py] + extra_args,
                    cwd=repo,
                    capture_output=True,
                    text=True,
                )
                elapsed = time.monotonic() - t0
                self.assertEqual(rr_fail.returncode, run_review.EXIT["FAIL"], rr_fail.stdout + rr_fail.stderr)
                self.assertIn("BEHIND_TRUNK_RATCHET", rr_fail.stdout + rr_fail.stderr)
                self.assertIn("crates/eve-testkit/ratchets/arch_debt_ratchet.json", rr_fail.stdout + rr_fail.stderr)
                self.assertLess(elapsed, 1.0, "run_review.py BEHIND_TRUNK_RATCHET fast-fail took %.3fs" % elapsed)

            # 4. Also catches `.agents/skills/evomu-adversarial-review/references/*ratchet*.json` updates on trunk
            _git(repo, "checkout", "main")
            _write(
                os.path.join(repo, ".agents/skills/evomu-adversarial-review/references/stringly_error_bypass_ratchet.json"),
                '{"version": 2, "rules": {"tightened": true}}\n',
            )
            _git(repo, "add", ".")
            _git(repo, "commit", "-m", "chore: tighten stringly_error_bypass_ratchet")
            c_ratchet2 = _git(repo, "rev-parse", "HEAD")
            _git(repo, "update-ref", "refs/remotes/origin/main", c_ratchet2)

            _git(repo, "checkout", "feat/work")
            viols2 = rl.check_behind_trunk_ratchet(repo, target_commit="HEAD")
            self.assertEqual(len(viols2), 1)
            self.assertIn("crates/eve-testkit/ratchets/arch_debt_ratchet.json", viols2[0][1])
            self.assertIn(
                ".agents/skills/evomu-adversarial-review/references/stringly_error_bypass_ratchet.json",
                viols2[0][1],
            )

            # 5. Rebased branch (or trunk itself) -> no violation!
            _git(repo, "rebase", "origin/main")
            self.assertEqual(rl.check_behind_trunk_ratchet(repo, target_commit="HEAD"), [])
            self.assertEqual(rl.check_behind_trunk_ratchet(repo, target_commit=c_ratchet2), [])

    def test_arch_check_39_does_not_compile_precheck_and_run_tests_early_abort(self):
        def _git(cwd, *args):
            p = subprocess.run(["git"] + list(args), cwd=cwd, capture_output=True, text=True, check=True)
            return p.stdout.strip()

        # 1. Diff classifier & compile-error detector unit checks
        self.assertTrue(run_review._diff_touches_rust(["crates/eve-server/src/services/foo.rs"]))
        self.assertTrue(run_review._diff_touches_rust(["Cargo.toml"]))
        self.assertTrue(run_review._diff_touches_rust(["crates/eve-server/Cargo.toml"]))
        self.assertTrue(run_review._diff_touches_rust(["Cargo.lock"]))
        self.assertFalse(run_review._diff_touches_rust(["tools/client-harness/playtester.py", "docs/notes.md"]))
        self.assertFalse(run_review._diff_touches_rust(["crates/eve-testkit/ratchets/arch_debt_ratchet.json"]))
        self.assertFalse(run_review._diff_touches_rust([]))

        compile_err_out = (
            "   Compiling eve-server v0.1.0\n"
            "error[E0425]: cannot find value `missing_var` in this scope\n"
            "  --> crates/eve-server/src/services/foo.rs:42:13\n"
            "error: could not compile `eve-server` (lib) due to 1 previous error\n"
        )
        infra_err_out = (
            "error: couldn't create a temp dir: No such file or directory (os error 2) "
            "at /tmp/review/target/debug/deps/rustc123\n"
        )
        self.assertTrue(run_review._is_cargo_compile_error(compile_err_out, 101, failed=0))
        self.assertFalse(run_review._is_cargo_compile_error(compile_err_out, 0, failed=0))
        self.assertFalse(run_review._is_cargo_compile_error(compile_err_out, 101, failed=1))
        self.assertFalse(run_review._is_cargo_compile_error(infra_err_out, 101, failed=0))

        # 2. `run_tests` defense-in-depth: aborts remaining cargo targets immediately on compile error
        multi_cmds = [
            ["cargo", "check", "-j", "4", "--workspace", "--bins"],
            ["cargo", "test", "-j", "4", "-p", "eve-server", "--test", "it", "rpc_client_contracts"],
            ["cargo", "test", "-j", "4", "-p", "eve-server", "--lib", "macho_listener"],
            ["cargo", "test", "-j", "4", "-p", "eve-proto", "--lib"],
        ]
        seen_compile = []

        def fake_compile_fail(cmd, cwd, env=None, timeout=None):
            seen_compile.append(list(cmd))
            return 101, compile_err_out

        with tempfile.TemporaryDirectory() as tmp:
            with mock.patch.object(run_review, "sh", side_effect=fake_compile_fail), mock.patch.object(
                run_review, "_acquire_cargo_test_slot", return_value=None
            ), mock.patch.object(run_review, "derive_affected_test_commands", return_value=multi_cmds[1:]):
                txt, tm = run_review.run_tests(REPO_ROOT, tmp, timeout=30, base="HEAD")
            self.assertEqual(len(seen_compile), 1, "run_tests must abort after first compile error, not retry all targets")
            self.assertTrue(tm.get("compile_error"))
            self.assertIn("DOES_NOT_COMPILE", txt)
            so_eval = {"verdict": "PASS", "summary": "ok", "blocking_findings": [], "report_markdown": "Body."}
            v_eval, _, _ = run_review._evaluate_post_review_test_gate(
                REPO_ROOT, "HEAD", "HEAD", tmp, txt, tm, "PASS", so_eval
            )
            self.assertEqual(v_eval, "FAIL")
            self.assertIn("DOES_NOT_COMPILE", so_eval["blocking_findings"][0]["title"])

            # When compile_prechecked=True, run_tests skips the redundant `cargo check --workspace --bins`
            seen_prechecked = []

            def fake_pass(cmd, cwd, env=None, timeout=None):
                seen_prechecked.append(list(cmd))
                return 0, "test demo ... ok\ntest result: ok. 2 passed; 0 failed; 0 ignored; 0 measured\n"

            with mock.patch.object(run_review, "sh", side_effect=fake_pass), mock.patch.object(
                run_review, "_acquire_cargo_test_slot", return_value=None
            ), mock.patch.object(run_review, "derive_affected_test_commands", return_value=multi_cmds[1:]):
                _, tm_ok = run_review.run_tests(REPO_ROOT, tmp, timeout=30, base="HEAD", compile_prechecked=True)
            self.assertEqual(tm_ok["exit"], 0)
            self.assertFalse(any(c[1] == "check" for c in seen_prechecked), seen_prechecked)

        # 3. End-to-end `run_review.main()` Step 0 compile gate tests (0 real cargo, 0 real LLM)
        with tempfile.TemporaryDirectory() as tmp:
            repo = os.path.join(tmp, "repo")
            os.makedirs(repo)
            _git(repo, "init", "-b", "main")
            _git(repo, "config", "user.email", "test@example.com")
            _git(repo, "config", "user.name", "Test")
            _write(os.path.join(repo, "crates/eve-server/src/lib.rs"), "pub fn base() {}\n")
            _write(os.path.join(repo, "tools/client-harness/playtester.py"), "X = 1\n")
            _git(repo, "add", ".")
            _git(repo, "commit", "-m", "base")
            c0 = _git(repo, "rev-parse", "HEAD")
            _git(repo, "update-ref", "refs/remotes/origin/main", c0)

            # Branch A: Rust-touching commit
            _git(repo, "checkout", "-b", "feat/rust-change", c0)
            _write(os.path.join(repo, "crates/eve-server/src/lib.rs"), "pub fn broken() { missing_var }\n")
            _git(repo, "add", ".")
            _git(repo, "commit", "-m", "feat: rust change")

            # Branch B: Pure-Python commit
            _git(repo, "checkout", "-b", "feat/py-only", c0)
            _write(os.path.join(repo, "tools/client-harness/playtester.py"), "X = 2\n")
            _git(repo, "add", ".")
            _git(repo, "commit", "-m", "fix: python only change")

            def _run_main_in(branch, cargo_side_effect, extra_argv=()):
                _git(repo, "checkout", branch)
                cargo_cmds = []
                real_sh = run_review.sh

                def _sh_router(cmd, cwd, env=None, timeout=None):
                    if cmd and os.path.basename(cmd[0]) == "cargo":
                        cargo_cmds.append((list(cmd), dict(env or {})))
                        return cargo_side_effect(cmd, cwd, env=env, timeout=timeout)
                    if cmd and cmd[0] == sys.executable and any("metrics" in str(x) for x in cmd):
                        return 0, "(mocked metrics)\n"
                    return real_sh(cmd, cwd, env=env, timeout=timeout)

                fake_pass_so = {
                    "verdict": "PASS",
                    "summary": "Clean review.",
                    "blocking_findings": [],
                    "claims_assessment": [],
                    "open_findings_status": [],
                    "report_markdown": "Clean.",
                }
                fake_test_run = mock.Mock()
                fake_test_run.join.return_value = (
                    "ORCHESTRATOR SUMMARY: exit=0 santa_blocks=0 passed=5 failed=0 scoped=true executed=yes (scoped)\n"
                    "test result: ok. 5 passed; 0 failed; 0 ignored; 0 measured\n",
                    {"exit": 0, "santa_blocks": 0, "passed": 5, "failed": 0, "killed": False, "scoped": True},
                    0.1,
                )

                def _fake_run_parity(root_p, sdir_p, ctx_p, assume_tests_pass=False, out_name="parity.json", md_name="parity.md"):
                    summ = {"percent_closed": 100.0, "closed_rows": 1, "total_rows": 1, "complete": True}
                    _write(os.path.join(ctx_p, out_name), json.dumps({"summary": summ, "rows": {}}))
                    _write(os.path.join(ctx_p, md_name), "# Parity\n")
                    return summ, "# Parity\n"

                old_cwd = os.getcwd()
                os.chdir(repo)
                try:
                    with mock.patch.object(sys, "argv", ["run_review.py", "--in-place", "--no-auto-audit"] + list(extra_argv)), \
                            mock.patch.object(run_review, "sh", side_effect=_sh_router), \
                            mock.patch.object(run_review, "_acquire_cargo_test_slot", return_value=None) as mock_slot, \
                            mock.patch.object(run_review, "run_parity", side_effect=_fake_run_parity), \
                            mock.patch.object(run_review, "launch_reviewer", return_value=("PASS", dict(fake_pass_so), "conv-1", "mock-model")) as mock_llm, \
                            mock.patch.object(run_review, "TestRun", return_value=fake_test_run) as mock_tr:
                        rc = run_review.main()
                    return rc, cargo_cmds, mock_llm, mock_tr, mock_slot
                finally:
                    os.chdir(old_cwd)

            # 3a. Rust diff + compile error -> aborts with FAIL / DOES_NOT_COMPILE BEFORE launching LLM or TestRun!
            rc_fail, cmds_fail, llm_fail, tr_fail, slot_fail = _run_main_in(
                "feat/rust-change",
                lambda cmd, cwd, env=None, timeout=None: (101, compile_err_out),
            )
            self.assertEqual(rc_fail, run_review.EXIT["FAIL"])
            llm_fail.assert_not_called()
            tr_fail.assert_not_called()
            slot_fail.assert_called_once()
            self.assertEqual(len(cmds_fail), 1)
            self.assertEqual(cmds_fail[0][0][1:], ["check", "-j", "4", "--workspace", "--tests"])
            self.assertEqual(cmds_fail[0][1].get("CARGO_INCREMENTAL"), "0")
            self.assertEqual(cmds_fail[0][1].get("CARGO_BUILD_JOBS"), "4")
            latest_md = open(os.path.join(repo, ".evomu-reviews", "latest.md"), encoding="utf-8").read()
            self.assertIn("DOES_NOT_COMPILE", latest_md)
            self.assertIn("error[E0425]", latest_md)

            # 3b. Pure-Python diff -> Step 0 compile precheck SKIPPED completely (0 cargo calls!) and LLM runs!
            rc_py, cmds_py, llm_py, tr_py, slot_py = _run_main_in(
                "feat/py-only",
                lambda cmd, cwd, env=None, timeout=None: (_ for _ in ()).throw(AssertionError("cargo must not run for pure Python diff")),
            )
            self.assertEqual(rc_py, run_review.EXIT["PASS"])
            self.assertEqual(cmds_py, [])
            slot_py.assert_not_called()
            llm_py.assert_called_once()
            tr_py.assert_called_once()
            self.assertFalse(tr_py.call_args.kwargs.get("compile_prechecked"))

            # 3c. Rust diff + `--skip-tests` -> Step 0 compile precheck SKIPPED (0 cargo calls!) and LLM runs!
            rc_skip, cmds_skip, llm_skip, tr_skip, slot_skip = _run_main_in(
                "feat/rust-change",
                lambda cmd, cwd, env=None, timeout=None: (_ for _ in ()).throw(AssertionError("cargo must not run with --skip-tests")),
                extra_argv=["--skip-tests"],
            )
            self.assertEqual(rc_skip, run_review.EXIT["PASS"])
            self.assertEqual(cmds_skip, [])
            slot_skip.assert_not_called()
            llm_skip.assert_called_once()
            tr_skip.assert_not_called()

            # 3d. Rust diff + Step 0 compile precheck passes -> LLM runs AND TestRun receives compile_prechecked=True!
            rc_ok, cmds_ok, llm_ok, tr_ok, _ = _run_main_in(
                "feat/rust-change",
                lambda cmd, cwd, env=None, timeout=None: (0, "    Finished dev profile\n"),
            )
            self.assertEqual(rc_ok, run_review.EXIT["PASS"])
            self.assertEqual(len(cmds_ok), 1)
            self.assertEqual(cmds_ok[0][0][1:], ["check", "-j", "4", "--workspace", "--tests"])
            llm_ok.assert_called_once()
            tr_ok.assert_called_once()
            self.assertTrue(tr_ok.call_args.kwargs.get("compile_prechecked"))

            # 3e. Rust diff + persistent target/ `os error 2` infra race in Step 0 -> retried once, recorded as ERROR (3), not FAIL!
            rc_infra, cmds_infra, llm_infra, tr_infra, _ = _run_main_in(
                "feat/rust-change",
                lambda cmd, cwd, env=None, timeout=None: (101, infra_err_out),
            )
            self.assertEqual(rc_infra, 3)
            self.assertEqual(len(cmds_infra), 2, "Step 0 infra race must retry once")
            llm_infra.assert_not_called()
            tr_infra.assert_not_called()
            infra_md = open(os.path.join(repo, ".evomu-reviews", "latest.md"), encoding="utf-8").read()
            self.assertIn("| verdict | `ERROR` |", infra_md)

    def test_1583_process_global_ratchet_parity_enforcement_and_tightening(self):
        import tighten_ratchets  # noqa: E402

        def _empty_ratchet_doc():
            return {
                "version": 1,
                "owning_issue": 1583,
                "description": "test process_global ratchet",
                "excluded_crates": ["eve-testkit"],
                "groups": {
                    g: {
                        "zero_required": False,
                        "max_count": 10,
                        "rationale_required": (g == "G_process_wide_allowlist"),
                        "description": "group %s" % g,
                    }
                    for g in ratchet_checks.PROCESS_GLOBAL_GROUPS
                },
                "declarations": [],
            }

        # 1. Scanner parity: comments, strings, provably immutable statics, #[cfg(test)] depth-aware items,
        #    and IMMUTABLE_STATIC_TABLES allowlist vs static_mut, static_sync, thread_local!, tokio::task_local!
        sample_src = (
            '// static COMMENTED_OUT: OnceLock<u64> = OnceLock::new();\n'
            '/*\n'
            '    static BLOCK_COMMENT: Mutex<u64> = Mutex::new(0);\n'
            '    tokio::task_local! { static IN_BLOCK_COMMENT: u64; }\n'
            '*/\n'
            'const RAW: &str = r#"thread_local! { static IN_STRING: Cell<u64> = const { Cell::new(0) }; }"#;\n'
            'static CONST_SCALAR: u64 = 42;\n'
            'static CONST_TABLE: &[u32] = &[1, 2, 3];\n'
            'static CONST_BYTES: [u8; 4] = [1, 2, 3, 4];\n'
            'static CONST_SHIFT_BYTES: [u8; 1 << 4] = [0; 16];\n'
            'static CONST_SHIFT_TUPLE: ([u8; 1 << 4], usize) = ([0; 16], 16);\n'
            'static CONST_PAIRS: &[(&\'static str, u16)] = &[("a", 1)];\n'
            'static LIFE_USER: &\'static str = "ok";\n'
            'static MUT_COUNTER: AtomicU64 = AtomicU64::new(0);\n'
            'static MUT_GLOBAL_CELL: OnceLock<Mutex<u64>> = OnceLock::new();\n'
            'static ONCE_FLAG: std::sync::Once = std::sync::Once::new();\n'
            'static mut RAW_MUT: u32 = 0;\n'
            'static WRAPPER_GLOBAL: GlobalCounter = GlobalCounter::new();\n'
            'static MUTABLE_ARRAY_ELEM: [std::sync::atomic::AtomicU64; 2] = [];\n'
            'static MUTABLE_TUPLE_ELEM: (u32, std::sync::Mutex<u32>) = (1, std::sync::Mutex::new(2));\n'
            'thread_local! {\n'
            '    static TL_ONE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };\n'
            '    static TL_TWO: std::cell::RefCell<Option<u64>> = const { std::cell::RefCell::new(None) };\n'
            '}\n'
            'tokio::task_local! {\n'
            '    static TASK_SCOPE: bool;\n'
            '}\n'
            'struct Config {\n'
            '    #[cfg(test)]\n'
            '    pub test_map: std::collections::HashMap<i64, u64>,\n'
            '    #[cfg(test)]\n'
            '    pub tail_without_comma: [u8; 4]\n'
            '}\n'
            'static AFTER_STRUCT: OnceLock<u64> = OnceLock::new();\n'
            'fn dispatch(code: u32) -> u32 {\n'
            '    match code {\n'
            '        #[cfg(test)]\n'
            '        Foo { a: _ } | Bar => {\n'
            '            static INSIDE_ARM: OnceLock<u64> = OnceLock::new();\n'
            '            101\n'
            '        }\n'
            '        _ => code,\n'
            '    }\n'
            '}\n'
            '#[cfg(test)]\n'
            'static TEST_BYTES: [u8; 4] = [1, 2, 3, 4];\n'
            '#[cfg(test)]\n'
            'fn helper_with_array_sig(buf: [u8; 4]) -> [u8; 4] {\n'
            '    static HIDDEN_IN_TEST_FN: OnceLock<u64> = OnceLock::new();\n'
            '    buf\n'
            '}\n'
            '#[cfg(test)]\n'
            'mod tests {\n'
            '    static IN_MOD_TEST: AtomicU64 = AtomicU64::new(0);\n'
            '    thread_local! { static TL_TEST: Cell<u64> = const { Cell::new(0) }; }\n'
            '}\n'
        )
        got = [
            (kind, sym)
            for (_ln, kind, sym) in ratchet_checks.scan_process_globals_in_rust_source("eve-server", "sample.rs", sample_src)
        ]
        self.assertEqual(
            got,
            [
                ("static_sync", "MUT_COUNTER"),
                ("static_sync", "MUT_GLOBAL_CELL"),
                ("static_sync", "ONCE_FLAG"),
                ("static_mut", "RAW_MUT"),
                ("static_sync", "WRAPPER_GLOBAL"),
                ("static_sync", "MUTABLE_ARRAY_ELEM"),
                ("static_sync", "MUTABLE_TUPLE_ELEM"),
                ("thread_local", "TL_ONE"),
                ("thread_local", "TL_TWO"),
                ("task_local", "TASK_SCOPE"),
                ("static_sync", "AFTER_STRUCT"),
            ],
        )

        # Audited IMMUTABLE_STATIC_TABLES entry ignored only for exact (crate, file, sym, type)
        self.assertEqual(
            ratchet_checks.scan_process_globals_in_rust_source(
                "eve-proto", "marshal.rs", "static ENCODE_NONE_FALLBACK: PyRep = PyRep::None;\n"
            ),
            [],
        )
        self.assertEqual(
            len(
                ratchet_checks.scan_process_globals_in_rust_source(
                    "eve-server", "marshal.rs", "static ENCODE_NONE_FALLBACK: PyRep = PyRep::None;\n"
                )
            ),
            1,
        )

        # 2. Multi-crate scanning, external #[cfg(test)] mod + #[path = "..."] in both orders, excluded eve-testkit
        with tempfile.TemporaryDirectory() as tmp:
            _write(
                os.path.join(tmp, "crates/eve-server/src/router/entry.rs"),
                '#[cfg(test)]\n#[path = "sub/helper_alpha.rs"]\nmod helper_alpha;\n'
                '#[path = "../helper_beta.rs"]\n#[cfg(test)]\nmod helper_beta;\n'
                '#[cfg(test)]\nmod plain_test_mod;\n',
            )
            _write(os.path.join(tmp, "crates/eve-server/src/router/sub/helper_alpha.rs"), "static T1: OnceLock<u64> = OnceLock::new();\n")
            _write(os.path.join(tmp, "crates/eve-server/src/helper_beta.rs"), "static T2: OnceLock<u64> = OnceLock::new();\n")
            _write(os.path.join(tmp, "crates/eve-server/src/router/entry/plain_test_mod.rs"), "static T3: OnceLock<u64> = OnceLock::new();\n")
            _write(os.path.join(tmp, "crates/eve-testkit/src/lib.rs"), "static TESTKIT_OK: OnceLock<u64> = OnceLock::new();\n")
            _write(os.path.join(tmp, "crates/eve-db/src/store.rs"), "static mut LEAKY_RAW: u64 = 0;\n")
            _write(os.path.join(tmp, "crates/eve-proto/src/codec.rs"), "static NEW_CACHE: OnceLock<Vec<u8>> = OnceLock::new();\n")
            _write(
                os.path.join(tmp, "crates/eve-sde/src/loader.rs"),
                "thread_local! { static BAD_TL: std::cell::Cell<u64> = const { std::cell::Cell::new(0) }; }\n",
            )
            _write(
                os.path.join(tmp, "crates/eve-server/src/router/scope.rs"),
                "tokio::task_local! { static BAD_TASK_SCOPE: u64; }\n",
            )
            _write(os.path.join(tmp, ratchet_checks.PROCESS_GLOBAL_REL), json.dumps(_empty_ratchet_doc()))
            viols = ratchet_checks.check_process_global_ratchet(tmp)
            v_blob = "\n".join(v[1] for v in viols)
            for needle in (
                "crates/eve-db/src/store.rs", "static_mut LEAKY_RAW",
                "crates/eve-proto/src/codec.rs", "static_sync NEW_CACHE",
                "crates/eve-sde/src/loader.rs", "thread_local BAD_TL",
                "crates/eve-server/src/router/scope.rs", "task_local BAD_TASK_SCOPE",
            ):
                self.assertIn(needle, v_blob, "Missing %r in %s" % (needle, viols))
            for skipped in ("T1", "T2", "T3", "TESTKIT_OK"):
                self.assertNotIn(skipped, v_blob)

        # 3. Allowlist rationale, kind mismatch, count regression, falling tightening, and #1583 umbrella protection
        with tempfile.TemporaryDirectory() as tmp:
            doc = _empty_ratchet_doc()
            doc["groups"]["A_game_state"]["max_count"] = 2
            doc["groups"]["G_process_wide_allowlist"]["max_count"] = 1
            for g in ratchet_checks.PROCESS_GLOBAL_GROUPS:
                if g not in ("A_game_state", "G_process_wide_allowlist"):
                    doc["groups"][g]["max_count"] = 0
            doc["declarations"] = [
                {
                    "crate_name": "eve-db",
                    "rel_file": "metrics.rs",
                    "symbol": "METRICS_COUNT",
                    "kind": "static_sync",
                    "group": "G_process_wide_allowlist",
                    "max_count": 1,
                    "rationale": "Process-wide metric counter.",
                },
                {
                    "crate_name": "eve-server",
                    "rel_file": "state.rs",
                    "symbol": "GAME_MAP",
                    "kind": "static_sync",
                    "group": "A_game_state",
                    "max_count": 2,
                },
            ]
            _write(os.path.join(tmp, ratchet_checks.PROCESS_GLOBAL_REL), json.dumps(doc, indent=2) + "\n")
            _write(os.path.join(tmp, "crates/eve-db/src/metrics.rs"), "static METRICS_COUNT: AtomicU64 = AtomicU64::new(0);\n")
            _write(
                os.path.join(tmp, "crates/eve-server/src/state.rs"),
                "fn a() { static GAME_MAP: OnceLock<u64> = OnceLock::new(); }\n"
                "fn b() { static GAME_MAP: OnceLock<u64> = OnceLock::new(); }\n",
            )
            self.assertEqual(ratchet_checks.check_process_global_ratchet(tmp), [])
            self.assertEqual(tighten_ratchets.tighten_ratchets(tmp, write=False, targets=("process_global",)), ([], 0, []))
            self.assertIn(1583, ratchet_checks.protected_umbrella_issues(tmp))

            # Commit guard blocks `Fixes #1583` while debt group A_game_state > 0, allows `Refs #1583`
            prot = ratchet_checks.protected_umbrella_issues(tmp)
            self.assertTrue(
                any(
                    v[0] == "UMBRELLA_ISSUE_AUTOCLOSE"
                    for v in ratchet_checks.lint_commit_messages_for_issue_closures(
                        [("1234567890", "fix(arch): remove one global\n\nFixes #1583\n")], prot
                    )
                )
            )
            self.assertEqual(
                ratchet_checks.lint_commit_messages_for_issue_closures(
                    [("1234567890", "fix(arch): remove one global\n\nRefs #1583\n")], prot
                ),
                [],
            )

            # Group G missing or multiline rationale MUST fail validation
            bad_doc = json.loads(json.dumps(doc))
            del bad_doc["declarations"][0]["rationale"]
            self.assertTrue(any("missing required 1-line rationale" in v[1] for v in ratchet_checks.validate_process_global_ratchet_doc(bad_doc)))
            bad_doc["declarations"][0]["rationale"] = "line1\nline2"
            self.assertTrue(any("non-empty single line" in v[1] for v in ratchet_checks.validate_process_global_ratchet_doc(bad_doc)))

            # Kind mismatch fails loudly
            _write(
                os.path.join(tmp, "crates/eve-server/src/state.rs"),
                "thread_local! { static GAME_MAP: Cell<u64> = const { Cell::new(0) }; }\n",
            )
            self.assertTrue(any("kind changed" in v[1] for v in ratchet_checks.check_process_global_ratchet(tmp)))

            # Falling ratchet: reducing GAME_MAP 2 -> 0 passes ratchet_checks, and tighten_ratchets prunes it & lowers group ceiling!
            _write(os.path.join(tmp, "crates/eve-server/src/state.rs"), "// cleaned up!\n")
            self.assertEqual(ratchet_checks.check_process_global_ratchet(tmp), [])
            changed, slack, regs = tighten_ratchets.tighten_ratchets(tmp, write=True, targets=("process_global",))
            self.assertEqual(changed, [ratchet_checks.PROCESS_GLOBAL_REL])
            self.assertEqual(slack, 2)  # 1 pruned declaration + 1 lowered group max_count
            self.assertEqual(regs, [])
            self.assertEqual(tighten_ratchets.tighten_ratchets(tmp, write=False, targets=("process_global",)), ([], 0, []))
            tight_doc = ratchet_checks._read_json(os.path.join(tmp, ratchet_checks.PROCESS_GLOBAL_REL))
            self.assertEqual(tight_doc["groups"]["A_game_state"]["max_count"], 0)
            self.assertEqual([d["symbol"] for d in tight_doc["declarations"]], ["METRICS_COUNT"])
            # Once all A..F debt groups reach 0 (only Group G allowlist remains), #1583 is no longer blocked from closing!
            self.assertNotIn(1583, ratchet_checks.protected_umbrella_issues(tmp))

            # Regression (adding new global) fails hard and tighten_ratchets refuses to raise baseline
            _write(os.path.join(tmp, "crates/eve-server/src/state.rs"), "static NEW_LEAK: OnceLock<u64> = OnceLock::new();\n")
            self.assertTrue(any("NEW_LEAK" in v[1] for v in ratchet_checks.check_process_global_ratchet(tmp)))
            before_raw = open(os.path.join(tmp, ratchet_checks.PROCESS_GLOBAL_REL), encoding="utf-8").read()
            _, _, regs2 = tighten_ratchets.tighten_ratchets(tmp, write=True, targets=("process_global",))
            self.assertTrue(any("NEW_LEAK" in r for r in regs2), regs2)
            self.assertEqual(open(os.path.join(tmp, ratchet_checks.PROCESS_GLOBAL_REL), encoding="utf-8").read(), before_raw)

        # 4. Live repo 1:1 parity verification against checked-in crates/eve-testkit/ratchets/process_global_ratchet.json
        live_doc = ratchet_checks._read_json(os.path.join(REPO_ROOT, ratchet_checks.PROCESS_GLOBAL_REL))
        live_rep, _, _ = ratchet_checks.scan_workspace_process_globals(
            REPO_ROOT, excluded_crates=set(live_doc["excluded_crates"])
        )
        import re as _re
        import review_lib as _rl
        cargo_toml = open(os.path.join(REPO_ROOT, "Cargo.toml"), encoding="utf-8").read()
        members_match = _re.search(r"members\s*=\s*\[([^\]]*)\]", cargo_toml, _re.S)
        self.assertIsNotNone(members_match, "workspace Cargo.toml must declare members")
        excluded_crates = set(live_doc["excluded_crates"]) | {_rl.EXTRACTED_SERVER_IT_PACKAGE}
        expected_crates = sorted(
            name
            for name in _re.findall(r'"crates/([^"/]+)"', members_match.group(1))
            if name not in excluded_crates
            and os.path.isdir(os.path.join(REPO_ROOT, "crates", name, "src"))
        )
        self.assertEqual(live_rep["scanned_crates"], expected_crates)
        core_and_phase1_floor = {
            "eve-db",
            "eve-destiny",
            "eve-dogma",
            "eve-machonet",
            "eve-proto",
            "eve-sde",
            "eve-server",
            "eve-esi",
            "eve-quasar-grpc",
            "eve-server-bin",
        }
        self.assertTrue(
            core_and_phase1_floor.issubset(set(live_rep["scanned_crates"])),
            f"missing core/Phase-1 crates: {sorted(core_and_phase1_floor - set(live_rep['scanned_crates']))}",
        )
        self.assertNotIn("eve-testkit", live_rep["scanned_crates"])
        self.assertNotIn("eve-server-it", live_rep["scanned_crates"])
        self.assertFalse(
            any("r6_t1_p1_security_tests_combat" in f[1] for f in live_rep["findings"]),
            "#[cfg(test)] external module files must be skipped",
        )
        self.assertEqual(ratchet_checks.check_process_global_ratchet(REPO_ROOT), [])
        _, _, live_regs = tighten_ratchets.tighten_ratchets(REPO_ROOT, write=False, targets=("process_global",))
        self.assertEqual(live_regs, [])
        if any(
            int(live_doc["groups"][g]["max_count"]) > 0
            for g in ratchet_checks.PROCESS_GLOBAL_DEBT_GROUPS
        ):
            self.assertIn(1583, ratchet_checks.protected_umbrella_issues(REPO_ROOT))
        dump_proc = subprocess.run(
            [sys.executable, os.path.join(SCRIPTS_DIR, "tighten_ratchets.py"), "--root", REPO_ROOT, "--dump-counts-json"],
            capture_output=True,
            text=True,
            check=True,
        )
        dumped = json.loads(dump_proc.stdout)
        self.assertIn("process_global", dumped)
        self.assertEqual(dumped["process_global"]["scanned_crates"], live_rep["scanned_crates"])

    def test_1496_crate_root_and_submodule_src_tests_rs_filters_preserved(self):
        # 1. `_norm_src_stem` maps nested `<mod>/tests.rs` to `<mod>` instead of `"tests"`
        self.assertEqual(run_review._norm_src_stem("foo/tests.rs"), "foo")
        self.assertEqual(run_review._norm_src_stem("services/bar/tests.rs"), "bar")
        self.assertEqual(run_review._norm_src_stem("tests.rs"), "tests")

        def run_for(paths):
            def fake_sh(cmd, cwd, env=None, timeout=None):
                if cmd[:3] == ["git", "diff", "--name-only"]:
                    return 0, "\n".join(paths) + "\n"
                if cmd[:3] == ["git", "diff", "-U0"]:
                    return 0, ""
                return 0, ""

            with mock.patch.object(run_review, "sh", side_effect=fake_sh):
                return run_review.derive_affected_test_commands(REPO_ROOT, "origin/main", "cargo", head="FAKE_SHA")

        # 2. Crate-root `crates/eve-db/src/tests.rs` alongside another submodule (`missions.rs`)
        #    MUST preserve `tests::` (never stripped by `if f != "tests"` at line 1272!)
        db_cmds = run_for(["crates/eve-db/src/tests.rs", "crates/eve-db/src/missions.rs"])
        self.assertIn(["cargo", "test", "-j", "4", "-p", "eve-db", "--lib", "tests::"], db_cmds)
        self.assertIn(["cargo", "test", "-j", "4", "-p", "eve-db", "--lib", "missions"], db_cmds)
        # Verify coalescing preserves both filters into a single `eve-db --lib` invocation
        coalesced = run_review._coalesce_cargo_test_commands(db_cmds)
        self.assertIn(
            ["cargo", "test", "-j", "4", "-p", "eve-db", "--lib", "--", "missions", "tests::"],
            coalesced,
        )

        # 3. Submodule `crates/eve-server/src/foo/tests.rs` selects `foo` (not dropped `"tests"`)
        srv_cmds = run_for(["crates/eve-server/src/foo/tests.rs", "crates/eve-server/src/bar.rs"])
        self.assertIn(["cargo", "test", "-j", "4", "-p", "eve-server", "--lib", "foo"], srv_cmds)
        self.assertIn(["cargo", "test", "-j", "4", "-p", "eve-server", "--lib", "bar"], srv_cmds)

    def test_1196_shard_large_eve_server_tests_and_sigkill_classification(self):
        # 1. SIGKILL (signal: 9) after `Running unittests` / `Running tests/` with 0 failures:
        #    NEVER misclassified as compile_error / DOES_NOT_COMPILE; classified as infra OOM/SIGKILL!
        sigkill_lib_out = (
            "   Compiling eve-server v0.1.0\n"
            "    Finished `test` profile [unoptimized + debuginfo] target(s) in 3.21s\n"
            "     Running unittests src/lib.rs (target/debug/deps/eve_server-abc123)\n"
            "running 3738 tests\n"
            "test alpha::t1 ... ok\n"
            "error: test failed, to rerun pass `-p eve-server --lib`\n\n"
            "Caused by:\n"
            "  process didn't exit successfully: `/tmp/target/debug/deps/eve_server-abc123` (signal: 9, SIGKILL: kill)\n"
        )
        self.assertFalse(run_review._is_cargo_compile_error(sigkill_lib_out, 101, failed=0))
        self.assertTrue(run_review._detect_cargo_target_infra_error(sigkill_lib_out, 101, failed=0))

        sigkill_it_out = (
            "     Running tests/it/main.rs (target/debug/deps/it-def456)\n"
            "running 250 tests\n"
            "error: test failed, to rerun pass `-p eve-server --test it`\n"
            "Caused by:\n"
            "  process didn't exit successfully: `/tmp/target/debug/deps/it-def456` (signal: 9, SIGKILL: kill)\n"
        )
        self.assertFalse(run_review._is_cargo_compile_error(sigkill_it_out, 101, failed=0))
        self.assertTrue(run_review._detect_cargo_target_infra_error(sigkill_it_out, 101, failed=0))

        # Never hide real test failures even if SIGKILL text appears
        self.assertEqual(run_review._detect_cargo_target_infra_error(sigkill_lib_out, 101, failed=1), "")

        # Real Santa banner or pre-exec SIGKILL is NOT treated as runtime OOM
        santa_out = "This application has been blocked from executing\nRunning unittests src/lib.rs\nsignal: 9, SIGKILL\n"
        self.assertEqual(run_review._detect_cargo_target_infra_error(santa_out, 101, failed=0), "")

        # 2. EVOMU_REVIEW_TEST_THREADS clamped 1..=6 (default 4)
        with tempfile.TemporaryDirectory() as tmp:
            for raw_val, expected in ((None, "4"), ("2", "2"), ("6", "6"), ("0", "1"), ("99", "6"), ("bogus", "4")):
                patch_env = {} if raw_val is None else {"EVOMU_REVIEW_TEST_THREADS": raw_val}
                base_env = {k: v for k, v in os.environ.items() if k != "EVOMU_REVIEW_TEST_THREADS"}
                base_env.update(patch_env)
                with mock.patch.dict(os.environ, base_env, clear=True):
                    c_env = run_review._review_cargo_env(tmp)
                self.assertEqual(c_env["RUST_TEST_THREADS"], expected)

        # 3. Sharding > 400 eve-server --lib tests into sorted --exact chunks of 400 + aggregating counts/failures
        with tempfile.TemporaryDirectory() as tmp:
            sdir = os.path.join(tmp, ".evomu-reviews")
            os.makedirs(sdir, exist_ok=True)
            # 905 unsorted tests -> 3 sorted chunks: 400, 400, 105
            unsorted_names = ["mod_%04d::test_case" % i for i in reversed(range(905))]
            expected_sorted = sorted(unsorted_names)
            list_output = "\n".join(n + ": test" for n in unsorted_names) + "\n\n905 tests, 0 benchmarks\n[stderr]\nRunning unittests src/lib.rs\n"

            seen_lib = []

            def fake_sh_lib_shard(cmd, cwd, env=None, timeout=None):
                seen_lib.append((list(cmd), dict(env or {})))
                if "--list" in cmd:
                    return 0, list_output
                exact_idx = cmd.index("--exact")
                chunk_names = cmd[exact_idx + 1:]
                # Inject 1 real test failure in chunk 2 to prove chunk 3 still runs and counts aggregate
                if len(seen_lib) == 3:
                    return (
                        101,
                        "test %s ... FAILED\ntest result: FAILED. %d passed; 1 failed; 0 ignored; 0 measured\n"
                        % (chunk_names[0], len(chunk_names) - 1),
                    )
                return 0, "test result: ok. %d passed; 0 failed; 0 ignored; 0 measured\n" % len(chunk_names)

            lib_cmd = [["cargo", "test", "-j", "4", "-p", "eve-server", "--lib", "--no-fail-fast", "--", "services::", "router::"]]
            with mock.patch.object(run_review, "derive_affected_test_commands", return_value=lib_cmd), \
                 mock.patch.object(run_review, "_acquire_cargo_test_slot", return_value=None), \
                 mock.patch.object(run_review, "_release_cargo_test_slot"), \
                 mock.patch.object(run_review, "sh", side_effect=fake_sh_lib_shard):
                out_txt, tm = run_review.run_tests(tmp, sdir, 60, attest_dir=os.path.join(tmp, "attest"), base="HEAD")

            # 1 --list probe + 3 --exact chunks
            self.assertEqual(len(seen_lib), 4)
            self.assertEqual(
                seen_lib[0][0][1:],
                ["test", "-j", "4", "-p", "eve-server", "--lib", "--no-fail-fast", "--", "services::", "router::", "--list"],
            )
            reconstructed = []
            chunk_sizes = []
            for shard_cmd, shard_env in seen_lib[1:]:
                self.assertEqual(shard_cmd[1:9], ["test", "-j", "4", "-p", "eve-server", "--lib", "--no-fail-fast", "--"])
                self.assertEqual(shard_cmd[9], "--exact")
                self.assertEqual(shard_env.get("EVOMU_PARITY_ATTEST_DIR"), os.path.join(tmp, "attest"))
                chunk = shard_cmd[10:]
                chunk_sizes.append(len(chunk))
                reconstructed.extend(chunk)
            self.assertEqual(chunk_sizes, [400, 400, 105])
            self.assertEqual(reconstructed, expected_sorted)
            self.assertEqual(tm["exit"], 101)
            self.assertEqual(tm["passed"], 904)
            self.assertEqual(tm["failed"], 1)
            self.assertFalse(tm["compile_error"])

            # 4. <= 400 eve-server --lib tests runs unsharded (1 --list + 1 original command)
            seen_small = []
            small_list = "\n".join("m::t_%03d: test" % i for i in range(400)) + "\n\n400 tests, 0 benchmarks\n"

            def fake_sh_small(cmd, cwd, env=None, timeout=None):
                seen_small.append(list(cmd))
                if "--list" in cmd:
                    return 0, small_list
                return 0, "test result: ok. 400 passed; 0 failed; 0 ignored; 0 measured\n"

            small_cmd = [["cargo", "test", "-j", "4", "-p", "eve-server", "--lib", "macho_listener"]]
            with mock.patch.object(run_review, "derive_affected_test_commands", return_value=small_cmd), \
                 mock.patch.object(run_review, "_acquire_cargo_test_slot", return_value=None), \
                 mock.patch.object(run_review, "_release_cargo_test_slot"), \
                 mock.patch.object(run_review, "sh", side_effect=fake_sh_small):
                _, tm_small = run_review.run_tests(tmp, sdir, 60, base="HEAD")
            self.assertEqual(len(seen_small), 2)
            self.assertEqual(seen_small[0][1:], ["test", "-j", "4", "-p", "eve-server", "--lib", "--", "macho_listener", "--list"])
            self.assertEqual(seen_small[1][1:], ["test", "-j", "4", "-p", "eve-server", "--lib", "macho_listener"])
            self.assertEqual(tm_small["passed"], 400)
            self.assertEqual(tm_small["exit"], 0)

            # 5. > 120 eve-server --test it tests splits into chunks of 120
            seen_it = []
            it_names = ["it_mod::t_%03d" % i for i in range(250)]
            it_list = "\n".join(n + ": test" for n in it_names) + "\n\n250 tests, 0 benchmarks\n"

            def fake_sh_it(cmd, cwd, env=None, timeout=None):
                seen_it.append(list(cmd))
                if "--list" in cmd:
                    return 0, it_list
                exact_idx = cmd.index("--exact")
                chunk_names = cmd[exact_idx + 1:]
                return 0, "test result: ok. %d passed; 0 failed; 0 ignored; 0 measured\n" % len(chunk_names)

            it_cmd = [["cargo", "test", "-j", "4", "-p", "eve-server", "--test", "it", "--", "space", "combat"]]
            with mock.patch.object(run_review, "derive_affected_test_commands", return_value=it_cmd), \
                 mock.patch.object(run_review, "_acquire_cargo_test_slot", return_value=None), \
                 mock.patch.object(run_review, "_release_cargo_test_slot"), \
                 mock.patch.object(run_review, "sh", side_effect=fake_sh_it):
                _, tm_it = run_review.run_tests(tmp, sdir, 60, base="HEAD", compile_prechecked=True)
            self.assertEqual(len(seen_it), 4)  # 1 --list + 3 chunks (120, 120, 10)
            self.assertEqual([len(c[c.index("--exact") + 1:]) for c in seen_it[1:]], [120, 120, 10])
            self.assertEqual(tm_it["passed"], 250)
            self.assertEqual(tm_it["exit"], 0)

            # 6. Persistent runtime OOM/SIGKILL in run_tests -> retries once, santa_blocks=0, compile_error=False, infra_error=True (ERROR verdict)
            seen_oom = []

            def fake_sh_oom(cmd, cwd, env=None, timeout=None):
                if "--list" in cmd:
                    return 0, "a::t1: test\n"
                seen_oom.append(list(cmd))
                return 101, sigkill_lib_out

            with mock.patch.object(run_review, "derive_affected_test_commands", return_value=small_cmd), \
                 mock.patch.object(run_review, "_acquire_cargo_test_slot", return_value=None), \
                 mock.patch.object(run_review, "_release_cargo_test_slot"), \
                 mock.patch.object(run_review, "sh", side_effect=fake_sh_oom):
                oom_txt, tm_oom = run_review.run_tests(tmp, sdir, 60, base="HEAD")
            self.assertEqual(len(seen_oom), 2)
            self.assertTrue(tm_oom["infra_retried"])
            self.assertTrue(tm_oom["infra_error"])
            self.assertFalse(tm_oom["compile_error"])
            self.assertEqual(tm_oom["santa_blocks"], 0)
            so_oom = {"verdict": "PASS_WITH_ISSUES", "summary": "ok", "blocking_findings": [], "report_markdown": "body"}
            v_oom, _, _ = run_review._evaluate_post_review_test_gate(
                tmp, "HEAD", "HEAD", sdir, oom_txt, tm_oom, "PASS_WITH_ISSUES", so_oom, state_path=""
            )
            self.assertEqual(v_oom, "ERROR")
            self.assertEqual(so_oom["blocking_findings"], [])

            # 6b. Passing Python unittest mentioning `signal: 9, SIGKILL` in test logs must NOT count as santa_blocks
            py_cmd = [[sys.executable, "-m", "unittest", "discover", "-s", ".agents/skills/evomu-adversarial-review/tests"]]
            py_out = (
                "[review] mocked output (signal: 9, SIGKILL) inside unit test\n"
                "----------------------------------------------------------------------\n"
                "Ran 40 tests in 1.000s\n\nOK\n"
            )
            with mock.patch.object(run_review, "derive_affected_test_commands", return_value=py_cmd), \
                 mock.patch.object(run_review, "_acquire_cargo_test_slot", return_value=None), \
                 mock.patch.object(run_review, "_release_cargo_test_slot"), \
                 mock.patch.object(run_review, "sh", return_value=(0, py_out)):
                _, tm_py = run_review.run_tests(tmp, sdir, 60, base="HEAD")
            self.assertEqual(tm_py["exit"], 0)
            self.assertEqual(tm_py["passed"], 40)
            self.assertEqual(tm_py["santa_blocks"], 0)

        # 7. Process-group termination on timeout in `sh()`
        rc_to, out_to = run_review.sh([sys.executable, "-c", "import time; time.sleep(5)"], REPO_ROOT, timeout=0.2)
        self.assertEqual(rc_to, 124)
        self.assertIn("TIMEOUT", out_to)

    def test_933_client_compat_destiny_rewrites_zero_state_and_present_functions(self):
        import tighten_ratchets  # noqa: E402

        with tempfile.TemporaryDirectory() as tmp:
            compat_rel = "crates/eve-server/src/router/client_compat.rs"
            compat_path = os.path.join(tmp, compat_rel)

            # 1. Both `normalize_destiny_update_arg` and `normalize_destiny_payload_arg` absent -> 0 rewrites, CLEAN & TIGHT
            zero_rs = """\
pub fn normalize_macho_rpc_reply_at(service: &str, method: &str) {
    if service == "charMgr" && method == "GetPublicInfo" {
        let _ = 1;
    }
}

pub fn should_suppress_macho_notification(event: &str) -> bool {
    if event == "DoDestinyUpdate" {
        return true;
    }
    false
}

pub fn normalize_macho_notification_with_sde(event: &str) {
    match event {
        "DoDestinyUpdates" => {}
        _ => {}
    }
}
"""
            _write(compat_path, zero_rs)
            rep_zero = ratchet_checks._scan_client_compat_rs(compat_path)
            self.assertEqual(rep_zero["destiny_rewrites"], 0)
            self.assertFalse(any(r.startswith("destiny:") for r in rep_zero["known_rules"]))
            self.assertIn("suppress:DoDestinyUpdate", rep_zero["known_rules"])
            self.assertIn("notify:DoDestinyUpdates", rep_zero["known_rules"])

            v2_json = {
                "version": 2,
                "counters": {
                    "rpc_rules": {compat_rel: rep_zero["rpc_rules"]},
                    "suppress_rules": {compat_rel: rep_zero["suppress_rules"]},
                    "notify_arms": {compat_rel: rep_zero["notify_arms"]},
                    "destiny_rewrites": {},
                    "production_lines": {compat_rel: rep_zero["production_lines"]},
                    "sequencer_set_state_rewrites": {},
                    "transport_conditionals": {},
                    "direct_layer_test_calls": {},
                    "service_caller_trace_comparisons": {},
                    "service_caller_trace_params": {},
                },
                "known_rules": sorted(rep_zero["known_rules"]),
                "allowed_service_caller_trace_files": [],
                "allowed_it_dispatch_rpc_files": [],
            }
            _write(os.path.join(tmp, "crates/eve-testkit/ratchets/client_compat_ratchet.json"), json.dumps(v2_json, indent=2))
            # All 10/10 client_compat counters are zero_required=True (#933), so non-zero compat baselines are rejected.
            viols_nz = ratchet_checks.check_all_ratchets(tmp, cache_path=os.path.join(tmp, "c.json"))
            self.assertTrue(
                any(v[0] == "RATCHET_CLIENT_COMPAT" and "zero_required=true with non-empty baseline files" in v[1] for v in viols_nz),
                viols_nz,
            )

            # 2. Trivial `normalize_destiny_payload_arg` without `.filter(...)` or `PyRep::Tuple(...) => {` -> 0 rewrites (no error)
            trivial_rs = zero_rs + "\npub fn normalize_destiny_payload_arg(name: &str) -> &str { name }\n"
            _write(compat_path, trivial_rs)
            rep_trivial = ratchet_checks._scan_client_compat_rs(compat_path)
            self.assertEqual(rep_trivial["destiny_rewrites"], 0)
            self.assertFalse(any(r.startswith("destiny:") for r in rep_trivial["known_rules"]))

            # 3. Present functions still count non-zero rewrites & known_rules accurately
            _write(compat_path, _minimal_client_compat_rs())
            rep_present = ratchet_checks._scan_client_compat_rs(compat_path)
            self.assertEqual(rep_present["destiny_rewrites"], 3)
            self.assertIn("destiny:update:AddBalls2", rep_present["known_rules"])
            self.assertIn("destiny:payload:DropCommand", rep_present["known_rules"])
            self.assertIn("destiny:payload:SetState", rep_present["known_rules"])

    def test_933_deleted_client_compat_rs_allowed_and_reintroduction_rejected(self):
        import tighten_ratchets  # noqa: E402

        self.assertEqual(len(ratchet_checks.CLIENT_COMPAT_COUNTER_KEYS), 10)
        with tempfile.TemporaryDirectory() as tmp:
            compat_path = os.path.join(tmp, "crates/eve-server/src/router/client_compat.rs")
            ratchet_path = os.path.join(tmp, "crates/eve-testkit/ratchets/client_compat_ratchet.json")
            base_v2 = {
                "version": 2,
                "counters": {k: {} for k in ratchet_checks.CLIENT_COMPAT_COUNTER_KEYS},
                "known_rules": [],
                "allowed_service_caller_trace_files": [],
                "allowed_it_dispatch_rpc_files": [],
            }
            _write(ratchet_path, json.dumps(base_v2, indent=2))
            # 1. Absent `client_compat.rs` with `{}` counters passes cleanly with 0 violations and 0 slack.
            self.assertFalse(os.path.exists(compat_path))
            self.assertEqual(ratchet_checks.check_all_ratchets(tmp, cache_path=os.path.join(tmp, "c.json")), [])
            self.assertEqual(tighten_ratchets.tighten_ratchets(tmp, write=False, targets=("client_compat",)), ([], 0, []))

            # 2. Every single one of the 10/10 counters enforces `zero_required=True` (non-empty baseline rejected).
            for cname in ratchet_checks.CLIENT_COMPAT_COUNTER_KEYS:
                dirty_doc = json.loads(json.dumps(base_v2))
                dirty_doc["counters"][cname] = {"crates/eve-server/src/dummy.rs": 1}
                _write(ratchet_path, json.dumps(dirty_doc, indent=2))
                viols_c = ratchet_checks.check_all_ratchets(tmp, cache_path=os.path.join(tmp, "c.json"))
                self.assertTrue(
                    any(
                        v[0] == "RATCHET_CLIENT_COMPAT"
                        and ("client_compat counter '%s'" % cname) in v[1]
                        and "zero_required=true with non-empty baseline files" in v[1]
                        for v in viols_c
                    ),
                    "Counter %s did not enforce zero_required=True: %r" % (cname, viols_c),
                )
                # tighten_ratchets also reports slack on non-empty zero_required baselines and zeroes them cleanly.
                _, sl_c, regs_c = tighten_ratchets.tighten_ratchets(tmp, write=False, targets=("client_compat",))
                self.assertEqual(regs_c, [])
                self.assertGreaterEqual(sl_c, 1)

            # 3. Restore all-{} baseline and re-introduce debt across compat/sequencer/caller_trace/direct-layer -> all rejected.
            _write(ratchet_path, json.dumps(base_v2, indent=2))
            _write(compat_path, _minimal_client_compat_rs())
            _write(
                os.path.join(tmp, "crates/eve-server/src/outbound_sequencer.rs"),
                "pub fn restamp_frame() { let mut a = [0u8; 4]; a.copy_from_slice(&[1,2,3,4]); }\n",
            )
            _write(
                os.path.join(tmp, "crates/eve-server/src/services/leak.rs"),
                "pub fn f(caller_trace: &str) -> bool { caller_trace == \"macho\" }\n",
            )
            viols = ratchet_checks.check_all_ratchets(tmp, cache_path=os.path.join(tmp, "c.json"))
            compat_msgs = [v[1] for v in viols if v[0] == "RATCHET_CLIENT_COMPAT"]
            for expected_counter in (
                "rpc_rules",
                "suppress_rules",
                "notify_arms",
                "destiny_rewrites",
                "production_lines",
                "sequencer_set_state_rewrites",
                "transport_conditionals",
                "direct_layer_test_calls",
                "service_caller_trace_comparisons",
                "service_caller_trace_params",
            ):
                self.assertTrue(
                    any(("client_compat counter '%s'" % expected_counter) in m and "regressed" in m for m in compat_msgs),
                    "Expected zero_required regression for %s in %r" % (expected_counter, compat_msgs),
                )
            _, _, regs_all = tighten_ratchets.tighten_ratchets(tmp, write=True, targets=("client_compat",))
            for expected_counter in ratchet_checks.CLIENT_COMPAT_COUNTER_KEYS:
                self.assertTrue(
                    any(("client_compat.%s: zero_required rule regressed" % expected_counter) in r for r in regs_all),
                    "Expected tighten_ratchets zero_required regression for %s in %r" % (expected_counter, regs_all),
                )
            # Baselines must stay {} even after write=True.
            still_zero = ratchet_checks._read_json(ratchet_path)
            self.assertEqual(still_zero["counters"], {k: {} for k in ratchet_checks.CLIENT_COMPAT_COUNTER_KEYS})

        # 4. Live REPO_ROOT has 0 across all 10/10 client_compat counters.
        live_cc = ratchet_checks.scan_client_compat_per_file(REPO_ROOT)
        self.assertEqual(live_cc["counters"], {k: {} for k in ratchet_checks.CLIENT_COMPAT_COUNTER_KEYS})

    def test_external_test_report_stage3_ingestion_and_guards(self):
        import review_lib as rl  # noqa: E402

        def _git(cwd, *args):
            p = subprocess.run(["git"] + list(args), cwd=cwd, capture_output=True, text=True, check=True)
            return p.stdout.strip()

        canary_ok_lines = "".join(
            "test %s ... ok\n" % c
            for c in (run_review.SENTINEL_IT_CANARY_TESTS + run_review.SENTINEL_LIB_CANARY_TESTS)
        )

        def _make_report(verified_sha, base_sha, **overrides):
            doc = {
                "host": "Linux build host",
                "branch": "feat/demo",
                "expected_sha": verified_sha,
                "verified_sha": verified_sha,
                "base_sha": base_sha,
                "infra_error": False,
                "stage2": {"no_default_features_rc": 0, "workspace_tests_check_rc": 0, "wall_sec": 120.5},
                "affected_tests": [
                    "ORCHESTRATOR SUMMARY: exit=0 santa_blocks=0 passed=917 failed=0 scoped=true executed=yes (scoped)\n"
                    + canary_ok_lines
                    + "test services::demo::test_ok ... ok\n"
                    + "test result: ok. 917 passed; 0 failed; 0 ignored; 0 measured\n",
                    {
                        "exit": 0,
                        "santa_blocks": 0,
                        "passed": 917,
                        "failed": 0,
                        "killed": False,
                        "scoped": True,
                        "compile_error": False,
                        "infra_error": False,
                        "non_test_failure": False,
                    },
                ],
            }
            doc.update(overrides)
            return doc

        # 1. Host label sanitization & validation
        self.assertEqual(run_review._sanitize_external_host_label(None), "Linux build host")
        self.assertEqual(run_review._sanitize_external_host_label(""), "Linux build host")
        self.assertEqual(run_review._sanitize_external_host_label("Linux build host"), "Linux build host")
        self.assertEqual(run_review._sanitize_external_host_label("remote-linux-worker-1"), "remote-linux-worker-1")
        for bad_host in (
            "/tmp/build/repo",
            "~/code/repo",
            "box.corp.example.com",
            "10.0.0.1",
            "dev@builder",
            "Linux build host\nFAKE",
            "Linux build host\n",
            "\tLinux build host",
            "host:22",
            123,
        ):
            with self.assertRaises(ValueError, msg="Expected bad host %r to fail validation" % (bad_host,)):
                run_review._sanitize_external_host_label(bad_host)

        with tempfile.TemporaryDirectory() as tmp:
            repo = os.path.join(tmp, "repo")
            os.makedirs(repo)
            _git(repo, "init", "-b", "main")
            _git(repo, "config", "user.email", "test@evomu.local")
            _git(repo, "config", "user.name", "Test")
            _write(os.path.join(repo, "crates/eve-server/src/services/demo.rs"), "pub fn demo() -> i32 { 1 }\n")
            _git(repo, "add", ".")
            _git(repo, "commit", "-m", "initial")
            base_sha = _git(repo, "rev-parse", "HEAD")
            _git(repo, "update-ref", "refs/remotes/origin/main", base_sha)

            _git(repo, "checkout", "-b", "feat/demo", base_sha)
            _write(os.path.join(repo, "crates/eve-server/src/services/demo.rs"), "pub fn demo() -> i32 { 2 }\n")
            _git(repo, "add", ".")
            _git(repo, "commit", "-m", "feat: update demo")
            head_sha = _git(repo, "rev-parse", "HEAD")
            wrong_sha = ("0" if head_sha[0] != "0" else "1") + head_sha[1:]

            # 2. Direct validator checks for every mechanical invariant
            rpath = os.path.join(tmp, "report.json")
            _write(rpath, json.dumps(_make_report(head_sha, base_sha)))
            txt, meta, host = run_review._load_and_validate_external_test_report(rpath, head_sha, base_sha)
            self.assertEqual(host, "Linux build host")
            self.assertTrue(txt.startswith("[external-test-gate host=Linux build host verified_sha=%s base_sha=%s]\n" % (head_sha, base_sha)))
            self.assertTrue(meta["executed"])
            self.assertFalse(meta["pending"])
            self.assertEqual(meta["external_host"], "Linux build host")
            self.assertEqual(meta["verified_sha"], head_sha)
            self.assertEqual(meta["base_sha"], base_sha)

            bad_cases = [
                ("verified_sha mismatch", _make_report(wrong_sha, base_sha, expected_sha=head_sha)),
                ("expected_sha mismatch", _make_report(head_sha, base_sha, expected_sha=wrong_sha)),
                ("base_sha mismatch", _make_report(head_sha, wrong_sha)),
                ("top-level infra_error=True", _make_report(head_sha, base_sha, infra_error=True)),
                ("top-level infra_error missing", {k: v for k, v in _make_report(head_sha, base_sha).items() if k != "infra_error"}),
                ("stage2 no_default_features_rc!=0", _make_report(head_sha, base_sha, stage2={"no_default_features_rc": 1, "workspace_tests_check_rc": 0})),
                ("stage2 workspace_tests_check_rc!=0", _make_report(head_sha, base_sha, stage2={"no_default_features_rc": 0, "workspace_tests_check_rc": 101})),
                ("stage2 bool False trap", _make_report(head_sha, base_sha, stage2={"no_default_features_rc": False, "workspace_tests_check_rc": 0})),
                ("meta infra_error=True", _make_report(head_sha, base_sha, affected_tests=["out", {"exit": 101, "passed": 0, "failed": 0, "infra_error": True}])),
                ("meta killed=True", _make_report(head_sha, base_sha, affected_tests=["out", {"exit": -9, "passed": 0, "failed": 0, "killed": True}])),
                ("meta compile_error=True", _make_report(head_sha, base_sha, affected_tests=["out", {"exit": 101, "passed": 0, "failed": 0, "compile_error": True}])),
                ("empty raw_text", _make_report(head_sha, base_sha, affected_tests=["   ", {"exit": 0, "passed": 1, "failed": 0}])),
                ("bad affected_tests shape", _make_report(head_sha, base_sha, affected_tests=["only_one"])),
                ("bad host FQDN", _make_report(head_sha, base_sha, host="worker.corp.example.com")),
                (
                    "raw_text count mismatch",
                    _make_report(
                        head_sha,
                        base_sha,
                        affected_tests=[
                            "test result: ok. 10 passed; 0 failed; 0 ignored; 0 measured\n",
                            {"exit": 0, "passed": 917, "failed": 0, "santa_blocks": 0},
                        ],
                    ),
                ),
                (
                    "raw_text missing summary",
                    _make_report(
                        head_sha,
                        base_sha,
                        affected_tests=[
                            "ORCHESTRATOR SUMMARY: exit=0 passed=917 failed=0\n",
                            {"exit": 0, "passed": 917, "failed": 0, "santa_blocks": 0},
                        ],
                    ),
                ),
                (
                    "FAILED line while meta.failed=0",
                    _make_report(
                        head_sha,
                        base_sha,
                        affected_tests=[
                            "test services::demo::test_bad ... FAILED\n"
                            "test result: ok. 5 passed; 0 failed; 0 ignored; 0 measured\n",
                            {"exit": 0, "passed": 5, "failed": 0, "santa_blocks": 0},
                        ],
                    ),
                ),
                (
                    "0-test report rejected",
                    _make_report(
                        head_sha,
                        base_sha,
                        affected_tests=[
                            "test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured\n",
                            {"exit": 0, "passed": 0, "failed": 0, "santa_blocks": 0},
                        ],
                    ),
                ),
                (
                    "negative passed count",
                    _make_report(
                        head_sha,
                        base_sha,
                        affected_tests=[
                            "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured\n",
                            {"exit": 0, "passed": -1, "failed": 0, "santa_blocks": 0},
                        ],
                    ),
                ),
                (
                    "negative failed count",
                    _make_report(
                        head_sha,
                        base_sha,
                        affected_tests=[
                            "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured\n",
                            {"exit": 0, "passed": 1, "failed": -1, "santa_blocks": 0},
                        ],
                    ),
                ),
                (
                    "santa_blocks=None rejected",
                    _make_report(
                        head_sha,
                        base_sha,
                        affected_tests=[
                            "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured\n",
                            {"exit": 0, "passed": 1, "failed": 0, "santa_blocks": None},
                        ],
                    ),
                ),
                (
                    "santa_blocks string rejected",
                    _make_report(
                        head_sha,
                        base_sha,
                        affected_tests=[
                            "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured\n",
                            {"exit": 0, "passed": 1, "failed": 0, "santa_blocks": "0"},
                        ],
                    ),
                ),
                (
                    "santa_blocks bool rejected",
                    _make_report(
                        head_sha,
                        base_sha,
                        affected_tests=[
                            "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured\n",
                            {"exit": 0, "passed": 1, "failed": 0, "santa_blocks": False},
                        ],
                    ),
                ),
                (
                    "santa_blocks negative rejected",
                    _make_report(
                        head_sha,
                        base_sha,
                        affected_tests=[
                            "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured\n",
                            {"exit": 0, "passed": 1, "failed": 0, "santa_blocks": -1},
                        ],
                    ),
                ),
            ]
            for label, payload in bad_cases:
                _write(rpath, json.dumps(payload))
                with self.assertRaises(ValueError, msg="Expected %s to raise ValueError" % label):
                    run_review._load_and_validate_external_test_report(rpath, head_sha, base_sha)

            # 3. CLI mutual exclusion with --skip-tests and --final -> exit 3 (INVALID / ERROR)
            run_review_py = os.path.join(SCRIPTS_DIR, "run_review.py")
            _write(rpath, json.dumps(_make_report(head_sha, base_sha)))
            for extra in ("--skip-tests", "--final"):
                proc = subprocess.run(
                    [sys.executable, run_review_py, "--in-place", "--external-test-report", rpath, extra],
                    cwd=repo,
                    capture_output=True,
                    text=True,
                )
                self.assertEqual(proc.returncode, 3, "Expected exit 3 for %s: %s" % (extra, proc.stdout + proc.stderr))

            # 4. End-to-end run_review.main() helper in temp repo (0 local Cargo, mocked LLM reviewer & parity)
            def _run_main(report_doc, llm_verdict="PASS", red_state_path="", argv_extra=()):
                _write(rpath, json.dumps(report_doc))
                seen = {"tests_txt_before_llm": None, "parity_calls": [], "local_compile": 0, "local_testrun": 0}

                def fake_parity(r, sd, ctx_dir, assume_tests_pass=False, out_name="parity.json", md_name="parity.md"):
                    seen["parity_calls"].append((assume_tests_pass, out_name))
                    pdoc = {"summary": {"percent_closed": 99.0, "closed_rows": 10, "total_rows": 10, "complete": False}, "rows": {}}
                    _write(os.path.join(ctx_dir, out_name), json.dumps(pdoc))
                    _write(os.path.join(ctx_dir, md_name), "# Parity\n")
                    return pdoc["summary"], "# Parity\n"

                def fake_launch(cmd, r, sd, run_dir, tb, ts, valid, prefix, check_tree=True, chain=None):
                    tpath = os.path.join(run_dir, "context", "tests.txt")
                    if os.path.isfile(tpath):
                        with open(tpath, encoding="utf-8") as fh:
                            seen["tests_txt_before_llm"] = fh.read()
                    so = {
                        "verdict": llm_verdict,
                        "summary": "Reviewer saw executed external tests.",
                        "blocking_findings": [],
                        "claims_assessment": [],
                        "open_findings_status": [],
                        "report_markdown": "# Review\n",
                    }
                    return llm_verdict, so, "conv-ext-1", "gemini-pro-next"

                def fail_compile(*_args, **_kwargs):
                    seen["local_compile"] += 1
                    raise AssertionError("Step 0 local cargo check must NOT run with --external-test-report")

                def fail_testrun(*_args, **_kwargs):
                    seen["local_testrun"] += 1
                    raise AssertionError("Local TestRun must NOT start with --external-test-report")

                env_patch = {"EVOMU_REVIEW_NO_CARRY": "1"}
                if red_state_path is not None:
                    env_patch["EVOMU_HOURLY_CI_STATE_PATH"] = red_state_path
                argv = ["run_review.py", "--in-place", "--no-auto-audit", "--base", "origin/main", "--external-test-report", rpath] + list(argv_extra)
                old_cwd = os.getcwd()
                try:
                    os.chdir(repo)
                    with mock.patch.object(sys, "argv", argv), \
                         mock.patch.dict(os.environ, env_patch), \
                         mock.patch.object(run_review, "run_parity", side_effect=fake_parity), \
                         mock.patch.object(run_review, "launch_reviewer", side_effect=fake_launch), \
                         mock.patch.object(run_review, "run_compile_precheck", side_effect=fail_compile), \
                         mock.patch.object(run_review, "TestRun", side_effect=fail_testrun), \
                         mock.patch.object(rl, "archive_review"):
                        rc = run_review.main()
                finally:
                    os.chdir(old_cwd)
                return rc, seen

            # 4a. Rejected reports -> exit 3 (never FAIL=2, zero local cargo, zero LLM calls, zero reviews recorded)
            for reject_doc in (
                _make_report(wrong_sha, base_sha, expected_sha=head_sha),
                _make_report(head_sha, wrong_sha),
                _make_report(head_sha, base_sha, infra_error=True),
                _make_report(head_sha, base_sha, stage2={"no_default_features_rc": 1, "workspace_tests_check_rc": 0}),
            ):
                rc_rej, seen_rej = _run_main(reject_doc)
                self.assertEqual(rc_rej, 3)
                self.assertIsNone(seen_rej["tests_txt_before_llm"])
                self.assertEqual(seen_rej["local_compile"], 0)
                self.assertEqual(seen_rej["local_testrun"], 0)
            self.assertEqual(rl.load_state(repo).get("reviews", []), [])

            # 4b. Clean valid ingestion -> PASS (exit 0), tests.txt populated BEFORE LLM, assume_tests_pass=False up front, 0 local cargo
            rc_ok, seen_ok = _run_main(_make_report(head_sha, base_sha))
            self.assertEqual(rc_ok, 0)
            self.assertEqual(seen_ok["local_compile"], 0)
            self.assertEqual(seen_ok["local_testrun"], 0)
            self.assertEqual(seen_ok["parity_calls"], [(False, "parity.json")])
            self.assertIsNotNone(seen_ok["tests_txt_before_llm"])
            self.assertTrue(
                seen_ok["tests_txt_before_llm"].startswith(
                    "[external-test-gate host=Linux build host verified_sha=%s base_sha=%s]\n" % (head_sha, base_sha)
                )
            )
            st_ok = rl.load_state(repo)["reviews"][-1]
            self.assertEqual(st_ok["verdict"], "PASS")
            self.assertTrue(st_ok["tests_executed"])
            self.assertEqual(st_ok["external_host"], "Linux build host")
            tsum_ok = json.loads(st_ok["test_summary"])
            self.assertEqual(tsum_ok["external_host"], "Linux build host")
            self.assertEqual(tsum_ok["verified_sha"], head_sha)
            with open(st_ok["report"], encoding="utf-8") as fh:
                self.assertIn("| external_host | `Linux build host` |", fh.read())

            # 4c. Known-red subtraction on external report -> stays PASS (exit 0) when all failures match hourly_test_suite_state.json
            red_path = os.path.join(tmp, "hourly_test_suite_state.json")
            _write(
                red_path,
                json.dumps({
                    "status": "FAIL",
                    "main_sha": base_sha,
                    "p0_issue": {"number": 1668},
                    "failed_tests": [
                        "services::known_red::test_one",
                        "services::known_red::test_two",
                    ],
                }),
            )
            known_red_doc = _make_report(
                head_sha,
                base_sha,
                affected_tests=[
                    "ORCHESTRATOR SUMMARY: exit=101 santa_blocks=0 passed=917 failed=2 scoped=true executed=yes (scoped)\n"
                    + canary_ok_lines
                    + "test services::known_red::test_one ... FAILED\n"
                    + "test services::known_red::test_two ... FAILED\n"
                    + "test result: FAILED. 917 passed; 2 failed; 0 ignored; 0 measured\n",
                    {
                        "exit": 101,
                        "santa_blocks": 0,
                        "passed": 917,
                        "failed": 2,
                        "killed": False,
                        "scoped": True,
                        "compile_error": False,
                        "infra_error": False,
                        "non_test_failure": False,
                    },
                ],
            )
            rc_kr, _ = _run_main(known_red_doc, red_state_path=red_path)
            self.assertEqual(rc_kr, 0)
            st_kr = rl.load_state(repo)["reviews"][-1]
            self.assertEqual(st_kr["verdict"], "PASS")
            self.assertEqual(st_kr["external_host"], "Linux build host")
            tsum_kr = json.loads(st_kr["test_summary"])
            self.assertTrue(tsum_kr.get("red_main_subtracted"))
            self.assertEqual(tsum_kr.get("preexisting_red_main_issue"), 1668)

            # 4d. New failure NOT in known-red -> downgrades PASS -> FAIL (exit 2)
            new_fail_doc = _make_report(
                head_sha,
                base_sha,
                affected_tests=[
                    "ORCHESTRATOR SUMMARY: exit=101 santa_blocks=0 passed=917 failed=3 scoped=true executed=yes (scoped)\n"
                    + canary_ok_lines
                    + "test services::known_red::test_one ... FAILED\n"
                    + "test services::known_red::test_two ... FAILED\n"
                    + "test services::new_reg::test_broken ... FAILED\n"
                    + "test result: FAILED. 917 passed; 3 failed; 0 ignored; 0 measured\n",
                    {
                        "exit": 101,
                        "santa_blocks": 0,
                        "passed": 917,
                        "failed": 3,
                        "killed": False,
                        "scoped": True,
                        "compile_error": False,
                        "infra_error": False,
                        "non_test_failure": False,
                    },
                ],
            )
            rc_nf, _ = _run_main(new_fail_doc, red_state_path=red_path)
            self.assertEqual(rc_nf, run_review.EXIT["FAIL"])
            st_nf = rl.load_state(repo)["reviews"][-1]
            self.assertEqual(st_nf["verdict"], "FAIL")
            with open(os.path.join(os.path.dirname(st_nf["report"]), "result.json"), encoding="utf-8") as fh:
                res_nf = json.load(fh)
            self.assertTrue(
                any(f.get("id") == "ORCHESTRATOR-POST-REVIEW-TEST-FAIL" for f in res_nf["structured"]["blocking_findings"])
            )
            self.assertIn("services::new_reg::test_broken", json.loads(res_nf["meta"]["test_summary"]).get("new_failures", []))

            # 4e. Unclosed diff-tagged parity row on external report -> downgrades PASS -> FAIL (exit 2)
            def fake_parity_unclosed(r, sd, ctx_dir, assume_tests_pass=False, out_name="parity.json", md_name="parity.md"):
                pdoc = {
                    "summary": {"percent_closed": 98.0, "closed_rows": 9, "total_rows": 10, "complete": False},
                    "rows": {"feat:demo.row": {"status": "TEST_NOT_PASSING"}},
                }
                _write(os.path.join(ctx_dir, out_name), json.dumps(pdoc))
                _write(os.path.join(ctx_dir, md_name), "# Parity\n")
                return pdoc["summary"], "# Parity\n"

            _write(rpath, json.dumps(_make_report(head_sha, base_sha)))
            old_cwd = os.getcwd()
            try:
                os.chdir(repo)
                with mock.patch.object(sys, "argv", ["run_review.py", "--in-place", "--no-auto-audit", "--base", "origin/main", "--external-test-report", rpath]), \
                     mock.patch.dict(os.environ, {"EVOMU_REVIEW_NO_CARRY": "1", "EVOMU_HOURLY_CI_STATE_PATH": ""}), \
                     mock.patch.object(run_review, "run_parity", side_effect=fake_parity_unclosed), \
                     mock.patch.object(run_review, "_collect_diff_parity_rows", return_value={"feat:demo.row"}), \
                     mock.patch.object(run_review, "launch_reviewer", return_value=("PASS", {"verdict": "PASS", "summary": "ok", "blocking_findings": [], "claims_assessment": [], "open_findings_status": [], "report_markdown": "# R\n"}, "c-u", "gemini-pro-next")), \
                     mock.patch.object(run_review, "run_compile_precheck", side_effect=AssertionError("no local compile")), \
                     mock.patch.object(run_review, "TestRun", side_effect=AssertionError("no local TestRun")), \
                     mock.patch.object(rl, "archive_review"):
                    rc_uncl = run_review.main()
            finally:
                os.chdir(old_cwd)
            self.assertEqual(rc_uncl, run_review.EXIT["FAIL"])

            # 4f. Carry-over review + --external-test-report succeeds (does NOT reject as --skip-tests)
            fake_carry = {
                "timestamp": "20261130-000000",
                "head": head_sha,
                "model": "gemini-pro-next",
                "verdict": "PASS",
                "code_verdict": "PASS",
                "conversation_id": "conv-carry",
                "report": st_ok["report"],
            }
            old_cwd = os.getcwd()
            try:
                os.chdir(repo)
                with mock.patch.object(sys, "argv", ["run_review.py", "--in-place", "--no-auto-audit", "--base", "origin/main", "--external-test-report", rpath]), \
                     mock.patch.dict(os.environ, {"EVOMU_REVIEW_NO_CARRY": "0", "EVOMU_HOURLY_CI_STATE_PATH": ""}), \
                     mock.patch.object(run_review, "find_carry_review", return_value=(fake_carry, "pid-1")), \
                     mock.patch.object(run_review, "run_parity", return_value=({"percent_closed": 99.0, "closed_rows": 10, "total_rows": 10, "complete": False}, "# Parity\n")), \
                     mock.patch.object(run_review, "launch_reviewer", side_effect=AssertionError("carried verdict should not relaunch LLM")), \
                     mock.patch.object(run_review, "run_compile_precheck", side_effect=AssertionError("no local compile")), \
                     mock.patch.object(run_review, "TestRun", side_effect=AssertionError("no local TestRun")), \
                     mock.patch.object(rl, "archive_review"):
                    rc_carry = run_review.main()
            finally:
                os.chdir(old_cwd)
            self.assertEqual(rc_carry, 0)

            # 4g. snapshot_review rejects missing --external-test-report with exit 3 before creating any worktree
            missing_proc = subprocess.run(
                [sys.executable, run_review_py, "--external-test-report", os.path.join(tmp, "does_not_exist.json")],
                cwd=repo,
                capture_output=True,
                text=True,
            )
            self.assertEqual(missing_proc.returncode, 3, missing_proc.stdout + missing_proc.stderr)

        # 5. Docs alignment check
        with open(os.path.join(SKILL_DIR, "references", "reviewer_brief.md"), encoding="utf-8") as fh:
            brief_txt = fh.read()
        with open(os.path.join(SKILL_DIR, "SKILL.md"), encoding="utf-8") as fh:
            skill_txt = fh.read()
        self.assertIn("[external-test-gate host=", brief_txt)
        self.assertIn("--external-test-report", skill_txt)
        self.assertIn("[external-test-gate host=... verified_sha=... base_sha=...]", skill_txt)

    def test_snapshot_review_executes_overlaid_snap_script_over_stale_main_root(self):
        """snapshot_review() must execute snap/.agents/.../run_review.py overlaid from gate_ref
        rather than a stale primary checkout copy, and fall back cleanly when snap lacks it."""
        import argparse
        import tempfile
        import run_review
        import review_lib as rl

        script_rel = os.path.join(
            ".agents", "skills", "evomu-adversarial-review", "scripts", "run_review.py"
        )

        with tempfile.TemporaryDirectory() as tmp:
            main_root = os.path.realpath(os.path.join(tmp, "repo"))
            wt_root = os.path.realpath(os.path.join(tmp, "wt-track"))
            os.makedirs(main_root)

            def _git(cwd, *args):
                proc = subprocess.run(
                    ["git", *args], cwd=cwd, capture_output=True, text=True, check=True
                )
                return proc.stdout.strip()

            _git(main_root, "init", "-b", "main")
            _git(main_root, "config", "user.email", "test@example.com")
            _git(main_root, "config", "user.name", "Test")

            # Commit 1 on `main`: stale main_root run_review.py that exits 99 if invoked.
            stale_script_path = os.path.join(main_root, script_rel)
            os.makedirs(os.path.dirname(stale_script_path), exist_ok=True)
            with open(stale_script_path, "w", encoding="utf-8") as fh:
                fh.write("#!/usr/bin/env python3\nimport sys\nsys.stderr.write('STALE_MAIN_EXECUTED\\n')\nsys.exit(99)\n")
            with open(os.path.join(main_root, "lib.txt"), "w", encoding="utf-8") as fh:
                fh.write("base\n")
            _git(main_root, "add", ".")
            _git(main_root, "commit", "-m", "initial stale main")
            base_main_sha = _git(main_root, "rev-parse", "HEAD")

            # Commit 2 only on `refs/remotes/origin/main` (while primary checkout `main` stays stale!).
            record_file = os.path.realpath(os.path.join(tmp, "child_exec.json"))
            new_stub = (
                "#!/usr/bin/env python3\n"
                "import json, os, sys\n"
                "rec_path = os.environ['TEST_SNAP_RECORD']\n"
                "cwd = os.path.realpath(os.getcwd())\n"
                "sdir = os.path.join(cwd, '.evomu-reviews')\n"
                "ts = '20261130-235959'\n"
                "rdir = os.path.join(sdir, ts)\n"
                "os.makedirs(rdir, exist_ok=True)\n"
                "rpath = os.path.join(rdir, 'report.md')\n"
                "with open(rpath, 'w', encoding='utf-8') as fh:\n"
                "    fh.write('# PASS from overlaid snap script\\n')\n"
                "with open(os.path.join(sdir, 'latest.md'), 'w', encoding='utf-8') as fh:\n"
                "    fh.write('# PASS from overlaid snap script\\n')\n"
                "st = {'reviews': [{'timestamp': ts, 'mode': 'claims', 'verdict': 'PASS', "
                "'report': rpath, 'tree': 'deadbeef'}]}\n"
                "with open(os.path.join(sdir, 'state.json'), 'w', encoding='utf-8') as fh:\n"
                "    json.dump(st, fh)\n"
                "with open(rec_path, 'w', encoding='utf-8') as fh:\n"
                "    json.dump({\n"
                "        'script': os.path.realpath(__file__),\n"
                "        'cwd': cwd,\n"
                "        'argv': sys.argv[1:],\n"
                "        'target_dir': os.environ.get('EVOMU_REVIEW_TARGET_DIR'),\n"
                "    }, fh)\n"
                "sys.exit(0)\n"
            )
            _git(main_root, "checkout", "-b", "origin-main-staging")
            with open(stale_script_path, "w", encoding="utf-8") as fh:
                fh.write(new_stub)
            _git(main_root, "add", script_rel)
            _git(main_root, "commit", "-m", "origin/main adds new run_review.py flag")
            origin_main_sha = _git(main_root, "rev-parse", "HEAD")
            _git(main_root, "update-ref", "refs/remotes/origin/main", origin_main_sha)
            # Switch primary checkout back to stale `main` and delete staging branch.
            _git(main_root, "checkout", "main")
            _git(main_root, "branch", "-D", "origin-main-staging")
            self.assertEqual(_git(main_root, "rev-parse", "HEAD"), base_main_sha)

            # Create a linked worktree branched off `origin/main` with a code commit.
            _git(main_root, "worktree", "add", "-b", "track-branch", wt_root, origin_main_sha)
            with open(os.path.join(wt_root, "lib.txt"), "w", encoding="utf-8") as fh:
                fh.write("updated\n")
            _git(wt_root, "add", "lib.txt")
            _git(wt_root, "commit", "-m", "track change")
            track_sha = _git(wt_root, "rev-parse", "HEAD")

            ext_report = os.path.realpath(os.path.join(tmp, "stage3.json"))
            with open(ext_report, "w", encoding="utf-8") as fh:
                fh.write("{}\n")

            args = argparse.Namespace(
                commit="HEAD",
                mode="claims",
                claims_file=None,
                base=origin_main_sha,
                external_test_report=ext_report,
                no_auto_audit=True,
                foreground_audit=False,
            )
            fake_argv = [
                "run_review.py",
                "--base", origin_main_sha,
                "--external-test-report", ext_report,
                "--no-auto-audit",
            ]
            with mock.patch.object(sys, "argv", fake_argv), \
                 mock.patch.dict(os.environ, {"TEST_SNAP_RECORD": record_file}):
                rc = run_review.snapshot_review(args, wt_root)

            self.assertEqual(rc, 0, "snapshot_review should run overlaid snap script, not stale main_root script")
            with open(record_file, encoding="utf-8") as fh:
                rec = json.load(fh)
            expected_snap_script = os.path.join(rec["cwd"], script_rel)
            self.assertEqual(rec["script"], expected_snap_script)
            self.assertNotEqual(rec["script"], os.path.realpath(stale_script_path))
            self.assertIn("--in-place", rec["argv"])
            self.assertIn("--from-snapshot", rec["argv"])
            self.assertIn("--external-test-report", rec["argv"])
            self.assertIn(ext_report, rec["argv"])
            self.assertEqual(
                os.path.realpath(rec["target_dir"]),
                os.path.realpath(os.path.join(wt_root, ".evomu-reviews", "target")),
            )
            # Snapshot worktree cleaned up; results brought home & archived.
            self.assertFalse(os.path.exists(rec["cwd"]), "snapshot worktree must be removed after review")
            wt_state = rl.load_state(wt_root)
            self.assertEqual(len(wt_state["reviews"]), 1)
            self.assertEqual(wt_state["reviews"][0]["snapshot_commit"], track_sha)
            self.assertTrue(
                wt_state["reviews"][0]["report"].startswith(os.path.join(wt_root, ".evomu-reviews")),
                wt_state["reviews"][0]["report"],
            )
            self.assertTrue(os.path.isfile(os.path.join(wt_root, ".evomu-reviews", "latest.md")))
            arch_index = os.path.join(main_root, ".evomu-reviews", "review_archive", "index.jsonl")
            self.assertTrue(os.path.isfile(arch_index))

            # Fallback case: repo without `.agents/.../run_review.py` in snapshot falls back to main_root copy.
            fb_repo = os.path.realpath(os.path.join(tmp, "fb-repo"))
            fb_record = os.path.realpath(os.path.join(tmp, "fb_exec.json"))
            os.makedirs(fb_repo)
            _git(fb_repo, "init", "-b", "main")
            _git(fb_repo, "config", "user.email", "test@example.com")
            _git(fb_repo, "config", "user.name", "Test")
            with open(os.path.join(fb_repo, "file.txt"), "w", encoding="utf-8") as fh:
                fh.write("v1\n")
            _git(fb_repo, "add", "file.txt")
            _git(fb_repo, "commit", "-m", "no agents dir yet")
            fb_main_script = os.path.join(fb_repo, script_rel)
            os.makedirs(os.path.dirname(fb_main_script), exist_ok=True)
            with open(fb_main_script, "w", encoding="utf-8") as fh:
                fh.write(
                    "#!/usr/bin/env python3\n"
                    "import json, os, sys\n"
                    "with open(os.environ['TEST_SNAP_RECORD'], 'w', encoding='utf-8') as f:\n"
                    "    json.dump({'script': os.path.realpath(__file__)}, f)\n"
                    "sys.exit(0)\n"
                )
            fb_args = argparse.Namespace(
                commit="HEAD",
                mode="claims",
                claims_file=None,
                base="HEAD",
                external_test_report=None,
                no_auto_audit=True,
                foreground_audit=False,
            )
            with mock.patch.object(sys, "argv", ["run_review.py", "--no-auto-audit"]), \
                 mock.patch.dict(os.environ, {"TEST_SNAP_RECORD": fb_record}):
                fb_rc = run_review.snapshot_review(fb_args, fb_repo)
            self.assertEqual(fb_rc, 0)
            with open(fb_record, encoding="utf-8") as fh:
                fb_rec = json.load(fh)
            self.assertEqual(fb_rec["script"], os.path.realpath(fb_main_script))

    def test_proc01_subtracted_red_main_exemption_and_guards(self):
        """PROC-01 rubric enforcement must NOT false-promote a `scope='pre_existing'` P1 citing
        exclusively a mechanically subtracted known-red-main test, while still strictly FAILing
        on `existing_test_regression`, `own_diff`, unscoped, P0, empty subtracted set, or any
        non-subtracted test failure."""
        import copy
        import tempfile
        import run_review
        import review_lib as rl

        sub_full = "combat_weapons_wrecks::gh1082_weapons_and_death::podded_capsule_removeballs_reaches_observers"
        sub_tuple = (sub_full,)

        # 1. Exact #1639 r3 P1-PRE-01 payload (includes Ballpark::push_remove_ball_ids & file paths).
        p1_pre_subtracted = {
            "id": "P1-PRE-01",
            "severity": "P1",
            "scope": "pre_existing",
            "title": "Pre-existing failing/flaky test `podded_capsule_removeballs_reaches_observers` due to same-tick RemoveBalls deferral",
            "evidence": (
                "context/tests.txt:36 reports "
                "`combat_weapons_wrecks::gh1082_weapons_and_death::podded_capsule_removeballs_reaches_observers ... FAILED` "
                "at `crates/eve-server/tests/it/combat_weapons_wrecks.rs:2052`. "
                "`Ballpark::push_remove_ball_ids` defers delivery. Untouched by `inventory_fitting.rs`."
            ),
            "fix": "Advance tick in `crates/eve-server/tests/it/combat_weapons_wrecks.rs:2022-2054`.",
        }

        def _so(*findings):
            return {
                "verdict": "PASS_WITH_ISSUES",
                "summary": "pre-existing only",
                "claims_assessment": [],
                "blocking_findings": [copy.deepcopy(f) for f in findings],
            }

        # 1a. Exempted ONLY when subtracted_red_main_tests contains the cited test -> stays PASS_WITH_ISSUES.
        v_ok, r_ok = run_review._enforce_verdict_rubric(
            "PASS_WITH_ISSUES",
            _so(p1_pre_subtracted),
            changed_files=["crates/eve-server/src/services/inventory_fitting.rs"],
            subtracted_red_main_tests=sub_tuple,
        )
        self.assertEqual(v_ok, "PASS_WITH_ISSUES", r_ok)
        self.assertEqual(r_ok, [])

        # 1b. Empty subtracted_red_main_tests -> STILL promoted to FAIL (PROC-01 preserved!).
        v_empty, r_empty = run_review._enforce_verdict_rubric(
            "PASS_WITH_ISSUES",
            _so(p1_pre_subtracted),
            changed_files=["crates/eve-server/src/services/inventory_fitting.rs"],
            subtracted_red_main_tests=(),
        )
        self.assertEqual(v_empty, "FAIL", r_empty)

        # 1c. scope='pre_existing' P1 citing an UN-subtracted test -> STILL promoted to FAIL.
        p1_pre_other = {
            "id": "P1-PRE-OTHER",
            "severity": "P1",
            "scope": "pre_existing",
            "title": "Existing test `other_mod::test_unsubtracted` is now flaky",
            "evidence": "context/tests.txt reports `other_mod::test_unsubtracted ... FAILED`",
            "fix": "Stabilize test",
        }
        v_other, r_other = run_review._enforce_verdict_rubric(
            "PASS_WITH_ISSUES",
            _so(p1_pre_other),
            changed_files=["crates/eve-server/src/services/inventory_fitting.rs"],
            subtracted_red_main_tests=sub_tuple,
        )
        self.assertEqual(v_other, "FAIL", r_other)

        # 1d. Mixed finding citing BOTH subtracted test AND a non-subtracted failure -> STILL promoted to FAIL.
        mixed_variants = [
            dict(p1_pre_subtracted, evidence=p1_pre_subtracted["evidence"] + " Also `services::foo::test_new_break ... FAILED`."),
            dict(p1_pre_subtracted, title="Pre-existing failing tests `podded_capsule_removeballs_reaches_observers` and `test_other_regression`"),
            dict(p1_pre_subtracted, fix="Also fix why `other_flaky_fn` is flaky in tests."),
        ]
        for idx, mf in enumerate(mixed_variants):
            vm, rm = run_review._enforce_verdict_rubric(
                "PASS_WITH_ISSUES",
                _so(mf),
                changed_files=["crates/eve-server/src/services/inventory_fitting.rs"],
                subtracted_red_main_tests=sub_tuple,
            )
            self.assertEqual(vm, "FAIL", f"mixed variant {idx} must promote to FAIL: {rm}")

        # 1e. scope='existing_test_regression' citing subtracted test -> MUST STILL FAIL (never bypassed!).
        v_etr, r_etr = run_review._enforce_verdict_rubric(
            "PASS_WITH_ISSUES",
            _so(dict(p1_pre_subtracted, scope="existing_test_regression")),
            changed_files=["crates/eve-server/src/services/inventory_fitting.rs"],
            subtracted_red_main_tests=sub_tuple,
        )
        self.assertEqual(v_etr, "FAIL", r_etr)

        # 1f. scope='own_diff' P1 -> MUST STILL FAIL.
        v_own, r_own = run_review._enforce_verdict_rubric(
            "PASS_WITH_ISSUES",
            _so(dict(p1_pre_subtracted, scope="own_diff")),
            changed_files=["crates/eve-server/src/services/inventory_fitting.rs"],
            subtracted_red_main_tests=sub_tuple,
        )
        self.assertEqual(v_own, "FAIL", r_own)

        # 1g. Unscoped P1 or P0 citing subtracted test -> MUST STILL FAIL.
        v_unscoped, _ = run_review._enforce_verdict_rubric(
            "PASS_WITH_ISSUES",
            _so(dict(p1_pre_subtracted, scope="")),
            changed_files=["crates/eve-server/src/services/inventory_fitting.rs"],
            subtracted_red_main_tests=sub_tuple,
        )
        self.assertEqual(v_unscoped, "FAIL")
        v_p0, _ = run_review._enforce_verdict_rubric(
            "PASS_WITH_ISSUES",
            _so(dict(p1_pre_subtracted, severity="P0")),
            changed_files=["crates/eve-server/src/services/inventory_fitting.rs"],
            subtracted_red_main_tests=sub_tuple,
        )
        self.assertEqual(v_p0, "FAIL")

        # 2. _extract_subtracted_red_main_tests strictness
        self.assertEqual(
            run_review._extract_subtracted_red_main_tests({
                "red_main_subtracted": True,
                "preexisting_red_main_tests": [sub_full],
                "new_failures": [],
            }),
            sub_tuple,
        )
        self.assertEqual(
            run_review._extract_subtracted_red_main_tests(json.dumps({
                "red_main_subtracted": True,
                "preexisting_red_main_tests": [sub_full],
                "new_failures": [],
            })),
            sub_tuple,
        )
        self.assertEqual(
            run_review._extract_subtracted_red_main_tests({
                "red_main_subtracted": True,
                "preexisting_red_main_tests": [sub_full],
                "new_failures": ["other::test_new"],
            }),
            (),
        )
        self.assertEqual(
            run_review._extract_subtracted_red_main_tests({
                "red_main_subtracted": False,
                "preexisting_red_main_tests": [sub_full],
                "new_failures": [],
            }),
            (),
        )

        # 3. End-to-end run_review.main() with --external-test-report + known-red-main subtraction (#1668)
        with tempfile.TemporaryDirectory() as tmp:
            repo = os.path.realpath(os.path.join(tmp, "repo"))
            os.makedirs(repo)
            subprocess.run(["git", "init", "-b", "main"], cwd=repo, check=True, capture_output=True)
            subprocess.run(["git", "config", "user.email", "test@example.com"], cwd=repo, check=True, capture_output=True)
            subprocess.run(["git", "config", "user.name", "Test"], cwd=repo, check=True, capture_output=True)
            with open(os.path.join(repo, "lib.rs"), "w", encoding="utf-8") as fh:
                fh.write("pub fn f() -> i32 { 1 }\n")
            subprocess.run(["git", "add", "lib.rs"], cwd=repo, check=True, capture_output=True)
            subprocess.run(["git", "commit", "-m", "base"], cwd=repo, check=True, capture_output=True)
            base_sha = subprocess.run(["git", "rev-parse", "HEAD"], cwd=repo, check=True, capture_output=True, text=True).stdout.strip()
            subprocess.run(["git", "update-ref", "refs/remotes/origin/main", base_sha], cwd=repo, check=True, capture_output=True)
            subprocess.run(["git", "checkout", "-b", "feat/test-proc01"], cwd=repo, check=True, capture_output=True)
            with open(os.path.join(repo, "lib.rs"), "w", encoding="utf-8") as fh:
                fh.write("pub fn f() -> i32 { 2 }\n")
            subprocess.run(["git", "add", "lib.rs"], cwd=repo, check=True, capture_output=True)
            subprocess.run(["git", "commit", "-m", "feat: update f"], cwd=repo, check=True, capture_output=True)
            head_sha = subprocess.run(["git", "rev-parse", "HEAD"], cwd=repo, check=True, capture_output=True, text=True).stdout.strip()

            red_path = os.path.join(tmp, "hourly_test_suite_state.json")
            with open(red_path, "w", encoding="utf-8") as fh:
                json.dump({
                    "status": "FAIL",
                    "main_sha": base_sha,
                    "p0_issue": {"number": 1668},
                    "failed_tests": [sub_full],
                }, fh)

            def _write_ext_report(fname, failed_names):
                canary_lines = [
                    "test %s ... ok" % c
                    for c in (run_review.SENTINEL_IT_CANARY_TESTS + run_review.SENTINEL_LIB_CANARY_TESTS)
                ]
                passed_cnt = len(canary_lines)
                out_lines = ["running %d tests" % (passed_cnt + len(failed_names))] + canary_lines
                for nm in failed_names:
                    out_lines.append("test %s ... FAILED" % nm)
                out_lines.append(
                    "test result: FAILED. %d passed; %d failed; 0 ignored; 0 measured; 0 filtered out"
                    % (passed_cnt, len(failed_names))
                )
                raw_text = "\n".join(out_lines) + "\n"
                meta = {
                    "exit": 101 if failed_names else 0,
                    "santa_blocks": 0,
                    "passed": passed_cnt,
                    "failed": len(failed_names),
                    "killed": False,
                    "scoped": True,
                    "compile_error": False,
                    "infra_error": False,
                    "non_test_failure": False,
                }
                doc = {
                    "host": "Linux build host",
                    "branch": "feat/test-proc01",
                    "expected_sha": head_sha,
                    "verified_sha": head_sha,
                    "base_sha": base_sha,
                    "infra_error": False,
                    "stage2": {"no_default_features_rc": 0, "workspace_tests_check_rc": 0},
                    "affected_tests": [raw_text, meta],
                }
                p = os.path.join(tmp, fname)
                with open(p, "w", encoding="utf-8") as fh:
                    json.dump(doc, fh)
                return p

            def _run_e2e(report_path, reviewer_findings):
                captured_prompt = {}
                old_cwd = os.getcwd()
                try:
                    os.chdir(repo)

                    def _fake_launch(cmd, *_a, **_kw):
                        # cmd[2] is the prompt string passed to `agy -p <prompt>`
                        captured_prompt["text"] = cmd[2]
                        so_ret = {
                            "verdict": "PASS_WITH_ISSUES",
                            "summary": "pre-existing finding only",
                            "blocking_findings": copy.deepcopy(reviewer_findings),
                            "claims_assessment": [],
                            "open_findings_status": [],
                            "report_markdown": "## Report\n",
                        }
                        return "PASS_WITH_ISSUES", so_ret, "conv-proc01", "gemini-pro-next"

                    with mock.patch.object(sys, "argv", [
                            "run_review.py", "--in-place", "--no-auto-audit",
                            "--base", base_sha, "--external-test-report", report_path,
                         ]), \
                         mock.patch.dict(os.environ, {
                             "EVOMU_REVIEW_NO_CARRY": "1",
                             "EVOMU_HOURLY_CI_STATE_PATH": red_path,
                         }), \
                         mock.patch.object(run_review, "run_parity", return_value=({"percent_closed": 99.0, "closed_rows": 10, "total_rows": 10, "complete": False}, "# Parity\n")), \
                         mock.patch.object(run_review, "launch_reviewer", side_effect=_fake_launch), \
                         mock.patch.object(run_review, "run_compile_precheck", side_effect=AssertionError("no local cargo")), \
                         mock.patch.object(run_review, "TestRun", side_effect=AssertionError("no local TestRun")), \
                         mock.patch.object(rl, "archive_review"):
                        rc = run_review.main()
                finally:
                    os.chdir(old_cwd)
                st = rl.load_state(repo)["reviews"][-1]
                return rc, st, captured_prompt.get("text", "")

            # 3a. Sole failure is subtracted #1668 + pre_existing P1 citing #1668 -> PASS_WITH_ISSUES (exit 1) & prompt notice!
            rep_sub = _write_ext_report("ext_sub.json", [sub_full])
            rc_a, st_a, prompt_a = _run_e2e(rep_sub, [p1_pre_subtracted])
            self.assertEqual(rc_a, run_review.EXIT["PASS_WITH_ISSUES"], st_a)
            self.assertEqual(st_a["verdict"], "PASS_WITH_ISSUES")
            self.assertIn("KNOWN-RED-MAIN SUBTRACTION ACTIVE (#1668)", prompt_a)
            tsum_a = json.loads(st_a["test_summary"])
            self.assertTrue(tsum_a.get("red_main_subtracted"))
            self.assertEqual(tsum_a.get("new_failures"), [])

            # 3b. Sole failure is subtracted #1668, but reviewer cites UN-subtracted test -> FAIL (exit 2)!
            rc_b, st_b, _ = _run_e2e(rep_sub, [p1_pre_other])
            self.assertEqual(rc_b, run_review.EXIT["FAIL"], st_b)
            self.assertEqual(st_b["verdict"], "FAIL")

            # 3c. Sole failure is subtracted #1668, but reviewer marks existing_test_regression -> FAIL (exit 2)!
            rc_c, st_c, _ = _run_e2e(rep_sub, [dict(p1_pre_subtracted, scope="existing_test_regression")])
            self.assertEqual(rc_c, run_review.EXIT["FAIL"], st_c)
            self.assertEqual(st_c["verdict"], "FAIL")

            # 3d. External report has an extra non-red-main failure -> FAIL (exit 2) and NO subtraction prompt notice!
            rep_new = _write_ext_report("ext_new.json", [sub_full, "services::foo::test_brand_new_failure"])
            rc_d, st_d, prompt_d = _run_e2e(rep_new, [p1_pre_subtracted])
            self.assertEqual(rc_d, run_review.EXIT["FAIL"], st_d)
            self.assertEqual(st_d["verdict"], "FAIL")
            self.assertNotIn("KNOWN-RED-MAIN SUBTRACTION ACTIVE", prompt_d)

            # 4. code_review_verdict respects mechanically subtracted red-main record on a test-downgraded FAIL
            #    while rejecting records without red_main_subtracted=True.
            rdir_sub = os.path.join(tmp, "rev_sub")
            os.makedirs(rdir_sub)
            with open(os.path.join(rdir_sub, "result.json"), "w", encoding="utf-8") as fh:
                json.dump({
                    "meta": {"test_summary": json.dumps({
                        "red_main_subtracted": True,
                        "preexisting_red_main_tests": [sub_full],
                        "new_failures": [],
                    })},
                    "structured": _so(p1_pre_subtracted),
                }, fh)
            self.assertEqual(
                run_review.code_review_verdict({"verdict": "FAIL", "report": os.path.join(rdir_sub, "report.md")}),
                "PASS_WITH_ISSUES",
            )
            rdir_nosub = os.path.join(tmp, "rev_nosub")
            os.makedirs(rdir_nosub)
            with open(os.path.join(rdir_nosub, "result.json"), "w", encoding="utf-8") as fh:
                json.dump({
                    "meta": {"test_summary": json.dumps({"red_main_subtracted": False})},
                    "structured": _so(p1_pre_subtracted),
                }, fh)
            self.assertIsNone(
                run_review.code_review_verdict({"verdict": "FAIL", "report": os.path.join(rdir_nosub, "report.md")})
            )

    def test_sentinel_canary_zero_match_guard_local_sharded_and_external(self):
        """Any drifted/0-match or ignored always-on SENTINEL_*_CANARY_TESTS entry MUST produce a gate
        infrastructure error (exit 3 / infra_error, NOT PASS and NOT FAIL) across local coalesced,
        sharded (--list + --exact), full-workspace, known-red-main-subtracted, and --external-test-report paths."""
        import review_lib as rl  # noqa: E402

        it_canary = run_review.SENTINEL_IT_CANARY_TESTS[0]
        lib_canary = run_review.SENTINEL_LIB_CANARY_TESTS[0]
        all_canaries = list(run_review.SENTINEL_IT_CANARY_TESTS) + list(run_review.SENTINEL_LIB_CANARY_TESTS)

        with tempfile.TemporaryDirectory() as tmp:
            sdir = os.path.join(tmp, ".evomu-reviews")
            ctx = os.path.join(sdir, "ctx")
            os.makedirs(ctx)

            derived_cmds = [
                ["cargo", "test", "-j", "4", "-p", "eve-server", "--test", "it", "rpc_client_contracts"],
                ["cargo", "test", "-j", "4", "-p", "eve-server", "--test", "it", it_canary],
                ["cargo", "test", "-j", "4", "-p", "eve-server", "--lib", "macho_listener"],
                ["cargo", "test", "-j", "4", "-p", "eve-server", "--lib", lib_canary],
            ]

            def _run_local(sh_fn, cmds=derived_cmds, full_workspace=False):
                with mock.patch.object(run_review, "derive_affected_test_commands", return_value=cmds), \
                     mock.patch.object(run_review, "_acquire_cargo_test_slot", return_value=None), \
                     mock.patch.object(run_review, "_release_cargo_test_slot"), \
                     mock.patch.object(run_review, "sh", side_effect=sh_fn):
                    return run_review.run_tests(
                        tmp, sdir, 60, base="HEAD", full_workspace=full_workspace, compile_prechecked=True
                    )

            # 1. Local coalesced run: IT canary matches 0 tests (path drift) -> infra_error + ERROR (exit 3), NOT PASS/FAIL
            def fake_sh_drifted_it(cmd, cwd, env=None, timeout=None):
                if "--list" in cmd:
                    if "--test" in cmd:
                        return 0, "rpc_client_contracts::t1: test\n\n1 test, 0 benchmarks\n"
                    return 0, "macho_listener::t1: test\n%s: test\n\n2 tests, 0 benchmarks\n" % lib_canary
                if "--test" in cmd:
                    return 0, "test rpc_client_contracts::t1 ... ok\ntest result: ok. 1 passed; 0 failed; 0 ignored;\n"
                return 0, (
                    "test macho_listener::t1 ... ok\n"
                    "test %s ... ok\n"
                    "test result: ok. 2 passed; 0 failed; 0 ignored;\n" % lib_canary
                )

            txt1, tm1 = _run_local(fake_sh_drifted_it)
            self.assertTrue(tm1["infra_error"])
            self.assertEqual(tm1["missing_canaries"], [it_canary])
            self.assertIn(it_canary, tm1["infra_error_detail"])
            self.assertIn("GATE INFRA ERROR", txt1)
            so1 = {"verdict": "PASS", "summary": "ok", "blocking_findings": [], "report_markdown": "body"}
            v1, _, _ = run_review._evaluate_post_review_test_gate(
                tmp, "HEAD", "HEAD", ctx, txt1, tm1, "PASS", so1, state_path=""
            )
            self.assertEqual(v1, "ERROR")
            self.assertEqual(run_review.EXIT.get(v1, 3), 3)
            self.assertEqual(so1["blocking_findings"], [])
            self.assertIn("Orchestrator Test Infrastructure Error", so1["report_markdown"])

            # 2. Local coalesced run: lib canary is `#[ignore]`d -> NOT counted as executed -> ERROR (exit 3)
            def fake_sh_ignored_lib(cmd, cwd, env=None, timeout=None):
                if "--list" in cmd:
                    if "--test" in cmd:
                        return 0, "%s: test\n\n1 test, 0 benchmarks\n" % it_canary
                    return 0, "%s: test\n\n1 test, 0 benchmarks\n" % lib_canary
                if "--test" in cmd:
                    return 0, "test %s ... ok\ntest result: ok. 1 passed; 0 failed; 0 ignored;\n" % it_canary
                return 0, (
                    "test macho_listener::t1 ... ok\n"
                    "test %s ... ignored\n"
                    "test result: ok. 1 passed; 0 failed; 1 ignored;\n" % lib_canary
                )

            txt2, tm2 = _run_local(fake_sh_ignored_lib)
            self.assertTrue(tm2["infra_error"])
            self.assertEqual(tm2["missing_canaries"], [lib_canary])
            so2 = {"verdict": "PASS", "summary": "ok", "blocking_findings": [], "report_markdown": "body"}
            v2, _, _ = run_review._evaluate_post_review_test_gate(
                tmp, "HEAD", "HEAD", ctx, txt2, tm2, "PASS", so2, state_path=""
            )
            self.assertEqual(v2, "ERROR")
            self.assertEqual(run_review.EXIT.get(v2, 3), 3)

            # 3. Local sharded (--list + --exact) run: canary missing from --list -> ERROR (exit 3)
            shard_names = ["rpc_client_contracts::t_%03d" % i for i in range(run_review.EVE_SERVER_IT_SHARD_SIZE + 5)]

            def fake_sh_sharded_drift(cmd, cwd, env=None, timeout=None):
                if "--list" in cmd:
                    if "--test" in cmd:
                        return 0, "\n".join("%s: test" % n for n in shard_names) + "\n\n%d tests, 0 benchmarks\n" % len(shard_names)
                    return 0, "%s: test\n\n1 test, 0 benchmarks\n" % lib_canary
                if "--exact" in cmd:
                    chunk = cmd[cmd.index("--exact") + 1:]
                    lines = ["test %s ... ok" % n for n in chunk]
                    lines.append("test result: ok. %d passed; 0 failed; 0 ignored;" % len(chunk))
                    return 0, "\n".join(lines) + "\n"
                return 0, "test %s ... ok\ntest result: ok. 1 passed; 0 failed; 0 ignored;\n" % lib_canary

            txt3, tm3 = _run_local(fake_sh_sharded_drift)
            self.assertTrue(tm3["infra_error"])
            self.assertEqual(tm3["missing_canaries"], [it_canary])

            # 4. Local run where all canaries execute: `ok` -> PASS, and a failing canary -> FAIL (NOT masked as infra_error)
            def fake_sh_all_ok(cmd, cwd, env=None, timeout=None):
                if "--list" in cmd:
                    if "--test" in cmd:
                        return 0, "%s: test\n\n1 test, 0 benchmarks\n" % it_canary
                    return 0, "%s: test\n\n1 test, 0 benchmarks\n" % lib_canary
                if "--test" in cmd:
                    return 0, "test %s ... ok\ntest result: ok. 1 passed; 0 failed; 0 ignored;\n" % it_canary
                return 0, "test %s ... ok\ntest result: ok. 1 passed; 0 failed; 0 ignored;\n" % lib_canary

            txt4, tm4 = _run_local(fake_sh_all_ok)
            self.assertFalse(tm4["infra_error"])
            self.assertEqual(tm4["missing_canaries"], [])
            so4 = {"verdict": "PASS", "summary": "ok", "blocking_findings": [], "report_markdown": "body"}
            v4, _, _ = run_review._evaluate_post_review_test_gate(
                tmp, "HEAD", "HEAD", ctx, txt4, tm4, "PASS", so4, state_path=""
            )
            self.assertEqual(v4, "PASS")

            def fake_sh_canary_failed(cmd, cwd, env=None, timeout=None):
                if "--list" in cmd:
                    if "--test" in cmd:
                        return 0, "%s: test\n\n1 test, 0 benchmarks\n" % it_canary
                    return 0, "%s: test\n\n1 test, 0 benchmarks\n" % lib_canary
                if "--test" in cmd:
                    return 101, "test %s ... FAILED\ntest result: FAILED. 0 passed; 1 failed; 0 ignored;\n" % it_canary
                return 0, "test %s ... ok\ntest result: ok. 1 passed; 0 failed; 0 ignored;\n" % lib_canary

            txt5, tm5 = _run_local(fake_sh_canary_failed)
            self.assertFalse(tm5["infra_error"])
            self.assertEqual(tm5["missing_canaries"], [])
            so5 = {"verdict": "PASS", "summary": "ok", "blocking_findings": [], "report_markdown": "body"}
            v5, _, _ = run_review._evaluate_post_review_test_gate(
                tmp, "HEAD", "HEAD", ctx, txt5, tm5, "PASS", so5, state_path=""
            )
            self.assertEqual(v5, "FAIL")

            # 5. Local full_workspace=True run with a missing canary -> infra_error (ERROR, exit 3)
            def fake_sh_full_missing(cmd, cwd, env=None, timeout=None):
                present = [c for c in all_canaries if c != lib_canary]
                lines = ["test %s ... ok" % c for c in present]
                lines.append("test result: ok. %d passed; 0 failed; 0 ignored;" % len(present))
                return 0, "\n".join(lines) + "\n"

            _, tm_full = _run_local(fake_sh_full_missing, full_workspace=True)
            self.assertTrue(tm_full["infra_error"])
            self.assertEqual(tm_full["missing_canaries"], [lib_canary])

            # 6. Known-red-main subtraction MUST NOT turn a 0-match canary into PASS -> ERROR (exit 3)
            repo = os.path.join(tmp, "repo")
            os.makedirs(repo)
            subprocess.run(["git", "init", "-b", "main"], cwd=repo, check=True, capture_output=True)
            subprocess.run(["git", "config", "user.email", "test@evomu.local"], cwd=repo, check=True, capture_output=True)
            subprocess.run(["git", "config", "user.name", "Test"], cwd=repo, check=True, capture_output=True)
            _write(os.path.join(repo, "crates/eve-server/src/services/demo.rs"), "pub fn f() -> i32 { 1 }\n")
            subprocess.run(["git", "add", "."], cwd=repo, check=True, capture_output=True)
            subprocess.run(["git", "commit", "-m", "base"], cwd=repo, check=True, capture_output=True)
            base_sha = subprocess.run(["git", "rev-parse", "HEAD"], cwd=repo, check=True, capture_output=True, text=True).stdout.strip()
            subprocess.run(["git", "update-ref", "refs/remotes/origin/main", base_sha], cwd=repo, check=True, capture_output=True)
            subprocess.run(["git", "checkout", "-b", "feat/canary-guard", base_sha], cwd=repo, check=True, capture_output=True)
            _write(os.path.join(repo, "crates/eve-server/src/services/demo.rs"), "pub fn f() -> i32 { 2 }\n")
            subprocess.run(["git", "add", "."], cwd=repo, check=True, capture_output=True)
            subprocess.run(["git", "commit", "-m", "feat: touch demo"], cwd=repo, check=True, capture_output=True)
            head_sha = subprocess.run(["git", "rev-parse", "HEAD"], cwd=repo, check=True, capture_output=True, text=True).stdout.strip()

            red_path = os.path.join(tmp, "hourly_test_suite_state.json")
            _write(
                red_path,
                json.dumps({
                    "status": "FAIL",
                    "main_sha": base_sha,
                    "p0_issue": {"number": 1668},
                    "failed_tests": ["services::known_red::test_one"],
                }),
            )

            def fake_sh_red_plus_drift(cmd, cwd, env=None, timeout=None):
                if "--list" in cmd:
                    if "--test" in cmd:
                        return 0, "services::known_red::test_one: test\n\n1 test, 0 benchmarks\n"
                    return 0, "%s: test\n\n1 test, 0 benchmarks\n" % lib_canary
                if "--test" in cmd:
                    return 101, "test services::known_red::test_one ... FAILED\ntest result: FAILED. 0 passed; 1 failed; 0 ignored;\n"
                return 0, "test %s ... ok\ntest result: ok. 1 passed; 0 failed; 0 ignored;\n" % lib_canary

            txt6, tm6 = _run_local(fake_sh_red_plus_drift)
            self.assertEqual(tm6["missing_canaries"], [it_canary])
            so6 = {"verdict": "PASS", "summary": "ok", "blocking_findings": [], "report_markdown": "body"}
            v6, _, tm6_eval = run_review._evaluate_post_review_test_gate(
                repo, base_sha, head_sha, ctx, txt6, tm6, "PASS", so6, state_path=red_path
            )
            self.assertEqual(v6, "ERROR")
            self.assertTrue(tm6_eval["infra_error"])
            self.assertEqual(run_review.EXIT.get(v6, 3), 3)
            self.assertEqual(so6["blocking_findings"], [])

            # 7. External Stage 3 report (--external-test-report): direct validator AND end-to-end main()
            def _write_ext(fname, test_lines, passed, failed=0, extra_meta=None, cmd_prefix="", top_infra_error=False):
                raw = (
                    cmd_prefix
                    + "".join(test_lines)
                    + ("test result: %s. %d passed; %d failed; 0 ignored; 0 measured\n" % ("FAILED" if failed else "ok", passed, failed))
                )
                meta = {
                    "exit": 101 if failed else 0,
                    "santa_blocks": 0,
                    "passed": passed,
                    "failed": failed,
                    "killed": False,
                    "scoped": True,
                    "compile_error": False,
                    "infra_error": False,
                    "non_test_failure": False,
                }
                if extra_meta:
                    meta.update(extra_meta)
                p = os.path.join(tmp, fname)
                _write(
                    p,
                    json.dumps({
                        "host": "Linux build host",
                        "branch": "feat/canary-guard",
                        "expected_sha": head_sha,
                        "verified_sha": head_sha,
                        "base_sha": base_sha,
                        "infra_error": top_infra_error,
                        "stage2": {"no_default_features_rc": 0, "workspace_tests_check_rc": 0},
                        "affected_tests": [raw, meta],
                    }),
                )
                return p

            # 7a. Direct 3-arg validation detects missing IT/lib canary from `$ cargo test -p eve-server ...` headers
            ext_it_missing = _write_ext(
                "ext_it_missing.json",
                ["test %s ... ok\n" % c for c in run_review.SENTINEL_IT_CANARY_TESTS[1:]],
                passed=len(run_review.SENTINEL_IT_CANARY_TESTS) - 1,
                cmd_prefix="$ cargo test -j 4 -p eve-server --test it -- rpc_client_contracts\n",
            )
            with self.assertRaises(ValueError) as cm_it:
                run_review._load_and_validate_external_test_report(ext_it_missing, head_sha, base_sha)
            self.assertIn(it_canary, str(cm_it.exception))
            self.assertIn("merge origin/main and re-run Stage 3", str(cm_it.exception))

            ext_lib_ignored = _write_ext(
                "ext_lib_ignored.json",
                ["test %s ... ignored\n" % lib_canary]
                + ["test %s ... ok\n" % c for c in run_review.SENTINEL_LIB_CANARY_TESTS[1:]],
                passed=len(run_review.SENTINEL_LIB_CANARY_TESTS) - 1,
                cmd_prefix="$ cargo test -j 4 -p eve-server --lib -- macho_listener\n",
            )
            with self.assertRaises(ValueError) as cm_lib:
                run_review._load_and_validate_external_test_report(ext_lib_ignored, head_sha, base_sha)
            self.assertIn(lib_canary, str(cm_lib.exception))
            self.assertIn("merge origin/main and re-run Stage 3", str(cm_lib.exception))

            for tag, top_ie, meta_ie in (
                ("meta-only", False, False),
                ("meta-infra-error", False, True),
                ("top-and-meta-infra-error", True, True),
            ):
                ext_meta_missing = _write_ext(
                    "ext_meta_missing_%s.json" % tag,
                    ["test %s ... ok\n" % c for c in all_canaries],
                    passed=len(all_canaries),
                    extra_meta={"infra_error": meta_ie, "missing_canaries": [it_canary]},
                    top_infra_error=top_ie,
                )
                with self.assertRaises(ValueError, msg="Expected missing_canaries error for %s" % tag) as cm_meta:
                    run_review._load_and_validate_external_test_report(ext_meta_missing, head_sha, base_sha)
                self.assertIn(it_canary, str(cm_meta.exception))
                self.assertIn("merge origin/main and re-run Stage 3", str(cm_meta.exception))

            # 7b. End-to-end main() on Rust diff with 1 missing canary -> exit 3 BEFORE LLM, 0 reviews recorded
            ext_e2e_missing = _write_ext(
                "ext_e2e_missing.json",
                ["test %s ... ok\n" % c for c in all_canaries if c != lib_canary],
                passed=len(all_canaries) - 1,
            )
            llm_calls = []

            def _fake_launch(*_a, **_kw):
                llm_calls.append(1)
                so = {
                    "verdict": "PASS",
                    "summary": "ok",
                    "blocking_findings": [],
                    "claims_assessment": [],
                    "open_findings_status": [],
                    "report_markdown": "# OK\n",
                }
                return "PASS", so, "conv-canary", "gemini-pro-next"

            def _fake_parity(_r, _sd, ctx_dir, assume_tests_pass=False, out_name="parity.json", md_name="parity.md"):
                pdoc = {"summary": {"percent_closed": 99.0, "closed_rows": 10, "total_rows": 10, "complete": False}, "rows": {}}
                _write(os.path.join(ctx_dir, out_name), json.dumps(pdoc))
                _write(os.path.join(ctx_dir, md_name), "# Parity\n")
                return pdoc["summary"], "# Parity\n"

            old_cwd = os.getcwd()
            try:
                os.chdir(repo)
                with mock.patch.object(sys, "argv", [
                        "run_review.py", "--in-place", "--no-auto-audit",
                        "--base", base_sha, "--external-test-report", ext_e2e_missing,
                     ]), \
                     mock.patch.dict(os.environ, {"EVOMU_REVIEW_NO_CARRY": "1"}), \
                     mock.patch.object(run_review, "run_parity", side_effect=_fake_parity), \
                     mock.patch.object(run_review, "launch_reviewer", side_effect=_fake_launch), \
                     mock.patch.object(run_review, "run_compile_precheck", side_effect=AssertionError("no local cargo")), \
                     mock.patch.object(run_review, "TestRun", side_effect=AssertionError("no local TestRun")), \
                     mock.patch.object(rl, "archive_review"):
                    rc_ext_miss = run_review.main()
            finally:
                os.chdir(old_cwd)
            self.assertEqual(rc_ext_miss, 3)
            self.assertEqual(llm_calls, [])
            self.assertEqual(rl.load_state(repo).get("reviews", []), [])

            # 7c. End-to-end main() on Rust diff where a canary executes and FAILS -> FAIL (exit 2), NOT masked as exit 3
            ext_e2e_canary_fail = _write_ext(
                "ext_e2e_canary_fail.json",
                ["test %s ... FAILED\n" % lib_canary]
                + ["test %s ... ok\n" % c for c in all_canaries if c != lib_canary],
                passed=len(all_canaries) - 1,
                failed=1,
            )
            old_cwd = os.getcwd()
            try:
                os.chdir(repo)
                with mock.patch.object(sys, "argv", [
                        "run_review.py", "--in-place", "--no-auto-audit",
                        "--base", base_sha, "--external-test-report", ext_e2e_canary_fail,
                     ]), \
                     mock.patch.dict(os.environ, {"EVOMU_REVIEW_NO_CARRY": "1"}), \
                     mock.patch.object(run_review, "run_parity", side_effect=_fake_parity), \
                     mock.patch.object(run_review, "launch_reviewer", side_effect=_fake_launch), \
                     mock.patch.object(run_review, "run_compile_precheck", side_effect=AssertionError("no local cargo")), \
                     mock.patch.object(run_review, "TestRun", side_effect=AssertionError("no local TestRun")), \
                     mock.patch.object(rl, "archive_review"):
                    rc_ext_fail = run_review.main()
            finally:
                os.chdir(old_cwd)
            self.assertEqual(rc_ext_fail, run_review.EXIT["FAIL"])
            self.assertEqual(rl.load_state(repo)["reviews"][-1]["verdict"], "FAIL")

            # 8. Shared predicate agreement (`_sentinel_canaries_required_for_paths`) between
            #    `derive_affected_test_commands` and `main()` (`--external-test-report`) across 3 required
            #    diff categories (.rs under crates/, non-.rs under crates/, Cargo.lock-only) plus
            #    `client-bridge/`-only and non-Rust fallback diffs with realistic `eve-server` banners.
            for case_label, rel_path, content, expect_canaries, extra_prefix in (
                ("crates-rs", "crates/eve-server/src/services/demo_pred.rs", "pub fn g() -> i32 { 7 }\n", True, ""),
                ("crates-non-rs-json", "crates/eve-testkit/ratchets/layer_ratchet.json", "{}\n", True, ""),
                ("crates-non-rs-md", "crates/README.md", "# Crates\n", True, ""),
                ("cargo-lock-only", "Cargo.lock", "# lock v2\n", True, ""),
                (
                    "client-bridge-only",
                    "client-bridge/evomu_bridge.py",
                    "# bridge update\n",
                    False,
                    "$ cargo test -j 4 -p eve-server --test it rpc_dispatch_and_client_harness_e2e\n"
                    "     Running tests/it/main.rs (target/debug/deps/it-abc123)\n",
                ),
                (
                    "non-rust-docs",
                    "docs/notes_only.md",
                    "# Notes\n",
                    False,
                    "$ cargo test -j 4 -p eve-server --lib config::tests\n"
                    "     Running unittests src/lib.rs (target/debug/deps/eve_server-abc123)\n",
                ),
            ):
                branch_name = "feat/pred-%s" % case_label
                subprocess.run(["git", "checkout", "-q", "-B", branch_name, base_sha], cwd=repo, check=True)
                _write(os.path.join(repo, rel_path), content)
                subprocess.run(["git", "add", rel_path], cwd=repo, check=True, capture_output=True)
                subprocess.run(["git", "commit", "-q", "-m", "test: %s" % case_label], cwd=repo, check=True)
                case_head = subprocess.run(
                    ["git", "rev-parse", "HEAD"], cwd=repo, check=True, capture_output=True, text=True
                ).stdout.strip()

                self.assertEqual(
                    run_review._sentinel_canaries_required_for_paths([rel_path]),
                    expect_canaries,
                    "Shared predicate mismatch for %s (%s)" % (case_label, rel_path),
                )
                derived = run_review.derive_affected_test_commands(repo, base_sha, "cargo", head=case_head)
                derived_expected = run_review._expected_sentinel_canaries_for_cmds(derived)
                self.assertEqual(
                    derived_expected,
                    all_canaries if expect_canaries else [],
                    "derive_affected_test_commands canary expectation mismatch for %s" % case_label,
                )

                # Build an external report with 1 missing canary (or realistic non-sentinel output
                # for `client-bridge/` and non-Rust fallback diffs) and verify `main()` agrees
                # identically with `derive_affected_test_commands`.
                def _write_case_ext(fname, lines, passed_n, prefix=""):
                    p = os.path.join(tmp, fname)
                    _write(
                        p,
                        json.dumps({
                            "host": "Linux build host",
                            "branch": branch_name,
                            "expected_sha": case_head,
                            "verified_sha": case_head,
                            "base_sha": base_sha,
                            "infra_error": False,
                            "stage2": {"no_default_features_rc": 0, "workspace_tests_check_rc": 0},
                            "affected_tests": [
                                prefix
                                + "".join(lines)
                                + ("test result: ok. %d passed; 0 failed; 0 ignored; 0 measured\n" % passed_n),
                                {
                                    "exit": 0,
                                    "santa_blocks": 0,
                                    "passed": passed_n,
                                    "failed": 0,
                                    "killed": False,
                                    "scoped": True,
                                    "compile_error": False,
                                    "infra_error": False,
                                    "non_test_failure": False,
                                },
                            ],
                        }),
                    )
                    return p

                rep_missing = _write_case_ext(
                    "ext_%s_missing.json" % case_label,
                    (
                        ["test %s ... ok\n" % c for c in all_canaries if c != lib_canary]
                        if expect_canaries
                        else ["test rpc_dispatch_and_client_harness_e2e::test_ok ... ok\n"]
                    ),
                    (len(all_canaries) - 1) if expect_canaries else 1,
                    prefix=extra_prefix,
                )
                rep_full = _write_case_ext(
                    "ext_%s_full.json" % case_label,
                    ["test %s ... ok\n" % c for c in all_canaries],
                    len(all_canaries),
                    prefix=extra_prefix,
                )
                for rep_p, want_rc in (
                    (rep_missing, 3 if expect_canaries else 0),
                    (rep_full, 0),
                ):
                    old_cwd = os.getcwd()
                    try:
                        os.chdir(repo)
                        with mock.patch.object(sys, "argv", [
                                "run_review.py", "--in-place", "--no-auto-audit",
                                "--base", base_sha, "--external-test-report", rep_p,
                             ]), \
                             mock.patch.dict(os.environ, {"EVOMU_REVIEW_NO_CARRY": "1"}), \
                             mock.patch.object(run_review, "run_parity", side_effect=_fake_parity), \
                             mock.patch.object(run_review, "launch_reviewer", side_effect=_fake_launch), \
                             mock.patch.object(run_review, "run_compile_precheck", side_effect=AssertionError("no local cargo")), \
                             mock.patch.object(run_review, "TestRun", side_effect=AssertionError("no local TestRun")), \
                             mock.patch.object(rl, "archive_review"):
                            got_rc = run_review.main()
                    finally:
                        os.chdir(old_cwd)
                    self.assertEqual(
                        got_rc,
                        want_rc,
                        "main() --external-test-report exit mismatch for %s (%s)" % (case_label, os.path.basename(rep_p)),
                    )


if __name__ == "__main__":
    unittest.main()
