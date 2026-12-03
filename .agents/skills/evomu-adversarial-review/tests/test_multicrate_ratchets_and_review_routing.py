#!/usr/bin/python3
"""Unit tests for #1679 Step 5b / #1680 multi-crate discovery, dual-format ratchets, and review routing."""
import json
import os
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

TESTS_DIR = os.path.dirname(os.path.abspath(__file__))
SKILL_DIR = os.path.dirname(TESTS_DIR)
SCRIPTS_DIR = os.path.join(SKILL_DIR, "scripts")
REPO_ROOT = os.path.dirname(os.path.dirname(os.path.dirname(SKILL_DIR)))

if SCRIPTS_DIR not in sys.path:
    sys.path.insert(0, SCRIPTS_DIR)

import preflight as pf  # noqa: E402
import ratchet_checks as rc  # noqa: E402
import review_lib as rl  # noqa: E402
import run_review as rr  # noqa: E402
import tighten_ratchets as tr  # noqa: E402


def _write(path, content):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8") as fh:
        fh.write(content)


def _write_json(path, obj):
    _write(path, json.dumps(obj, indent=2) + "\n")


def _git(cwd, *args):
    proc = subprocess.run(["git", *args], cwd=cwd, capture_output=True, text=True)
    if proc.returncode != 0:
        raise AssertionError("git %s failed (%d): %s\n%s" % (args, proc.returncode, proc.stdout, proc.stderr))
    return proc.stdout.strip()


def _init_multicrate_git_repo(root, include_eve_server_bin=True, include_quasar_grpc=True, include_esi=True):
    _git(root, "init", "-b", "main")
    _git(root, "config", "user.email", "tester@example.com")
    _git(root, "config", "user.name", "Tester")
    _write(os.path.join(root, ".gitignore"), ".evomu-reviews/\n")

    members = [
        "crates/eve-server",
        "crates/eve-server-it",
        "crates/eve-db",
        "crates/eve-destiny",
        "crates/eve-proto",
        "crates/eve-quasar",
        "crates/eve-testkit",
    ]
    if include_eve_server_bin:
        members.append("crates/eve-server-bin")
    if include_quasar_grpc:
        members.append("crates/eve-quasar-grpc")
    if include_esi:
        members.append("crates/eve-esi")

    _write(
        os.path.join(root, "Cargo.toml"),
        "[workspace]\nmembers = [\n" + "".join('  "%s",\n' % m for m in members) + "]\n",
    )

    # Primary server library crate (no binary once eve-server-bin is extracted)
    _write(os.path.join(root, "crates/eve-server/Cargo.toml"), '[package]\nname = "eve-server"\n')
    _write(os.path.join(root, "crates/eve-server/src/lib.rs"), "pub mod router;\npub mod domain;\npub mod services;\n")
    if not include_eve_server_bin:
        _write(os.path.join(root, "crates/eve-server/src/main.rs"), "fn main() {}\n")
    _write(os.path.join(root, "crates/eve-server/src/router/dispatch.rs"), "pub fn dispatch() -> i32 { 1 }\n")
    _write(os.path.join(root, "crates/eve-server/src/domain/fleets.rs"), "pub fn fleet() -> i32 { 1 }\n")
    _write(os.path.join(root, "crates/eve-server/src/system_actor/tick.rs"), "pub fn tick() -> i32 { 1 }\n")
    _write(os.path.join(root, "crates/eve-server/src/services/mining.rs"), "pub fn mine() -> i32 { 1 }\n")

    if include_eve_server_bin:
        _write(
            os.path.join(root, "crates/eve-server-bin/Cargo.toml"),
            '[package]\nname = "eve-server-bin"\n\n[[bin]]\nname = "eve-server"\npath = "src/main.rs"\n',
        )
        _write(os.path.join(root, "crates/eve-server-bin/src/main.rs"), "mod startup;\nfn main() { startup::boot(); }\n")
        _write(os.path.join(root, "crates/eve-server-bin/src/startup.rs"), "pub fn boot() {}\n")

    if include_quasar_grpc:
        _write(os.path.join(root, "crates/eve-quasar-grpc/Cargo.toml"), '[package]\nname = "eve-quasar-grpc"\n')
        _write(os.path.join(root, "crates/eve-quasar-grpc/src/lib.rs"), "pub mod server;\n")
        _write(os.path.join(root, "crates/eve-quasar-grpc/src/server.rs"), "pub fn serve_quasar() -> i32 { 1 }\n")

    if include_esi:
        _write(os.path.join(root, "crates/eve-esi/Cargo.toml"), '[package]\nname = "eve-esi"\n')
        _write(os.path.join(root, "crates/eve-esi/src/lib.rs"), "pub mod routes;\n")
        _write(os.path.join(root, "crates/eve-esi/src/routes.rs"), "pub fn handle_esi_route() -> i32 { 1 }\n")
        _write(os.path.join(root, "crates/eve-esi/tests/esi_smoke.rs"), "#[test] fn smoke() {}\n")

    # Supporting crates
    _write(os.path.join(root, "crates/eve-server-it/Cargo.toml"), '[package]\nname = "eve-server-it"\n')
    _write(
        os.path.join(root, "crates/eve-server-it/tests/it/main.rs"),
        "mod alpha;\nmod quasar_gateway;\nmod rpc_dispatch_and_client_harness_e2e;\n",
    )
    _write(
        os.path.join(root, "crates/eve-server-it/tests/it/quasar_gateway.rs"),
        "use eve_quasar_grpc::server;\nfn t() { server::serve_quasar(); }\n",
    )
    _write(
        os.path.join(root, "crates/eve-server-it/tests/it/rpc_dispatch_and_client_harness_e2e.rs"),
        "#[test] fn e2e() {}\n",
    )
    _write(os.path.join(root, "crates/eve-db/Cargo.toml"), '[package]\nname = "eve-db"\n')
    _write(os.path.join(root, "crates/eve-db/src/lib.rs"), "pub mod tx_engine;\n")
    _write(os.path.join(root, "crates/eve-db/src/tx_engine.rs"), "pub fn tx() -> i32 { 1 }\n")
    _write(os.path.join(root, "crates/eve-destiny/Cargo.toml"), '[package]\nname = "eve-destiny"\n')
    _write(os.path.join(root, "crates/eve-destiny/src/lib.rs"), "pub mod ballpark;\n")
    _write(os.path.join(root, "crates/eve-destiny/src/ballpark.rs"), "pub fn step() -> i32 { 1 }\n")
    _write(os.path.join(root, "crates/eve-proto/Cargo.toml"), '[package]\nname = "eve-proto"\n')
    _write(os.path.join(root, "crates/eve-proto/src/lib.rs"), "pub mod marshal;\n")
    _write(os.path.join(root, "crates/eve-proto/src/marshal.rs"), "pub fn decode() -> i32 { 1 }\n")
    _write(os.path.join(root, "crates/eve-quasar/Cargo.toml"), '[package]\nname = "eve-quasar"\n')
    _write(os.path.join(root, "crates/eve-quasar/src/lib.rs"), "pub mod framing;\n")
    _write(os.path.join(root, "crates/eve-quasar/src/framing.rs"), "pub fn frame() -> i32 { 1 }\n")
    _write(os.path.join(root, "crates/eve-testkit/Cargo.toml"), '[package]\nname = "eve-testkit"\n')
    _write(os.path.join(root, "crates/eve-testkit/src/lib.rs"), "pub fn helper() {}\n")

    _git(root, "add", ".")
    _git(root, "commit", "-m", "initial multicrate layout")
    base = _git(root, "rev-parse", "HEAD")
    _git(root, "update-ref", "refs/remotes/origin/main", base)
    return base


def _standard_pg_groups(g_max=1):
    return {
        "A_game_state": {"zero_required": True, "max_count": 0, "rationale_required": False, "description": "A"},
        "B_registries": {"zero_required": True, "max_count": 0, "rationale_required": False, "description": "B"},
        "C_counters": {"zero_required": True, "max_count": 0, "rationale_required": False, "description": "C"},
        "D_ambient_scopes": {"zero_required": True, "max_count": 0, "rationale_required": False, "description": "D"},
        "E_test_seams": {"zero_required": True, "max_count": 0, "rationale_required": False, "description": "E"},
        "F_mutable_static_data_caches": {"zero_required": False, "max_count": 0, "rationale_required": False, "description": "Fm"},
        "F_set_once_caches": {"zero_required": False, "max_count": 0, "rationale_required": False, "description": "Fs"},
        "set_once_infra": {"zero_required": False, "max_count": 0, "rationale_required": False, "description": "Infra"},
        "G_process_wide_allowlist": {"zero_required": False, "max_count": g_max, "rationale_required": True, "description": "G"},
    }


class TestMultiCrateDiscoveryAndTargets(unittest.TestCase):
    def test_discover_server_source_roots_mirrors_workspace_layout(self):
        with tempfile.TemporaryDirectory() as tmp:
            # Exact mirror of `workspace_layout.rs::NON_SERVER_CRATES` plus split server crates
            members = [
                "crates/eve-server",
                "crates/eve-server-bin",
                "crates/eve-quasar-grpc",
                "crates/eve-esi",
                "crates/eve-svc-market",
                "crates/eve-server-it",
                "crates/eve-db",
                "crates/eve-proto",
                "crates/eve-destiny",
                "crates/eve-dogma",
                "crates/eve-machonet",
                "crates/eve-sde",
                "crates/eve-testkit",
            ]
            _write(
                os.path.join(tmp, "Cargo.toml"),
                "[workspace]\nmembers = [\n" + "".join('  "%s",\n' % m for m in members) + "]\n",
            )
            for m in members:
                _write(os.path.join(tmp, m, "Cargo.toml"), '[package]\nname = "%s"\n' % m.split("/")[1])
                _write(os.path.join(tmp, m, "src/lib.rs"), "pub fn x() {}\n")
            _write(os.path.join(tmp, "crates/eve-server/src/services/mining.rs"), "pub fn m() {}\n")
            _write(os.path.join(tmp, "crates/eve-server/src/services/mod.rs"), "pub mod mining;\n")
            _write(os.path.join(tmp, "crates/eve-server/src/services/mining_tests.rs"), "#[test] fn t() {}\n")
            _write(os.path.join(tmp, "crates/eve-svc-market/src/services/orders.rs"), "pub fn o() {}\n")
            # Unlisted stray directory MUST NOT be included when [workspace] members is explicit
            _write(os.path.join(tmp, "crates/eve-stray/Cargo.toml"), '[package]\nname = "eve-stray"\n')
            _write(os.path.join(tmp, "crates/eve-stray/src/lib.rs"), "pub fn stray() {}\n")

            roots = rl.discover_server_source_roots(tmp)
            names = [r["crate_name"] for r in roots]
            self.assertEqual(
                names,
                ["eve-esi", "eve-quasar-grpc", "eve-server", "eve-server-bin", "eve-svc-market"],
            )
            by_name = {r["crate_name"]: r for r in roots}
            self.assertTrue(by_name["eve-server"]["is_primary"])
            self.assertFalse(by_name["eve-esi"]["is_primary"])
            self.assertEqual(by_name["eve-server-bin"]["src_prefix"], "crates/eve-server-bin/src/")

            svc_files = rl.server_service_rs_files(tmp)
            svc_rels = [os.path.relpath(p, tmp).replace("\\", "/") for p in svc_files]
            self.assertEqual(
                svc_rels,
                [
                    "crates/eve-server/src/services/mining.rs",
                    "crates/eve-server/src/services/mining_tests.rs",
                    "crates/eve-server/src/services/mod.rs",
                    "crates/eve-svc-market/src/services/orders.rs",
                ],
            )

            # Wildcard `crates/*` workspace members includes eve-stray too, while excluding all NON_SERVER_CRATES
            _write(os.path.join(tmp, "Cargo.toml"), '[workspace]\nmembers = ["crates/*"]\n')
            names_wild = [r["crate_name"] for r in rl.discover_server_source_roots(tmp)]
            self.assertIn("eve-stray", names_wild)
            for non_srv in rl.NON_SERVER_CRATES:
                self.assertNotIn(non_srv, names_wild)

        # Empty directory: require_non_empty=False -> [], require_non_empty=True -> FileNotFoundError
        with tempfile.TemporaryDirectory() as empty_tmp:
            self.assertEqual(rl.discover_server_source_roots(empty_tmp, require_non_empty=False), [])
            with self.assertRaises(FileNotFoundError):
                rl.discover_server_source_roots(empty_tmp, require_non_empty=True)

    def test_inspect_crate_targets_and_resolve_server_bin_package(self):
        with tempfile.TemporaryDirectory() as tmp:
            base = _init_multicrate_git_repo(tmp, include_eve_server_bin=False)
            self.assertEqual(rl.resolve_server_bin_package(tmp), "eve-server")
            srv_info = rl.inspect_crate_targets(tmp, "eve-server")
            self.assertTrue(srv_info["has_lib"])
            self.assertTrue(srv_info["has_bins"])
            self.assertFalse(srv_info["is_bin_only"])

            # Extract eve-server-bin (binary-only) and remove eve-server/src/main.rs
            _git(tmp, "checkout", "-b", "feat/extract-bin", base)
            os.remove(os.path.join(tmp, "crates/eve-server/src/main.rs"))
            _write(
                os.path.join(tmp, "crates/eve-server-bin/Cargo.toml"),
                '[package]\nname = "eve-server-bin"\n\n[[bin]]\nname = "eve-server"\npath = "src/main.rs"\n',
            )
            _write(os.path.join(tmp, "crates/eve-server-bin/src/main.rs"), "fn main() {}\n")
            # Crate with autolib=false + autotests=false + src/lib.rs + src/main.rs -> is_bin_only=True, has_tests=False
            _write(
                os.path.join(tmp, "crates/eve-autolib-off/Cargo.toml"),
                '[package]\nname = "eve-autolib-off"\nautolib = false\nautotests = false\n',
            )
            _write(os.path.join(tmp, "crates/eve-autolib-off/src/lib.rs"), "pub fn unused() {}\n")
            _write(os.path.join(tmp, "crates/eve-autolib-off/src/main.rs"), "fn main() {}\n")
            _write(os.path.join(tmp, "crates/eve-autolib-off/tests/ignored.rs"), "#[test] fn t() {}\n")
            _git(tmp, "add", ".")
            _git(tmp, "commit", "-m", "extract eve-server-bin")
            head_sha = _git(tmp, "rev-parse", "HEAD")

            # Disk (`head="HEAD"`) and git ref (`head=head_sha`) agree
            for ref in ("HEAD", head_sha):
                self.assertEqual(rl.resolve_server_bin_package(tmp, head=ref), "eve-server-bin")
                bin_info = rl.inspect_crate_targets(tmp, "eve-server-bin", head=ref)
                self.assertTrue(bin_info["has_manifest"])
                self.assertFalse(bin_info["has_lib"])
                self.assertTrue(bin_info["has_bins"])
                self.assertTrue(bin_info["is_bin_only"])
                self.assertEqual(bin_info["bin_names"], ["eve-server"])
                self.assertFalse(bin_info["has_tests"])

                srv_after = rl.inspect_crate_targets(tmp, "eve-server", head=ref)
                self.assertTrue(srv_after["has_lib"])
                self.assertFalse(srv_after["has_bins"])
                self.assertFalse(srv_after["is_bin_only"])

                qgrpc_info = rl.inspect_crate_targets(tmp, "eve-quasar-grpc", head=ref)
                self.assertTrue(qgrpc_info["has_lib"])
                self.assertFalse(qgrpc_info["has_tests"])
                self.assertFalse(qgrpc_info["is_bin_only"])

                esi_info = rl.inspect_crate_targets(tmp, "eve-esi", head=ref)
                self.assertTrue(esi_info["has_lib"])
                self.assertTrue(esi_info["has_tests"])
                self.assertEqual(esi_info["test_names"], ["esi_smoke"])
                self.assertFalse(esi_info["is_bin_only"])

                autolib_off = rl.inspect_crate_targets(tmp, "eve-autolib-off", head=ref)
                self.assertFalse(autolib_off["has_lib"])
                self.assertTrue(autolib_off["has_bins"])
                self.assertTrue(autolib_off["is_bin_only"])
                self.assertFalse(autolib_off["has_tests"])

            # Historical ref `base` still sees legacy `eve-server`
            self.assertEqual(rl.resolve_server_bin_package(tmp, head=base), "eve-server")

    def test_ratchet_key_helpers_and_no_cross_crate_baseline_leakage(self):
        self.assertEqual(rl.ratchet_key_for_src_rel("eve-server", "services/foo.rs"), "services/foo.rs")
        self.assertEqual(
            rl.ratchet_key_for_src_rel("eve-server", "services/foo.rs", canonical=True),
            "crates/eve-server/src/services/foo.rs",
        )
        self.assertEqual(
            rl.ratchet_key_for_src_rel("eve-esi", "services/foo.rs"),
            "crates/eve-esi/src/services/foo.rs",
        )
        self.assertEqual(
            rl.normalize_ratchet_key("services/foo.rs"),
            "crates/eve-server/src/services/foo.rs",
        )
        self.assertEqual(
            rl.normalize_ratchet_key("crates/eve-esi/src/routes.rs"),
            "crates/eve-esi/src/routes.rs",
        )
        self.assertEqual(
            rl.strip_server_src_prefix("crates/eve-esi/src/services/foo.rs"),
            "services/foo.rs",
        )
        # Dual-format bridging for eve-server ONLY; never leaks to sibling crates
        bare_base = {"services/foo.rs": 3}
        self.assertEqual(
            rl.lookup_baseline_count(bare_base, "crates/eve-server/src/services/foo.rs", rl.LEGACY_EVE_SERVER_SRC_PREFIX),
            3,
        )
        self.assertIsNone(
            rl.lookup_baseline_count(bare_base, "crates/eve-esi/src/services/foo.rs", rl.LEGACY_EVE_SERVER_SRC_PREFIX)
        )
        repo_base = {"crates/eve-server/src/services/foo.rs": 4}
        self.assertEqual(
            rl.lookup_baseline_count(repo_base, "services/foo.rs", rl.LEGACY_EVE_SERVER_SRC_PREFIX),
            4,
        )


class TestDualFormatMultiCrateRatchets(unittest.TestCase):
    def _seed_multicrate_workspace(self, tmp):
        _write(
            os.path.join(tmp, "Cargo.toml"),
            '[workspace]\nmembers = ["crates/eve-server", "crates/eve-esi", "crates/eve-router", "crates/eve-quasar-grpc", "crates/eve-server-it", "crates/eve-testkit", "crates/eve-proto"]\n',
        )
        for pkg in ("eve-server", "eve-esi", "eve-router", "eve-quasar-grpc", "eve-server-it", "eve-testkit", "eve-proto"):
            _write(os.path.join(tmp, "crates", pkg, "Cargo.toml"), '[package]\nname = "%s"\n' % pkg)
        _write(os.path.join(tmp, "crates/eve-server-it/tests/it/main.rs"), "mod alpha;\n")

    def test_arch_debt_dual_format_multicrate_and_scoped_path_exemptions(self):
        with tempfile.TemporaryDirectory() as tmp:
            self._seed_multicrate_workspace(tmp)
            _write(
                os.path.join(tmp, "crates/eve-server/src/services/alpha.rs"),
                "pub fn a(r: Result<i32, ()>) -> i32 { r.unwrap_or_default() }\n",
            )
            _write(
                os.path.join(tmp, "crates/eve-esi/src/routes.rs"),
                "pub fn e(r: Result<i32, ()>) -> i32 { r.unwrap_or_default() }\n",
            )
            # `ballpark_locks_outside_system_actor` excludes `system_actor` for eve-server / system-actor crates ONLY
            _write(
                os.path.join(tmp, "crates/eve-server/src/system_actor/loop.rs"),
                "pub fn f(b: &Ballpark) { let _ = b.ballpark.lock(); }\n",
            )
            _write(
                os.path.join(tmp, "crates/eve-esi/src/system_actor/fake.rs"),
                "pub fn f(b: &Ballpark) { let _ = b.ballpark.lock(); }\n",
            )
            # `router_binding_grace_helpers` uses `path_include: "router/binding.rs"` (eve-server + router crates only)
            _write(
                os.path.join(tmp, "crates/eve-router/src/router/binding.rs"),
                "pub fn allow_grace_window() -> bool { true }\n",
            )
            _write(
                os.path.join(tmp, "crates/eve-esi/src/router/binding.rs"),
                "pub fn allow_grace_window() -> bool { true }\n",
            )

            ratchet_rel = "crates/eve-testkit/ratchets/arch_debt_ratchet.json"
            ratchet_path = os.path.join(tmp, ratchet_rel)

            def _make_doc(unwrap_files, ballpark_files, grace_files):
                return {
                    "version": 2,
                    "patterns": {
                        "db_err_swallowed_unwrap_or_default": {
                            "zero_required": False,
                            "regex": r"\.unwrap_or_default\s*\(",
                            "description": "test",
                            "files": unwrap_files,
                        },
                        "ballpark_locks_outside_system_actor": {
                            "zero_required": False,
                            "path_exclude_substring": "system_actor",
                            "description": "test",
                            "files": ballpark_files,
                        },
                        "router_binding_grace_helpers": {
                            "zero_required": False,
                            "path_include": "router/binding.rs",
                            "description": "test",
                            "files": grace_files,
                        },
                    },
                }

            # 1. Legacy bare `eve-server` key + repo-relative sibling crate keys -> CLEAN!
            _write_json(
                ratchet_path,
                _make_doc(
                    {"crates/eve-esi/src/routes.rs": 1, "services/alpha.rs": 1},
                    {"crates/eve-esi/src/system_actor/fake.rs": 1},
                    {"crates/eve-router/src/router/binding.rs": 1},
                ),
            )
            self.assertEqual(rc.check_arch_debt_ratchet(tmp, rel_path=ratchet_rel), [])

            # 2. Step-5b canonical repo-relative keys across ALL crates -> CLEAN!
            _write_json(
                ratchet_path,
                _make_doc(
                    {
                        "crates/eve-esi/src/routes.rs": 1,
                        "crates/eve-server/src/services/alpha.rs": 1,
                    },
                    {"crates/eve-esi/src/system_actor/fake.rs": 1},
                    {"crates/eve-router/src/router/binding.rs": 1},
                ),
            )
            self.assertEqual(rc.check_arch_debt_ratchet(tmp, rel_path=ratchet_rel), [])

            # 3. Duplicate alias keys (bare + repo-relative for same eve-server file) -> REJECTED!
            _write_json(
                ratchet_path,
                _make_doc(
                    {
                        "crates/eve-esi/src/routes.rs": 1,
                        "crates/eve-server/src/services/alpha.rs": 1,
                        "services/alpha.rs": 1,
                    },
                    {"crates/eve-esi/src/system_actor/fake.rs": 1},
                    {"crates/eve-router/src/router/binding.rs": 1},
                ),
            )
            viols_dup = rc.check_arch_debt_ratchet(tmp, rel_path=ratchet_rel)
            self.assertTrue(any("duplicate alias" in m for _, m, _, _ in viols_dup), viols_dup)

            # 4. Bare key `"routes.rs"` MUST NOT satisfy sibling crate `crates/eve-esi/src/routes.rs`!
            _write_json(
                ratchet_path,
                _make_doc(
                    {"routes.rs": 1, "services/alpha.rs": 1},
                    {"crates/eve-esi/src/system_actor/fake.rs": 1},
                    {"crates/eve-router/src/router/binding.rs": 1},
                ),
            )
            viols_leak = rc.check_arch_debt_ratchet(tmp, rel_path=ratchet_rel)
            self.assertTrue(
                any("crates/eve-esi/src/routes.rs" in m for _, m, _, _ in viols_leak),
                viols_leak,
            )

            # 5. Unprefixed `path_exclude_substring: "system_actor"` MUST NOT exempt `eve-esi/src/system_actor/fake.rs`!
            _write_json(
                ratchet_path,
                _make_doc(
                    {"crates/eve-esi/src/routes.rs": 1, "services/alpha.rs": 1},
                    {},
                    {"crates/eve-router/src/router/binding.rs": 1},
                ),
            )
            viols_exc = rc.check_arch_debt_ratchet(tmp, rel_path=ratchet_rel)
            self.assertTrue(
                any("crates/eve-esi/src/system_actor/fake.rs" in m for _, m, _, _ in viols_exc),
                viols_exc,
            )

            # 6. Regression (`2 > 1`) & unsorted keys -> REJECTED!
            _write(
                os.path.join(tmp, "crates/eve-esi/src/routes.rs"),
                "pub fn e(r: Result<i32, ()>) -> i32 { r.unwrap_or_default() + r.unwrap_or_default() }\n",
            )
            _write_json(
                ratchet_path,
                _make_doc(
                    {"services/alpha.rs": 1, "crates/eve-esi/src/routes.rs": 1},
                    {"crates/eve-esi/src/system_actor/fake.rs": 1},
                    {"crates/eve-router/src/router/binding.rs": 1},
                ),
            )
            viols_reg = rc.check_arch_debt_ratchet(tmp, rel_path=ratchet_rel)
            self.assertTrue(any("sorted" in m for _, m, _, _ in viols_reg), viols_reg)
            self.assertTrue(
                any("crates/eve-esi/src/routes.rs" in m and "observed 2 > baseline 1" in m for _, m, _, _ in viols_reg),
                viols_reg,
            )

    def test_untyped_user_error_system_lifecycle_and_stringly_bypass_dual_format(self):
        with tempfile.TemporaryDirectory() as tmp:
            self._seed_multicrate_workspace(tmp)
            _write(
                os.path.join(tmp, "crates/eve-server/src/services/alpha.rs"),
                'const ALPHA_ERR: &str = "alpha_err";\n'
                'pub fn a(mgr: &Mgr) {\n'
                '  let _ = BridgeRpcError::user_error("Oops");\n'
                '  let _ = mgr.get_or_spawn(30000142);\n'
                '  let _ = ensure_system_pve_sites_seeded(mgr);\n'
                '}\n',
            )
            _write(
                os.path.join(tmp, "crates/eve-esi/src/services/esi_svc.rs"),
                'const ESI_ERR: &str = "esi_err";\n'
                'pub fn e(mgr: &Mgr) {\n'
                '  let _ = BridgeRpcError::user_error("EsiOops");\n'
                '  let _ = mgr.get_or_spawn(30000142);\n'
                '  let _ = ensure_system_pve_sites_seeded(mgr);\n'
                '}\n',
            )

            ue_rel = rc.UNTYPED_USER_ERROR_REL
            sl_rel = rc.SYSTEM_LIFECYCLE_REL
            sb_rel = rc.STRINGLY_ERR_BYPASS_REL

            def _sl_doc(spawn_files, seed_files):
                return {
                    "version": 2,
                    "description": "test system lifecycle",
                    "rules": {
                        rc.SYSTEM_LIFECYCLE_RULE_GET_OR_SPAWN: {
                            "zero_required": False,
                            "owning_issue": 1542,
                            "description": "get_or_spawn test",
                            "regex": r"\bget_or_spawn(?:_if_runtime)?\s*\(",
                            "files": spawn_files,
                        },
                        rc.SYSTEM_LIFECYCLE_RULE_SEED_IF_MISSING: {
                            "zero_required": False,
                            "owning_issue": 1542,
                            "description": "seed_if_missing test",
                            "path_include": "services/",
                            "regex": r"\bensure_system_pve_sites_seeded\s*\(",
                            "files": seed_files,
                        },
                    },
                }

            bare_plus_sib = {"crates/eve-esi/src/services/esi_svc.rs": 1, "services/alpha.rs": 1}
            _write_json(os.path.join(tmp, ue_rel), {"version": 2, "files": bare_plus_sib})
            _write_json(os.path.join(tmp, sl_rel), _sl_doc(bare_plus_sib, bare_plus_sib))
            _write_json(
                os.path.join(tmp, sb_rel),
                {
                    "version": 2,
                    "rules": {
                        "const_err_str_defs": {"files": bare_plus_sib},
                        "bridge_rpc_error_nonlit_code": {"files": {}},
                        "bridge_rpc_error_helper_defs": {"files": {}},
                        "bridge_rpc_error_helper_calls": {"files": {}},
                    },
                },
            )
            self.assertEqual(rc.check_untyped_user_error_ratchet(tmp, rel_path=ue_rel), [])
            self.assertEqual(rc.check_system_lifecycle_ratchet(tmp, rel_path=sl_rel), [])
            self.assertEqual(rc.check_stringly_error_bypass_ratchet(tmp, rel_path=sb_rel), [])

            # Step-5b canonical repo-relative keys across BOTH crates
            repo_map = {
                "crates/eve-esi/src/services/esi_svc.rs": 1,
                "crates/eve-server/src/services/alpha.rs": 1,
            }
            _write_json(os.path.join(tmp, ue_rel), {"version": 2, "files": repo_map})
            _write_json(os.path.join(tmp, sl_rel), _sl_doc(repo_map, repo_map))
            _write_json(
                os.path.join(tmp, sb_rel),
                {
                    "version": 2,
                    "rules": {
                        "const_err_str_defs": {"files": repo_map},
                        "bridge_rpc_error_nonlit_code": {"files": {}},
                        "bridge_rpc_error_helper_defs": {"files": {}},
                        "bridge_rpc_error_helper_calls": {"files": {}},
                    },
                },
            )
            self.assertEqual(rc.check_untyped_user_error_ratchet(tmp, rel_path=ue_rel), [])
            self.assertEqual(rc.check_system_lifecycle_ratchet(tmp, rel_path=sl_rel), [])
            self.assertEqual(rc.check_stringly_error_bypass_ratchet(tmp, rel_path=sb_rel), [])

            # `path_include: "services/"` rejects non-services repo-relative entry in system_lifecycle_ratchet
            _write_json(
                os.path.join(tmp, sl_rel),
                _sl_doc(
                    repo_map,
                    {
                        "crates/eve-esi/src/non_service.rs": 1,
                        "crates/eve-esi/src/services/esi_svc.rs": 1,
                        "crates/eve-server/src/services/alpha.rs": 1,
                    },
                ),
            )
            sl_viols = rc.check_system_lifecycle_ratchet(tmp, rel_path=sl_rel)
            self.assertTrue(
                any("crates/eve-esi/src/non_service.rs" in m and "must be under 'services/'" in m for _, m, _, _ in sl_viols),
                sl_viols,
            )

            # Restore valid system_lifecycle doc before testing unlisted sibling-crate regressions
            _write_json(os.path.join(tmp, sl_rel), _sl_doc(repo_map, repo_map))

            # Adding an unlisted site in sibling crate `eve-esi` fails all 3 ratchets
            _write(
                os.path.join(tmp, "crates/eve-esi/src/services/extra.rs"),
                'const EXTRA_ERR: &str = "extra";\n'
                'pub fn x(mgr: &Mgr) {\n'
                '  let _ = BridgeRpcError::user_error("Extra");\n'
                '  let _ = mgr.get_or_spawn(30000142);\n'
                '}\n',
            )
            self.assertTrue(
                any("crates/eve-esi/src/services/extra.rs" in m for _, m, _, _ in rc.check_untyped_user_error_ratchet(tmp, rel_path=ue_rel))
            )
            self.assertTrue(
                any("crates/eve-esi/src/services/extra.rs" in m for _, m, _, _ in rc.check_system_lifecycle_ratchet(tmp, rel_path=sl_rel))
            )
            self.assertTrue(
                any("crates/eve-esi/src/services/extra.rs" in m for _, m, _, _ in rc.check_stringly_error_bypass_ratchet(tmp, rel_path=sb_rel))
            )

    def test_raw_encode_raw_notify_client_compat_and_process_global_multicrate(self):
        with tempfile.TemporaryDirectory() as tmp:
            self._seed_multicrate_workspace(tmp)
            # Raw encode in extracted `eve-quasar-grpc`
            _write(
                os.path.join(tmp, "crates/eve-quasar-grpc/src/wire.rs"),
                "pub fn enc(buf: &mut Vec<u8>) { encode_varint_field(buf, 1, 42); }\n",
            )
            # Raw notify in `eve-router/src/router/notify_registry.rs` (exempt router plumbing)
            # vs `eve-esi/src/router/notify_registry.rs` (NOT exempt — eve-esi is not a router crate!)
            _write(
                os.path.join(tmp, "crates/eve-router/src/router/notify_registry.rs"),
                'pub fn send(c: &Ctx) { c.notify("OnTest", vec![]); }\n',
            )
            _write(
                os.path.join(tmp, "crates/eve-esi/src/router/notify_registry.rs"),
                'pub fn send(c: &Ctx) { c.notify("OnLeak", vec![]); }\n',
            )
            # IT dispatch_rpc + eve-server-it/src helper direct_layer call + eve-server-it process global (excluded!)
            _write(
                os.path.join(tmp, "crates/eve-server-it/tests/it/foo_it.rs"),
                'fn t(ctx: &Ctx) { ctx.dispatch_rpc("svc", "m", vec![], None); }\n',
            )
            _write(
                os.path.join(tmp, "crates/eve-server-it/tests/it/bar_it.rs"),
                'fn t(ctx: &Ctx) { ctx.dispatch_rpc("svc", "m", vec![], Some(1)); }\n',
            )
            _write(
                os.path.join(tmp, "crates/eve-server-it/src/lib.rs"),
                "use std::sync::atomic::AtomicU64;\n"
                "pub static IT_GLOBAL: AtomicU64 = AtomicU64::new(0);\n"
                "pub fn helper() { normalize_macho_rpc_reply(); }\n",
            )
            # Process global in sibling crate `eve-esi` (must be scanned!)
            _write(
                os.path.join(tmp, "crates/eve-esi/src/state.rs"),
                "use std::sync::atomic::AtomicU64;\n"
                "static ESI_COUNTER: AtomicU64 = AtomicU64::new(0);\n",
            )

            _write_json(
                os.path.join(tmp, "crates/eve-proto/ratchets/raw_encode_field_ratchet.json"),
                {"max_raw_encode_field_calls": 0, "max_files_with_raw_encode_field": 0},
            )
            _write_json(
                os.path.join(tmp, "crates/eve-testkit/ratchets/raw_notify_ratchet.json"),
                {"max_raw_notify_calls": 0, "max_files_with_raw_notify": 0},
            )
            _write_json(
                os.path.join(tmp, "crates/eve-testkit/ratchets/client_compat_ratchet.json"),
                {
                    "version": 2,
                    "counters": {k: {} for k in rc.CLIENT_COMPAT_COUNTER_KEYS},
                    "known_rules": [],
                    "allowed_service_caller_trace_files": [],
                    # Dual-format IT allowlist: one bare (`foo_it.rs`), one repo-relative (`crates/eve-server-it/tests/it/bar_it.rs`)
                    "allowed_it_dispatch_rpc_files": [
                        "crates/eve-server-it/tests/it/bar_it.rs",
                        "foo_it.rs",
                    ],
                },
            )
            _write_json(
                os.path.join(tmp, rc.PROCESS_GLOBAL_REL),
                {
                    "version": 1,
                    "owning_issue": 1583,
                    "excluded_crates": ["eve-testkit"],
                    "groups": _standard_pg_groups(g_max=1),
                    "declarations": [
                        {
                            "crate_name": "eve-esi",
                            "rel_file": "state.rs",
                            "symbol": "ESI_COUNTER",
                            "kind": "static_sync",
                            "group": "G_process_wide_allowlist",
                            "max_count": 1,
                            "rationale": "Allowlisted test counter in extracted eve-esi crate.",
                        },
                    ],
                },
            )

            viols = rc.check_all_ratchets(tmp, cache_path=os.path.join(tmp, "cache.json"))
            codes = {code for code, _, _, _ in viols}
            self.assertIn("RATCHET_RAW_ENCODE_FIELD", codes)
            self.assertIn("RATCHET_RAW_NOTIFY", codes)
            # `client_compat` MUST catch `direct_layer_test_calls` in `crates/eve-server-it/src/lib.rs`,
            # while NOT falsely complaining about `foo_it.rs` or `bar_it.rs`!
            compat_msgs = [m for code, m, _, _ in viols if code == "RATCHET_CLIENT_COMPAT"]
            self.assertTrue(any("crates/eve-server-it/src/lib.rs" in m for m in compat_msgs), compat_msgs)
            self.assertFalse(any("foo_it.rs" in m or "bar_it.rs" in m for m in compat_msgs), compat_msgs)
            # `process_global` MUST pass (eve-esi declared, eve-server-it excluded matching process_global_ratchet.rs:483!)
            self.assertNotIn("RATCHET_PROCESS_GLOBAL", codes, viols)

            # Verify notify count is exactly 1 (eve-esi only; eve-router/src/router/notify_registry.rs was exempted!)
            notify_msgs = [m for code, m, _, _ in viols if code == "RATCHET_RAW_NOTIFY"]
            self.assertTrue(any("found 1 calls across 1 files" in m for m in notify_msgs), notify_msgs)

    def test_tighten_ratchets_preserves_key_style_and_supports_repo_relative(self):
        with tempfile.TemporaryDirectory() as tmp:
            self._seed_multicrate_workspace(tmp)
            _write(
                os.path.join(tmp, "crates/eve-server/src/services/alpha.rs"),
                'pub fn a() { let _ = BridgeRpcError::user_error("A"); }\n',
            )
            _write(
                os.path.join(tmp, "crates/eve-esi/src/routes.rs"),
                'pub fn e() { let _ = BridgeRpcError::user_error("E"); }\n',
            )
            ue_path = os.path.join(tmp, rc.UNTYPED_USER_ERROR_REL)

            # 1. Legacy bare style preserved during tightening
            _write_json(
                ue_path,
                {
                    "version": 2,
                    "files": {
                        "crates/eve-esi/src/routes.rs": 3,
                        "services/alpha.rs": 4,
                        "services/deleted.rs": 2,
                    },
                },
            )
            changed, slack, regs = tr.tighten_ratchets(tmp, targets={"untyped_user_error"}, write=True)
            self.assertEqual(regs, [])
            self.assertEqual(changed, [rc.UNTYPED_USER_ERROR_REL])
            self.assertGreater(slack, 0)
            with open(ue_path, encoding="utf-8") as fh:
                tightened_bare = json.load(fh)
            self.assertEqual(
                tightened_bare["files"],
                {"crates/eve-esi/src/routes.rs": 1, "services/alpha.rs": 1},
            )
            # Auto-detected dump-counts matches legacy bare style
            counts_auto_bare = tr.collect_all_counts(tmp)
            self.assertEqual(
                counts_auto_bare["untyped_user_error"],
                {"crates/eve-esi/src/routes.rs": 1, "services/alpha.rs": 1},
            )

            # 2. Step-5b repo-relative style preserved during tightening + auto-detected by collect_all_counts
            _write_json(
                ue_path,
                {
                    "version": 2,
                    "files": {
                        "crates/eve-esi/src/routes.rs": 3,
                        "crates/eve-server/src/services/alpha.rs": 4,
                    },
                },
            )
            changed2, slack2, regs2 = tr.tighten_ratchets(tmp, targets={"untyped_user_error"}, write=True)
            self.assertEqual(regs2, [])
            self.assertEqual(changed2, [rc.UNTYPED_USER_ERROR_REL])
            self.assertGreater(slack2, 0)
            with open(ue_path, encoding="utf-8") as fh:
                tightened_repo = json.load(fh)
            self.assertEqual(
                tightened_repo["files"],
                {
                    "crates/eve-esi/src/routes.rs": 1,
                    "crates/eve-server/src/services/alpha.rs": 1,
                },
            )
            counts_auto_repo = tr.collect_all_counts(tmp)
            self.assertEqual(
                counts_auto_repo["untyped_user_error"],
                {
                    "crates/eve-esi/src/routes.rs": 1,
                    "crates/eve-server/src/services/alpha.rs": 1,
                },
            )
            # Explicit canonical_keys=True always emits repo-relative keys
            counts_force_repo = tr.collect_all_counts(tmp, canonical_keys=True)
            self.assertIn("crates/eve-server/src/services/alpha.rs", counts_force_repo["untyped_user_error"])

    def test_it_dispatch_allowlist_fallback_matches_rust_when_repo_rel_known(self):
        # Direct predicate parity with `client_compat_ratchet.rs:243-245`:
        # when `repo_rel` is known, ONLY `entry` or exact `repo_rel` matches (no stale-prefix fallback!).
        self.assertFalse(
            rc._it_dispatch_entry_allowed(
                "foo_it.rs",
                "crates/eve-server-it/tests/it/foo_it.rs",
                {"crates/eve-server/tests/it/foo_it.rs"},
            )
        )
        self.assertTrue(
            rc._it_dispatch_entry_allowed(
                "foo_it.rs",
                "crates/eve-server-it/tests/it/foo_it.rs",
                {"crates/eve-server-it/tests/it/foo_it.rs"},
            )
        )
        self.assertTrue(
            rc._it_dispatch_entry_allowed(
                "foo_it.rs",
                "crates/eve-server-it/tests/it/foo_it.rs",
                {"foo_it.rs"},
            )
        )
        # Fallback 3-prefix check applies ONLY when `repo_rel` is None
        self.assertTrue(
            rc._it_dispatch_entry_allowed(
                "foo_it.rs",
                None,
                {"crates/eve-server/tests/it/foo_it.rs"},
            )
        )

        # `_tighten_it_dispatch_list` rejects stale-only prefix and prunes stale prefix alongside current prefix
        kept_stale, pruned_stale, regs_stale = tr._tighten_it_dispatch_list(
            "allowed_it_dispatch_rpc_files",
            ["crates/eve-server/tests/it/foo_it.rs"],
            {"foo_it.rs"},
            obs_repo_paths={"foo_it.rs": "crates/eve-server-it/tests/it/foo_it.rs"},
        )
        self.assertEqual(kept_stale, [])
        self.assertEqual(pruned_stale, 1)
        self.assertTrue(any("foo_it.rs" in r for r in regs_stale), regs_stale)

        kept_both, pruned_both, regs_both = tr._tighten_it_dispatch_list(
            "allowed_it_dispatch_rpc_files",
            [
                "crates/eve-server-it/tests/it/foo_it.rs",
                "crates/eve-server/tests/it/foo_it.rs",
            ],
            {"foo_it.rs"},
            obs_repo_paths={"foo_it.rs": "crates/eve-server-it/tests/it/foo_it.rs"},
        )
        self.assertEqual(regs_both, [])
        self.assertEqual(pruned_both, 1)
        self.assertEqual(kept_both, ["crates/eve-server-it/tests/it/foo_it.rs"])

        # End-to-end check on disk: `check_all_ratchets` rejects stale legacy prefix and
        # `tighten_ratchets` prunes stale legacy prefix when current repo_rel is also present.
        with tempfile.TemporaryDirectory() as tmp:
            self._seed_multicrate_workspace(tmp)
            _write(
                os.path.join(tmp, "crates/eve-server-it/tests/it/foo_it.rs"),
                'fn t(ctx: &Ctx) { ctx.dispatch_rpc("svc", "m", vec![], Some(1)); }\n',
            )
            compat_path = os.path.join(tmp, "crates/eve-testkit/ratchets/client_compat_ratchet.json")
            _write_json(
                compat_path,
                {
                    "version": 2,
                    "counters": {k: {} for k in rc.CLIENT_COMPAT_COUNTER_KEYS},
                    "known_rules": [],
                    "allowed_service_caller_trace_files": [],
                    "allowed_it_dispatch_rpc_files": ["crates/eve-server/tests/it/foo_it.rs"],
                },
            )
            viols = rc.check_all_ratchets(tmp, cache_path=os.path.join(tmp, "cache.json"))
            self.assertTrue(
                any(code == "RATCHET_CLIENT_COMPAT" and "foo_it.rs" in m for code, m, _, _ in viols),
                viols,
            )

            _write_json(
                compat_path,
                {
                    "version": 2,
                    "counters": {k: {} for k in rc.CLIENT_COMPAT_COUNTER_KEYS},
                    "known_rules": [],
                    "allowed_service_caller_trace_files": [],
                    "allowed_it_dispatch_rpc_files": [
                        "crates/eve-server-it/tests/it/foo_it.rs",
                        "crates/eve-server/tests/it/foo_it.rs",
                    ],
                },
            )
            changed, slack, regs = tr.tighten_ratchets(tmp, targets={"client_compat"}, write=True)
            self.assertEqual(regs, [])
            self.assertEqual(slack, 1)
            self.assertEqual(changed, ["crates/eve-testkit/ratchets/client_compat_ratchet.json"])
            with open(compat_path, encoding="utf-8") as fh:
                updated = json.load(fh)
            self.assertEqual(
                updated["allowed_it_dispatch_rpc_files"],
                ["crates/eve-server-it/tests/it/foo_it.rs"],
            )


class TestMultiCrateReviewRoutingAndCoreGate(unittest.TestCase):
    def test_bin_only_eve_server_bin_emits_bins_never_lib_and_routes_router_auth(self):
        with tempfile.TemporaryDirectory() as tmp:
            base = _init_multicrate_git_repo(tmp, include_eve_server_bin=True)

            # 1. Editing `crates/eve-server-bin/src/startup.rs` emits `--bins`, NEVER `--lib`
            _git(tmp, "checkout", "-b", "feat/bin-startup", base)
            _write(os.path.join(tmp, "crates/eve-server-bin/src/startup.rs"), "pub fn boot() { let _ = 42; }\n")
            _git(tmp, "add", ".")
            _git(tmp, "commit", "-m", "edit eve-server-bin startup")

            cmds = rr.derive_affected_test_commands(tmp, base, "cargo")
            self.assertIn(["cargo", "test", "-j", "4", "-p", "eve-server-bin", "--bins"], cmds)
            self.assertFalse(
                any("-p" in c and "eve-server-bin" in c and "--lib" in c for c in cmds),
                "Binary-only eve-server-bin MUST NEVER emit --lib: %s" % (cmds,),
            )
            # Always-on sentinels + bridge IT test remain intact
            self.assertIn(["cargo", "test", "-j", "4", "-p", "eve-server-it", "--test", "it", "rpc_dispatch_and_client_harness_e2e"], cmds)
            for sflt in rr.SENTINEL_IT_FILTERS:
                self.assertIn(["cargo", "test", "-j", "4", "-p", "eve-server-it", "--test", "it", sflt], cmds)
            self.assertIn(["cargo", "test", "-j", "4", "-p", "eve-server", "--lib", rr.SENTINEL_LIB_FILTER], cmds)

            # 2. Editing `crates/eve-server-bin/Cargo.toml` alone ALSO emits `--bins`, NEVER `--lib`
            _git(tmp, "checkout", "-b", "feat/bin-toml", base)
            _write(
                os.path.join(tmp, "crates/eve-server-bin/Cargo.toml"),
                '[package]\nname = "eve-server-bin"\nversion = "0.2.0"\n\n[[bin]]\nname = "eve-server"\npath = "src/main.rs"\n',
            )
            _git(tmp, "add", ".")
            _git(tmp, "commit", "-m", "edit eve-server-bin Cargo.toml")
            cmds_toml = rr.derive_affected_test_commands(tmp, base, "cargo")
            self.assertIn(["cargo", "test", "-j", "4", "-p", "eve-server-bin", "--bins"], cmds_toml)
            self.assertFalse(any("eve-server-bin" in c and "--lib" in c for c in cmds_toml), cmds_toml)

            # 3. Editing central router/dispatch.rs routes `main_unit_tests` to `eve-server-bin` AND
            #    `derive_core_full_test_commands` emits `-p eve-server-bin --bins` (never `-p eve-server --bins`!)
            _git(tmp, "checkout", "-b", "feat/router-core", base)
            _write(os.path.join(tmp, "crates/eve-server/src/router/dispatch.rs"), "pub fn dispatch() -> i32 { 2 }\n")
            _git(tmp, "add", ".")
            _git(tmp, "commit", "-m", "edit router dispatch")
            cmds_rtr = rr.derive_affected_test_commands(tmp, base, "cargo")
            self.assertIn(
                ["cargo", "test", "-j", "4", "-p", "eve-server-bin", "--bin", "eve-server", "main_unit_tests"],
                cmds_rtr,
            )
            self.assertNotIn(
                ["cargo", "test", "-j", "4", "-p", "eve-server", "--bin", "eve-server", "main_unit_tests"],
                cmds_rtr,
            )

            with mock.patch.object(rr, "_is_linux", return_value=True), \
                 mock.patch.object(rr, "_review_build_jobs", return_value=32):
                core_cmds = rr.derive_core_full_test_commands(tmp, base, "cargo")
            self.assertIn(["cargo", "test", "-j", "32", "-p", "eve-server", "--lib", "--no-fail-fast"], core_cmds)
            self.assertIn(["cargo", "test", "-j", "32", "-p", "eve-server-bin", "--bins", "--no-fail-fast"], core_cmds)
            self.assertIn(["cargo", "test", "-j", "32", "-p", "eve-esi", "--lib", "--tests", "--no-fail-fast"], core_cmds)
            self.assertIn(["cargo", "test", "-j", "32", "-p", "eve-quasar-grpc", "--lib", "--no-fail-fast"], core_cmds)
            self.assertNotIn(["cargo", "test", "-j", "32", "-p", "eve-server", "--bins", "--no-fail-fast"], core_cmds)
            self.assertFalse(any("eve-server-bin" in c and "--lib" in c for c in core_cmds), core_cmds)

            # 4. Coalescing handles `--bins` cleanly
            coalesced = rr._coalesce_cargo_test_commands([
                ["cargo", "test", "-j", "4", "-p", "eve-server-bin", "--bins", "foo"],
                ["cargo", "test", "-j", "4", "-p", "eve-server-bin", "--bins", "bar"],
            ])
            self.assertEqual(
                coalesced,
                [["cargo", "test", "-j", "4", "-p", "eve-server-bin", "--bins", "--", "foo", "bar"]],
            )

    def test_core_full_covers_untouched_split_server_family_crates_head_and_ref(self):
        with tempfile.TemporaryDirectory() as tmp:
            base = _init_multicrate_git_repo(tmp, include_eve_server_bin=True, include_quasar_grpc=True, include_esi=True)
            # Add a hybrid `lib` + `bin` split server crate (`eve-hybrid-svc`) to workspace members
            with open(os.path.join(tmp, "Cargo.toml"), encoding="utf-8") as fh:
                ws_toml = fh.read()
            head_ws, tail_ws = ws_toml.rsplit("]\n", 1)
            _write(
                os.path.join(tmp, "Cargo.toml"),
                head_ws + '  "crates/eve-hybrid-svc",\n]\n' + tail_ws,
            )
            _write(os.path.join(tmp, "crates/eve-hybrid-svc/Cargo.toml"), '[package]\nname = "eve-hybrid-svc"\n')
            _write(os.path.join(tmp, "crates/eve-hybrid-svc/src/lib.rs"), "pub fn h() -> i32 { 1 }\n")
            _write(os.path.join(tmp, "crates/eve-hybrid-svc/src/bin/helper.rs"), "fn main() {}\n")
            _git(tmp, "add", ".")
            _git(tmp, "commit", "-m", "add hybrid split server crate")
            base2 = _git(tmp, "rev-parse", "HEAD")
            _git(tmp, "update-ref", "refs/remotes/origin/main", base2)

            # 1. Core edit touching ONLY `crates/eve-server/src/router/dispatch.rs`
            #    MUST still test untouched `eve-esi`, `eve-quasar-grpc`, and `eve-hybrid-svc`!
            _git(tmp, "checkout", "-b", "feat/core-dispatch-only", base2)
            _write(os.path.join(tmp, "crates/eve-server/src/router/dispatch.rs"), "pub fn dispatch() -> i32 { 99 }\n")
            _git(tmp, "add", ".")
            _git(tmp, "commit", "-m", "core dispatch only")
            core_sha = _git(tmp, "rev-parse", "HEAD")

            # Verify BOTH `head="HEAD"` (disk) and `head=core_sha` (git ref) agree 100%!
            for ref in ("HEAD", core_sha):
                names = rl.discover_server_crate_names(tmp, head=ref)
                self.assertIn("eve-esi", names)
                self.assertIn("eve-quasar-grpc", names)
                self.assertIn("eve-hybrid-svc", names)
                self.assertIn("eve-server-bin", names)
                for non_srv in rl.NON_SERVER_CRATES:
                    self.assertNotIn(non_srv, names)

                with mock.patch.object(rr, "_is_linux", return_value=True), \
                     mock.patch.object(rr, "_review_build_jobs", return_value=32):
                    core_cmds = rr.derive_core_full_test_commands(tmp, base2, "cargo", head=ref)

                self.assertIn(["cargo", "test", "-j", "32", "-p", "eve-esi", "--lib", "--tests", "--no-fail-fast"], core_cmds)
                self.assertIn(["cargo", "test", "-j", "32", "-p", "eve-quasar-grpc", "--lib", "--no-fail-fast"], core_cmds)
                self.assertIn(["cargo", "test", "-j", "32", "-p", "eve-hybrid-svc", "--lib", "--bins", "--no-fail-fast"], core_cmds)
                self.assertIn(["cargo", "test", "-j", "32", "-p", "eve-server-bin", "--bins", "--no-fail-fast"], core_cmds)
                self.assertEqual(len(core_cmds), len({tuple(c) for c in core_cmds}), "Duplicate core_full cmds: %s" % (core_cmds,))

            # 2. Core edit touching BOTH `router/dispatch.rs` AND `eve-esi/src/routes.rs` emits `eve-esi` ONCE (no dupes!)
            _git(tmp, "checkout", "-b", "feat/core-plus-esi", base2)
            _write(os.path.join(tmp, "crates/eve-server/src/router/dispatch.rs"), "pub fn dispatch() -> i32 { 100 }\n")
            _write(os.path.join(tmp, "crates/eve-esi/src/routes.rs"), "pub fn handle_esi_route() -> i32 { 100 }\n")
            _git(tmp, "add", ".")
            _git(tmp, "commit", "-m", "core dispatch plus esi")
            with mock.patch.object(rr, "_is_linux", return_value=True), \
                 mock.patch.object(rr, "_review_build_jobs", return_value=32):
                core_both = rr.derive_core_full_test_commands(tmp, base2, "cargo")
            esi_cmds_in_core = [c for c in core_both if "-p" in c and c[c.index("-p") + 1] == "eve-esi"]
            self.assertEqual(
                esi_cmds_in_core,
                [["cargo", "test", "-j", "32", "-p", "eve-esi", "--lib", "--tests", "--no-fail-fast"]],
            )

            # 3. Hybrid `lib`+`bin` crate editing a lib filter alongside a bin-only helper retains `--lib <filter>`
            _git(tmp, "checkout", "-b", "feat/hybrid-lib-filter", base2)
            _write(os.path.join(tmp, "crates/eve-db/src/main.rs"), "fn main() {}\n")
            _write(os.path.join(tmp, "crates/eve-db/src/tx_engine.rs"), "pub fn tx() -> i32 { 42 }\n")
            _git(tmp, "add", ".")
            _git(tmp, "commit", "-m", "hybrid eve-db edit")
            hyb_cmds = rr.derive_affected_test_commands(tmp, base2, "cargo")
            self.assertTrue(
                any("-p" in c and "eve-db" in c and "--lib" in c for c in hyb_cmds),
                hyb_cmds,
            )

    def test_extracted_lib_crates_quasar_grpc_and_esi_routing_and_sentinels(self):
        with tempfile.TemporaryDirectory() as tmp:
            base = _init_multicrate_git_repo(tmp, include_eve_server_bin=True, include_quasar_grpc=True, include_esi=True)

            # 1. `eve-quasar-grpc` (lib-only, no `tests/`): emits `-p eve-quasar-grpc --lib`,
            #    keeps always-on sentinels, triggers `eve-proto --lib pb` + T6 on `encode_varint_field(`!
            _git(tmp, "checkout", "-b", "feat/quasar-grpc", base)
            _write(
                os.path.join(tmp, "crates/eve-quasar-grpc/src/server.rs"),
                "pub fn serve_quasar() -> i32 { encode_varint_field(1); 2 }\n",
            )
            _git(tmp, "add", ".")
            _git(tmp, "commit", "-m", "edit eve-quasar-grpc server")
            q_cmds = rr.derive_affected_test_commands(tmp, base, "cargo")
            self.assertIn(["cargo", "test", "-j", "4", "-p", "eve-quasar-grpc", "--lib"], q_cmds)
            self.assertFalse(
                any("eve-quasar-grpc" in c and "--tests" in c for c in q_cmds),
                "lib-only eve-quasar-grpc has no tests/: %s" % (q_cmds,),
            )
            self.assertIn(["cargo", "test", "-j", "4", "-p", "eve-proto", "--lib", "pb"], q_cmds)
            self.assertIn(["cargo", "test", "-j", "4", "-p", "eve-proto", "--lib", rr.T6_PROTO_LIB_TEST], q_cmds)
            for sflt in rr.SENTINEL_IT_FILTERS:
                self.assertIn(["cargo", "test", "-j", "4", "-p", "eve-server-it", "--test", "it", sflt], q_cmds)
            self.assertIn(["cargo", "test", "-j", "4", "-p", "eve-server", "--lib", rr.SENTINEL_LIB_FILTER], q_cmds)
            # Reverse-dep IT selection picks up `quasar_gateway` IT referencing `eve_quasar_grpc::server`!
            self.assertIn(["cargo", "test", "-j", "4", "-p", "eve-server-it", "--test", "it", "quasar_gateway"], q_cmds)

            # 2. `eve-esi` (lib + `tests/esi_smoke.rs`): emits `-p eve-esi --lib --tests`,
            #    keeps always-on sentinels, triggers T1 `eve-testkit` + `notify_registry` on diff patterns!
            _git(tmp, "checkout", "-b", "feat/esi-routes", base)
            _write(
                os.path.join(tmp, "crates/eve-esi/src/routes.rs"),
                'pub fn handle_esi_route(c: &Ctx) -> i32 {\n'
                '  let _ = user_error("Bad");\n'
                '  c.notify("OnEsiUpdate", vec![]);\n'
                '  2\n'
                '}\n',
            )
            _git(tmp, "add", ".")
            _git(tmp, "commit", "-m", "edit eve-esi routes")
            esi_cmds = rr.derive_affected_test_commands(tmp, base, "cargo")
            self.assertIn(["cargo", "test", "-j", "4", "-p", "eve-esi", "--lib", "--tests"], esi_cmds)
            self.assertIn(["cargo", "test", "-j", "4", "-p", "eve-testkit", "--lib", "client_contract"], esi_cmds)
            self.assertIn(["cargo", "test", "-j", "4", "-p", "eve-testkit", "--lib", rr.T1_CLIENT_CONTRACT_TEST], esi_cmds)
            self.assertIn(["cargo", "test", "-j", "4", "-p", "eve-server", "--lib", "notify_registry"], esi_cmds)
            for sflt in rr.SENTINEL_IT_FILTERS:
                self.assertIn(["cargo", "test", "-j", "4", "-p", "eve-server-it", "--test", "it", sflt], esi_cmds)

            # 3. Editing `eve-quasar` routes to extracted `eve-quasar-grpc --lib` without bogus `eve-server --lib quasar_grpc`
            _git(tmp, "checkout", "-b", "feat/eve-quasar-wire", base)
            _write(os.path.join(tmp, "crates/eve-quasar/src/framing.rs"), "pub fn frame() -> i32 { 2 }\n")
            _git(tmp, "add", ".")
            _git(tmp, "commit", "-m", "edit eve-quasar framing")
            eq_cmds = rr.derive_affected_test_commands(tmp, base, "cargo")
            self.assertIn(["cargo", "test", "-j", "4", "-p", "eve-quasar-grpc", "--lib"], eq_cmds)
            self.assertIn(["cargo", "test", "-j", "4", "-p", "eve-server", "--lib", "quasar_gateway"], eq_cmds)
            self.assertNotIn(["cargo", "test", "-j", "4", "-p", "eve-server", "--lib", "quasar_grpc"], eq_cmds)

    def test_option1_r100_move_exemption_for_extracted_server_crates(self):
        with tempfile.TemporaryDirectory() as tmp:
            base = _init_multicrate_git_repo(tmp, include_eve_server_bin=False, include_quasar_grpc=False, include_esi=False)
            big_dispatch = "".join("pub fn d_%03d() -> i32 { %d }\n" % (i, i) for i in range(100))
            big_main = "".join("fn m_%03d() -> i32 { %d }\n" % (i, i) for i in range(100))
            _write(os.path.join(tmp, "crates/eve-server/src/router/dispatch.rs"), big_dispatch)
            _write(os.path.join(tmp, "crates/eve-server/src/main.rs"), big_main)
            _write(os.path.join(tmp, "crates/eve-server/src/quasar_grpc/mod.rs"), "pub fn q() -> i32 { 1 }\n")
            _write(os.path.join(tmp, "crates/eve-server/src/services/esi.rs"), "pub fn e() -> i32 { 1 }\n")
            _git(tmp, "add", ".")
            _git(tmp, "commit", "-m", "seed movable files")
            base2 = _git(tmp, "rev-parse", "HEAD")
            _git(tmp, "update-ref", "refs/remotes/origin/main", base2)

            # Pure byte-identical R100 moves into eve-server-bin, eve-quasar-grpc, eve-esi, and eve-router -> EXEMPT!
            _git(tmp, "checkout", "-b", "feat/split-pure-r100", base2)
            for d in ("crates/eve-server-bin/src", "crates/eve-quasar-grpc/src", "crates/eve-esi/src", "crates/eve-router/src"):
                os.makedirs(os.path.join(tmp, d), exist_ok=True)
            _git(tmp, "mv", "crates/eve-server/src/main.rs", "crates/eve-server-bin/src/main.rs")
            _git(tmp, "mv", "crates/eve-server/src/quasar_grpc/mod.rs", "crates/eve-quasar-grpc/src/lib.rs")
            _git(tmp, "mv", "crates/eve-server/src/services/esi.rs", "crates/eve-esi/src/lib.rs")
            _git(tmp, "mv", "crates/eve-server/src/router/dispatch.rs", "crates/eve-router/src/dispatch.rs")
            _git(tmp, "commit", "-m", "pure R100 crate-split moves")
            self.assertEqual(rr.detect_core_critical_triggers(tmp, base2), [])

            # Modified rename (`R<100`) of core-critical `router/dispatch.rs` into `eve-router` -> TRIGGERS core_full!
            _git(tmp, "checkout", "-b", "feat/split-modified-r99", base2)
            os.makedirs(os.path.join(tmp, "crates/eve-router/src"), exist_ok=True)
            _git(tmp, "mv", "crates/eve-server/src/router/dispatch.rs", "crates/eve-router/src/dispatch.rs")
            _write(os.path.join(tmp, "crates/eve-router/src/dispatch.rs"), big_dispatch + "// modified during split\n")
            _git(tmp, "add", ".")
            _git(tmp, "commit", "-m", "modified rename of router dispatch")
            self.assertEqual(
                rr.detect_core_critical_triggers(tmp, base2),
                ["crates/eve-server/src/router/dispatch.rs"],
            )

    def test_preflight_lint_new_test_files_blocks_eve_server_bin_but_allows_lib_crates(self):
        with tempfile.TemporaryDirectory() as tmp:
            base = _init_multicrate_git_repo(tmp, include_eve_server_bin=True, include_quasar_grpc=True, include_esi=True)
            _git(tmp, "checkout", "-b", "feat/new-tests", base)
            _write(os.path.join(tmp, "crates/eve-server/tests/stray_a.rs"), "#[test] fn a() {}\n")
            _write(os.path.join(tmp, "crates/eve-server-it/tests/stray_b.rs"), "#[test] fn b() {}\n")
            _write(os.path.join(tmp, "crates/eve-server-bin/tests/stray_c.rs"), "#[test] fn c() {}\n")
            _write(os.path.join(tmp, "crates/eve-server-it/tests/it/ok_suite.rs"), "#[test] fn ok() {}\n")
            _write(os.path.join(tmp, "crates/eve-esi/tests/esi_extra.rs"), "#[test] fn e() {}\n")
            _write(os.path.join(tmp, "crates/eve-quasar-grpc/tests/grpc_smoke.rs"), "#[test] fn g() {}\n")
            _git(tmp, "add", ".")
            _git(tmp, "commit", "-m", "add standalone test binaries")

            issues = pf.lint_new_test_files(tmp, base)
            flagged_paths = [f for _, _, f, _ in issues]
            self.assertEqual(
                flagged_paths,
                [
                    "crates/eve-server-bin/tests/stray_c.rs",
                    "crates/eve-server-it/tests/stray_b.rs",
                    "crates/eve-server/tests/stray_a.rs",
                ],
            )


class TestLiveWorkspaceRatchetCleanliness(unittest.TestCase):
    def test_live_workspace_ratchet_checks_clean(self):
        viols = rc.check_all_ratchets(REPO_ROOT)
        self.assertEqual(viols, [], "Live workspace ratchets must be 100%% CLEAN: %s" % (viols[:5],))


if __name__ == "__main__":
    unittest.main()
