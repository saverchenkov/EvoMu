#!/usr/bin/python3
"""Unit tests for dual-path server IT resolution (`crates/eve-server-it` vs `crates/eve-server/tests/it`)."""
import json
import os
import subprocess
import sys
import tempfile
import unittest

SCRIPTS_DIR = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", "scripts"))
if SCRIPTS_DIR not in sys.path:
    sys.path.insert(0, SCRIPTS_DIR)

import preflight  # noqa: E402
import ratchet_checks as rc  # noqa: E402
import review_lib as rl  # noqa: E402
import run_review as rr  # noqa: E402
import tighten_ratchets as tr  # noqa: E402


def _write(path, content):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8") as fh:
        fh.write(content)


def _write_json(path, obj):
    _write(path, json.dumps(obj, indent=2, sort_keys=True) + "\n")


def _git(cwd, *args):
    proc = subprocess.run(["git", *args], cwd=cwd, capture_output=True, text=True)
    if proc.returncode != 0:
        raise AssertionError("git %s failed (%d): %s\n%s" % (args, proc.returncode, proc.stdout, proc.stderr))
    return proc.stdout.strip()


def _init_git_repo(root):
    _git(root, "init")
    _git(root, "config", "user.email", "tester@example.com")
    _git(root, "config", "user.name", "Tester")
    _git(root, "checkout", "-b", "main")


_SAMPLE_IT_RS = """use eve_server::router;

#[test]
fn sample_it_behavior() {
    let sess = SessionState { char_id: 1 };
    let _res = ctx.dispatch_rpc("account", "GetCashBalance", None);
    let _x = normalize_macho_response(sess);
}
"""


class DualPathServerItTests(unittest.TestCase):
    def test_resolve_server_it_layout_auto_detection_and_fail_loud(self):
        with tempfile.TemporaryDirectory() as tmp:
            # Missing both IT directories must fail loudly by default (zero silent skip).
            with self.assertRaises(FileNotFoundError):
                rl.resolve_server_it_layout(tmp)

            # A partial workspace expecting IT must also fail loudly even when require_exists=False
            # if require_if_workspace=True is passed.
            _write(os.path.join(tmp, "crates/eve-server/Cargo.toml"), '[package]\nname = "eve-server"\n')
            with self.assertRaises(FileNotFoundError):
                rl.resolve_server_it_layout(tmp, require_exists=False, require_if_workspace=True)

            # Legacy layout fallback when `crates/eve-server-it/Cargo.toml` is absent.
            legacy_it = os.path.join(tmp, "crates/eve-server/tests/it")
            os.makedirs(legacy_it, exist_ok=True)
            res_legacy = rl.resolve_server_it_layout(tmp)
            self.assertFalse(res_legacy["extracted"])
            self.assertEqual(res_legacy["package"], "eve-server")
            self.assertEqual(res_legacy["it_rel"], "crates/eve-server/tests/it")
            self.assertEqual(res_legacy["it_main_rel"], "crates/eve-server/tests/it/main.rs")
            self.assertTrue(res_legacy["exists"])

            # `crates/eve-server-it/Cargo.toml` present without `crates/eve-server-it/tests/it`
            # MUST fail loudly rather than falling back to legacy.
            _write(os.path.join(tmp, "crates/eve-server-it/Cargo.toml"), '[package]\nname = "eve-server-it"\n')
            with self.assertRaises(FileNotFoundError):
                rl.resolve_server_it_layout(tmp, require_exists=False, require_if_workspace=False)

            # Complete extracted layout switches package and IT dir cleanly.
            os.makedirs(os.path.join(tmp, "crates/eve-server-it/tests/it"), exist_ok=True)
            res_ext = rl.resolve_server_it_layout(tmp)
            self.assertTrue(res_ext["extracted"])
            self.assertEqual(res_ext["package"], "eve-server-it")
            self.assertEqual(res_ext["it_rel"], "crates/eve-server-it/tests/it")
            self.assertEqual(res_ext["it_main_rel"], "crates/eve-server-it/tests/it/main.rs")
            self.assertTrue(res_ext["exists"])

    def _populate_minimal_ratchet_repo(self, root, extracted):
        _write(os.path.join(root, "crates/eve-server/Cargo.toml"), '[package]\nname = "eve-server"\n')
        _write(os.path.join(root, "crates/eve-server/src/lib.rs"), "pub fn ok() {}\n")
        it_rel = "crates/eve-server-it/tests/it" if extracted else "crates/eve-server/tests/it"
        if extracted:
            _write(os.path.join(root, "crates/eve-server-it/Cargo.toml"), '[package]\nname = "eve-server-it"\n')
        _write(os.path.join(root, it_rel, "main.rs"), "mod alpha;\nmod nested;\n")
        _write(os.path.join(root, it_rel, "alpha.rs"), _SAMPLE_IT_RS)
        _write(os.path.join(root, it_rel, "nested", "beta.rs"), _SAMPLE_IT_RS)
        return it_rel

    def test_ratchet_scanners_and_tightener_match_across_legacy_and_extracted_layouts(self):
        with tempfile.TemporaryDirectory() as tmp_leg, tempfile.TemporaryDirectory() as tmp_ext:
            self._populate_minimal_ratchet_repo(tmp_leg, extracted=False)
            self._populate_minimal_ratchet_repo(tmp_ext, extracted=True)

            leg_counts = tr.collect_all_counts(tmp_leg, require_it_dir=True)
            ext_counts = tr.collect_all_counts(tmp_ext, require_it_dir=True)

            # Bare `<rel>` keys in `it_dispatch_rpc_files` must be identical across layouts.
            self.assertEqual(
                leg_counts["client_compat"]["it_dispatch_rpc_files"],
                ["alpha.rs", "nested/beta.rs"],
            )
            self.assertEqual(
                ext_counts["client_compat"]["it_dispatch_rpc_files"],
                leg_counts["client_compat"]["it_dispatch_rpc_files"],
            )

            # Repo-relative keys in `test_fixture` and `direct_layer_test_calls` swap only prefix.
            def _strip_it_prefix(d):
                out = {}
                for k, v in d.items():
                    for pfx in ("crates/eve-server-it/tests/it/", "crates/eve-server/tests/it/"):
                        if k.startswith(pfx):
                            out[k[len(pfx):]] = v
                            break
                    else:
                        out[k] = v
                return out

            self.assertEqual(
                _strip_it_prefix(ext_counts["test_fixture"]["hand_built_sessions"]),
                _strip_it_prefix(leg_counts["test_fixture"]["hand_built_sessions"]),
            )
            self.assertEqual(
                _strip_it_prefix(ext_counts["test_fixture"]["discarded_rpc_results"]),
                _strip_it_prefix(leg_counts["test_fixture"]["discarded_rpc_results"]),
            )
            self.assertEqual(
                _strip_it_prefix(ext_counts["client_compat"]["counters"]["direct_layer_test_calls"]),
                _strip_it_prefix(leg_counts["client_compat"]["counters"]["direct_layer_test_calls"]),
            )
            self.assertIn(
                "crates/eve-server-it/tests/it/alpha.rs",
                ext_counts["test_fixture"]["hand_built_sessions"],
            )

            # Seed extracted repo ratchets and verify `check_all_ratchets`, `migrate_v2`, and `tighten_ratchets`.
            _write_json(
                os.path.join(tmp_ext, rc.TEST_FIXTURE_REL),
                {
                    "version": 2,
                    "patterns": {
                        "hand_built_sessions": {
                            "zero_required": False,
                            "files": {
                                "crates/eve-server-it/tests/it/alpha.rs": 2,
                                "crates/eve-server-it/tests/it/nested/beta.rs": 1,
                            },
                        },
                        "discarded_rpc_results": {
                            "zero_required": False,
                            "files": {
                                "crates/eve-server-it/tests/it/alpha.rs": 1,
                                "crates/eve-server-it/tests/it/nested/beta.rs": 1,
                            },
                        },
                    },
                },
            )
            _write_json(
                os.path.join(tmp_ext, "crates/eve-testkit/ratchets/client_compat_ratchet.json"),
                {
                    "version": 2,
                    "counters": ext_counts["client_compat"]["counters"],
                    "known_rules": ext_counts["client_compat"]["known_rules"],
                    "allowed_service_caller_trace_files": ext_counts["client_compat"]["service_caller_trace_files"],
                    "allowed_it_dispatch_rpc_files": ["alpha.rs", "nested/beta.rs"],
                },
            )
            _write_json(
                os.path.join(tmp_ext, "crates/eve-testkit/ratchets/raw_dispatch_ratchet.json"),
                {"max_raw_dispatch_calls": 10, "max_files_with_raw_dispatch": 5},
            )
            self.assertEqual(rc.check_all_ratchets(tmp_ext), [])

            changed, slack, regs = tr.tighten_ratchets(tmp_ext, write=True, targets=("test_fixture", "client_compat"))
            self.assertEqual(regs, [])
            self.assertGreater(slack, 0)
            self.assertEqual(changed, [rc.TEST_FIXTURE_REL])
            self.assertEqual(rc.check_all_ratchets(tmp_ext), [])

            written_mig = tr.migrate_v2(tmp_ext, targets=("test_fixture",))
            self.assertEqual(written_mig, [rc.TEST_FIXTURE_REL])
            # Running migrate_v2 a second time is idempotent once metadata fields match.
            self.assertEqual(tr.migrate_v2(tmp_ext, targets=("test_fixture",)), [])
            # Removing the description forces `_build_test_fixture_v2` to emit extracted-path rule/description.
            _write_json(
                os.path.join(tmp_ext, rc.TEST_FIXTURE_REL),
                {"version": 2, "patterns": {}},
            )
            written_mig = tr.migrate_v2(tmp_ext, targets=("test_fixture",))
            self.assertEqual(written_mig, [rc.TEST_FIXTURE_REL])
            with open(os.path.join(tmp_ext, rc.TEST_FIXTURE_REL), encoding="utf-8") as fh:
                mig_doc = json.load(fh)
            self.assertIn("crates/eve-server-it/tests/it/", mig_doc["description"])
            self.assertIn("crates/eve-server-it/tests/it/", mig_doc["patterns"]["hand_built_sessions"]["rule"])

            # Removing an entry triggers a RATCHET_TEST_FIXTURE regression in extracted layout.
            _write(os.path.join(tmp_ext, "crates/eve-server-it/tests/it/gamma.rs"), _SAMPLE_IT_RS)
            viols = rc.check_all_ratchets(tmp_ext)
            self.assertTrue(any(v[0] == "RATCHET_TEST_FIXTURE" for v in viols), viols)

            # Empty repo with `dump-counts` / `require_it_dir=True` or missing IT dir must fail loudly.
            with tempfile.TemporaryDirectory() as tmp_empty:
                with self.assertRaises(FileNotFoundError):
                    tr.collect_all_counts(tmp_empty, require_it_dir=True)
                with self.assertRaises(FileNotFoundError):
                    rc.scan_test_fixture_per_file(tmp_empty)
                _write_json(os.path.join(tmp_empty, rc.TEST_FIXTURE_REL), {"version": 2, "patterns": {}})
                with self.assertRaises(FileNotFoundError):
                    rc.check_all_ratchets(tmp_empty)

    def test_preflight_lint_new_test_files_and_early_gate_dual_path(self):
        with tempfile.TemporaryDirectory() as tmp:
            _init_git_repo(tmp)
            _write(os.path.join(tmp, "crates/eve-server/Cargo.toml"), '[package]\nname = "eve-server"\n')
            _write(os.path.join(tmp, "crates/eve-server-it/Cargo.toml"), '[package]\nname = "eve-server-it"\n')
            _write(
                os.path.join(tmp, "crates/eve-server-it/tests/it/main.rs"),
                "mod alpha;\nmod rpc_client_contracts;\n",
            )
            _write(os.path.join(tmp, "crates/eve-server-it/tests/it/alpha.rs"), "#[test] fn t() { assert_eq!(1, 1); }\n")
            _write(
                os.path.join(tmp, "crates/eve-server-it/tests/it/rpc_client_contracts.rs"),
                "#[test] fn contract_ok() { assert_eq!(2, 2); }\n",
            )
            _git(tmp, "add", ".")
            _git(tmp, "commit", "-m", "base")

            # New file inside `crates/eve-server-it/tests/it/` is allowed; stray `crates/eve-server-it/tests/*.rs` is blocked.
            _write(os.path.join(tmp, "crates/eve-server-it/tests/it/good_mod.rs"), "#[test] fn g() {}\n")
            _write(os.path.join(tmp, "crates/eve-server-it/tests/stray_bin.rs"), "#[test] fn bad() {}\n")
            viols = preflight.lint_new_test_files(tmp, "HEAD")
            self.assertEqual(len(viols), 1)
            self.assertEqual(viols[0][0], "NEW_STANDALONE_TEST_BINARY")
            self.assertEqual(viols[0][2], "crates/eve-server-it/tests/stray_bin.rs")
            self.assertIn("crates/eve-server-it/tests/it/", viols[0][1])

            # Early gate step 2e checks `crates/eve-server-it/tests/it/rpc_client_contracts.rs`.
            os.remove(os.path.join(tmp, "crates/eve-server-it/tests/stray_bin.rs"))
            _, _, _, _, viols_ok = preflight.run_early_gate(tmp, "HEAD", {}, None, early_only=True)
            self.assertFalse(any(v[0] in ("MISSING_RPC_CONTRACT_SUITE", "UNREGISTERED_RPC_CONTRACT_SUITE") for v in viols_ok))

            _write(os.path.join(tmp, "crates/eve-server-it/tests/it/main.rs"), "mod alpha;\n")
            _, _, _, _, viols_unreg = preflight.run_early_gate(tmp, "HEAD", {}, None, early_only=True)
            unreg_viols = [v for v in viols_unreg if v[0] == "UNREGISTERED_RPC_CONTRACT_SUITE"]
            self.assertEqual(len(unreg_viols), 1)
            self.assertEqual(unreg_viols[0][2], "crates/eve-server-it/tests/it/main.rs")

            os.remove(os.path.join(tmp, "crates/eve-server-it/tests/it/rpc_client_contracts.rs"))
            _, _, _, _, viols_missing = preflight.run_early_gate(tmp, "HEAD", {}, None, early_only=True)
            missing_viols = [v for v in viols_missing if v[0] == "MISSING_RPC_CONTRACT_SUITE"]
            self.assertEqual(len(missing_viols), 1)
            self.assertEqual(missing_viols[0][2], "crates/eve-server-it/tests/it/rpc_client_contracts.rs")

        with tempfile.TemporaryDirectory() as tmp_missing:
            with self.assertRaises(FileNotFoundError):
                preflight.lint_new_test_files(tmp_missing, None)
            with self.assertRaises(FileNotFoundError):
                preflight.run_early_gate(tmp_missing, None, {}, None, early_only=True)

    def test_run_review_derive_affected_tests_for_extracted_and_legacy_layouts(self):
        with tempfile.TemporaryDirectory() as tmp:
            _init_git_repo(tmp)
            _write(os.path.join(tmp, "Cargo.toml"), '[workspace]\nmembers = ["crates/eve-server", "crates/eve-server-it"]\n')
            _write(os.path.join(tmp, "crates/eve-server/Cargo.toml"), '[package]\nname = "eve-server"\n')
            _write(os.path.join(tmp, "crates/eve-server/src/lib.rs"), "pub mod router;\n")
            _write(os.path.join(tmp, "crates/eve-server/src/router/mod.rs"), "pub mod dispatch;\n")
            _write(os.path.join(tmp, "crates/eve-server/src/router/dispatch.rs"), "pub fn route() {}\n")
            _write(os.path.join(tmp, "crates/eve-server-it/Cargo.toml"), '[package]\nname = "eve-server-it"\n')
            _write(os.path.join(tmp, "crates/eve-server-it/tests/it/main.rs"), "mod combat_ai;\nmod nested;\n")
            _write(
                os.path.join(tmp, "crates/eve-server-it/tests/it/combat_ai.rs"),
                'fn it_combat() { let _ = "DoHit"; }\n',
            )
            _write(os.path.join(tmp, "crates/eve-server-it/tests/it/nested/mod.rs"), "fn nested_case() {}\n")
            _write(os.path.join(tmp, "crates/eve-server-it/tests/it/abyssal_real_client_sync.rs"), "fn sync_test() {}\n")
            _git(tmp, "add", ".")
            _git(tmp, "commit", "-m", "base extracted")
            base = _git(tmp, "rev-parse", "HEAD")

            # 1. Modify an extracted IT module + nested `mod.rs`.
            _write(
                os.path.join(tmp, "crates/eve-server-it/tests/it/combat_ai.rs"),
                'fn it_combat() { let _ = "DoHit"; let _ = 1; }\n',
            )
            _write(os.path.join(tmp, "crates/eve-server-it/tests/it/nested/mod.rs"), "fn nested_case() { let _ = 1; }\n")
            _git(tmp, "add", ".")
            _git(tmp, "commit", "-m", "edit extracted it")
            cmds = rr.derive_affected_test_commands(tmp, base, "cargo")

            self.assertIn(["cargo", "test", "-j", str(rr._review_build_jobs()), "-p", "eve-server-it", "--test", "it", "combat_ai"], cmds)
            self.assertIn(["cargo", "test", "-j", str(rr._review_build_jobs()), "-p", "eve-server-it", "--test", "it", "nested"], cmds)
            for sflt in rr.SENTINEL_IT_FILTERS:
                self.assertIn(["cargo", "test", "-j", str(rr._review_build_jobs()), "-p", "eve-server-it", "--test", "it", sflt], cmds)
            for cflt in rr.SENTINEL_IT_CANARY_TESTS:
                self.assertIn(["cargo", "test", "-j", str(rr._review_build_jobs()), "-p", "eve-server-it", "--test", "it", cflt], cmds)
            self.assertIn(["cargo", "test", "-j", str(rr._review_build_jobs()), "-p", "eve-server", "--lib", rr.SENTINEL_LIB_FILTER], cmds)
            self.assertFalse(any("-p" in c and c[c.index("-p") + 1] == "eve-server-it" and "--lib" in c for c in cmds), cmds)

            # 2. Modify `abyssal_real_client_sync.rs`: runs standalone test target, NOT `--test it`.
            _git(tmp, "reset", "--hard", base)
            _write(
                os.path.join(tmp, "crates/eve-server-it/tests/it/abyssal_real_client_sync.rs"),
                "fn sync_test() { let _ = 2; }\n",
            )
            _git(tmp, "add", ".")
            _git(tmp, "commit", "-m", "edit abyssal sync")
            cmds_aby = rr.derive_affected_test_commands(tmp, base, "cargo")
            self.assertIn(
                ["cargo", "test", "-j", str(rr._review_build_jobs()), "-p", "eve-server-it", "--test", "abyssal_real_client_sync"],
                cmds_aby,
            )
            self.assertFalse(any("--test" in c and "it" in c and "abyssal_real_client_sync" in c for c in cmds_aby), cmds_aby)

            # 3. Modify `crates/eve-server-it/src/helper.rs` or `Cargo.toml`: triggers IT sentinels, never `--lib` on eve-server-it.
            _git(tmp, "reset", "--hard", base)
            _write(os.path.join(tmp, "crates/eve-server-it/src/lib.rs"), "pub fn shared_helper() {}\n")
            _git(tmp, "add", ".")
            _git(tmp, "commit", "-m", "edit eve-server-it src helper")
            cmds_src = rr.derive_affected_test_commands(tmp, base, "cargo")
            self.assertFalse(any("-p" in c and c[c.index("-p") + 1] == "eve-server-it" and "--lib" in c for c in cmds_src), cmds_src)
            self.assertIn(
                ["cargo", "test", "-j", str(rr._review_build_jobs()), "-p", "eve-server-it", "--test", "it", rr.SENTINEL_IT_FILTERS[0]],
                cmds_src,
            )

            # 4. Central `router/dispatch.rs` edit uses `-p eve-server-it --test it quasar_gateway`.
            _git(tmp, "reset", "--hard", base)
            _write(os.path.join(tmp, "crates/eve-server/src/router/dispatch.rs"), "pub fn route() { let _ = 1; }\n")
            _git(tmp, "add", ".")
            _git(tmp, "commit", "-m", "edit router dispatch")
            cmds_rtr = rr.derive_affected_test_commands(tmp, base, "cargo")
            self.assertIn(
                ["cargo", "test", "-j", str(rr._review_build_jobs()), "-p", "eve-server-it", "--test", "it", "quasar_gateway"],
                cmds_rtr,
            )
            self.assertIn(
                ["cargo", "test", "-j", str(rr._review_build_jobs()), "-p", "eve-server", "--lib", "router::binding"],
                cmds_rtr,
            )

        # Legacy layout: `crates/eve-server/tests/it/abyssal_real_client_sync.rs` -> `-p eve-server --test abyssal_real_client_sync`.
        with tempfile.TemporaryDirectory() as tmp_leg:
            _init_git_repo(tmp_leg)
            _write(os.path.join(tmp_leg, "crates/eve-server/Cargo.toml"), '[package]\nname = "eve-server"\n')
            _write(os.path.join(tmp_leg, "crates/eve-server/src/lib.rs"), "pub fn ok() {}\n")
            _write(os.path.join(tmp_leg, "crates/eve-server/tests/it/main.rs"), "mod alpha;\n")
            _write(os.path.join(tmp_leg, "crates/eve-server/tests/it/alpha.rs"), "fn t() {}\n")
            _write(os.path.join(tmp_leg, "crates/eve-server/tests/it/abyssal_real_client_sync.rs"), "fn s() {}\n")
            _git(tmp_leg, "add", ".")
            _git(tmp_leg, "commit", "-m", "base legacy")
            base_leg = _git(tmp_leg, "rev-parse", "HEAD")

            _write(os.path.join(tmp_leg, "crates/eve-server/tests/it/abyssal_real_client_sync.rs"), "fn s() { let _ = 1; }\n")
            _git(tmp_leg, "add", ".")
            _git(tmp_leg, "commit", "-m", "edit legacy abyssal")
            cmds_leg = rr.derive_affected_test_commands(tmp_leg, base_leg, "cargo")
            self.assertIn(
                ["cargo", "test", "-j", str(rr._review_build_jobs()), "-p", "eve-server", "--test", "abyssal_real_client_sync"],
                cmds_leg,
            )
            self.assertIn(
                ["cargo", "test", "-j", str(rr._review_build_jobs()), "-p", "eve-server", "--test", "it", rr.SENTINEL_IT_FILTERS[0]],
                cmds_leg,
            )

            # Removing IT dir in a real workspace must fail loudly inside reverse-dep / command derivation.
            os.rename(
                os.path.join(tmp_leg, "crates/eve-server/tests/it"),
                os.path.join(tmp_leg, "crates/eve-server/tests/it_moved_away"),
            )
            with self.assertRaises(FileNotFoundError):
                rr._load_or_build_reverse_dep_index(tmp_leg)
            with self.assertRaises(FileNotFoundError):
                rr.derive_affected_test_commands(tmp_leg, base_leg, "cargo")

    def test_run_review_canaries_external_report_and_sharding_dual_path(self):
        ext_cmds = [
            ["cargo", "test", "-p", "eve-server-it", "--test", "it", rr.SENTINEL_IT_CANARY_TESTS[0]],
            ["cargo", "test", "--package=eve-server-it", "--test=it", rr.SENTINEL_IT_CANARY_TESTS[1]],
            ["cargo", "test", "-p", "eve-server-it", "--lib", rr.SENTINEL_LIB_CANARY_TESTS[0]],
            ["cargo", "test", "-p", "eve-server", "--lib", rr.SENTINEL_LIB_CANARY_TESTS[0]],
        ]
        self.assertEqual(
            rr._expected_sentinel_canaries_for_cmds(ext_cmds),
            [
                rr.SENTINEL_IT_CANARY_TESTS[0],
                rr.SENTINEL_IT_CANARY_TESTS[1],
                rr.SENTINEL_LIB_CANARY_TESTS[0],
            ],
        )

        report_cmd = "Ran `cargo test -p eve-server-it --test it`: all green"
        self.assertEqual(rr._expected_sentinel_canaries_for_external_report(report_cmd), list(rr.SENTINEL_IT_CANARY_TESTS))
        report_banner = "Running crates/eve-server-it/tests/it/main.rs (target/debug/deps/it-123)"
        self.assertEqual(rr._expected_sentinel_canaries_for_external_report(report_banner), list(rr.SENTINEL_IT_CANARY_TESTS))

        parsed_it = rr._parse_eve_server_shard_cmd(["cargo", "test", "-j", "32", "-p", "eve-server-it", "--test", "it", "combat_ai"])
        self.assertIsNotNone(parsed_it)
        self.assertEqual(parsed_it[2], ["combat_ai"])
        self.assertEqual(parsed_it[3], rr.EVE_SERVER_IT_SHARD_SIZE)

        parsed_eq = rr._parse_eve_server_shard_cmd(["cargo", "test", "--package=eve-server-it", "--test=it"])
        self.assertIsNotNone(parsed_eq)
        self.assertEqual(parsed_eq[3], rr.EVE_SERVER_IT_SHARD_SIZE)

        self.assertIsNone(rr._parse_eve_server_shard_cmd(["cargo", "test", "-p", "eve-server-it", "--lib"]))
        self.assertIsNone(
            rr._parse_eve_server_shard_cmd(["cargo", "test", "-p", "eve-server-it", "--test", "abyssal_real_client_sync"])
        )


if __name__ == "__main__":
    unittest.main()
