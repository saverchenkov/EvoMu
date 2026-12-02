#!/usr/bin/env python3
"""Unit tests for check_move_byte_identical.py using temporary git repositories."""

from __future__ import annotations

import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import check_move_byte_identical as cmbi  # noqa: E402


def _git(repo: Path, *args: str) -> str:
    proc = subprocess.run(
        ["git", "-C", str(repo), *args],
        capture_output=True,
        text=True,
        check=True,
    )
    return proc.stdout.strip()


def _init_repo(repo: Path) -> None:
    _git(repo, "init", "-q")
    _git(repo, "config", "user.name", "Test")
    _git(repo, "config", "user.email", "test@example.com")


def _write(path: Path, content: str) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(content, encoding="utf-8")
    return path


class CheckMoveByteIdenticalTests(unittest.TestCase):
    def test_exact_sha256_move_passes_and_semantic_diff_fails(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp)
            _init_repo(repo)
            _write(
                repo / "crates/eve-server/src/mod_a.rs",
                "pub fn alpha() -> i64 {\n    42\n}\n",
            )
            _write(
                repo / "crates/eve-server/src/mod_b.rs",
                "pub fn beta() -> i64 {\n    7\n}\n",
            )
            _write(repo / "Cargo.toml", "[workspace]\n")
            _git(repo, "add", ".")
            _git(repo, "commit", "-q", "-m", "base")
            base_sha = _git(repo, "rev-parse", "HEAD")

            # Exact move for mod_a; semantic edit for mod_b
            dst_mod_a = repo / "crates/eve-esi/src/mod_a.rs"
            dst_mod_a.parent.mkdir(parents=True, exist_ok=True)
            (repo / "crates/eve-server/src/mod_a.rs").replace(dst_mod_a)
            _write(
                repo / "crates/eve-esi/src/mod_b.rs",
                "pub fn beta() -> i64 {\n    99\n}\n",
            )
            (repo / "crates/eve-server/src/mod_b.rs").unlink()
            _git(repo, "add", "-A")
            _git(repo, "commit", "-q", "-m", "move")
            head_sha = _git(repo, "rev-parse", "HEAD")

            # Fails loudly on mod_b semantic diff
            self.assertEqual(
                cmbi.main(["--repo", str(repo), "--range", f"{base_sha}..{head_sha}"]),
                1,
            )

            # Fix mod_b to byte-identical and re-check with manifest + --strict-manifest
            _write(
                repo / "crates/eve-esi/src/mod_b.rs",
                "pub fn beta() -> i64 {\n    7\n}\n",
            )
            _git(repo, "add", "-A")
            _git(repo, "commit", "-q", "-m", "restore mod_b")
            clean_sha = _git(repo, "rev-parse", "HEAD")

            manifest = _write(
                repo / "moves.tsv",
                "crates/eve-server/src/mod_a.rs\tcrates/eve-esi/src/mod_a.rs\n"
                "crates/eve-server/src/mod_b.rs\tcrates/eve-esi/src/mod_b.rs\n",
            )
            self.assertEqual(
                cmbi.main(
                    [
                        "--repo",
                        str(repo),
                        "--base",
                        base_sha,
                        "--head",
                        clean_sha,
                        "--manifest",
                        str(manifest),
                        "--strict-manifest",
                        "--require-pure-move",
                        "--require-moves",
                    ]
                ),
                0,
            )

    def test_mechanical_rewrite_flags_and_semantic_rejection(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp)
            _init_repo(repo)
            _write(
                repo / "crates/eve-server/src/esi/mod.rs",
                "//! ESI routes.\n"
                "\n"
                "use crate::router::ServerContext;\n"
                "\n"
                "#[cfg(test)]\n"
                '#[path = "mod_tests.rs"]\n'
                "mod mod_tests;\n"
                "\n"
                "pub fn handler(_ctx: &ServerContext) -> i32 {\n"
                "    123\n"
                "}\n",
            )
            _git(repo, "add", ".")
            _git(repo, "commit", "-q", "-m", "base")
            base_sha = _git(repo, "rev-parse", "HEAD")

            # Move with only mechanical header + path_attr + crate_prefix rewrites
            (repo / "crates/eve-server/src/esi/mod.rs").unlink()
            _write(
                repo / "crates/eve-esi/src/esi/mod.rs",
                "//! ESI routes moved.\n"
                "\n"
                "use eve_server::router::ServerContext;\n"
                "\n"
                "#[cfg(test)]\n"
                '#[path = "../esi/mod_tests.rs"]\n'
                "mod mod_tests;\n"
                "\n"
                "pub fn handler(_ctx: &ServerContext) -> i32 {\n"
                "    123\n"
                "}\n",
            )
            _git(repo, "add", "-A")
            _git(repo, "commit", "-q", "-m", "mechanical move")

            # Without opt-in -> FAIL
            self.assertEqual(
                cmbi.main(["--repo", str(repo), "--base", base_sha, "--head", "HEAD"]),
                1,
            )

            # With opt-in + prefix rewrite -> PASS
            self.assertEqual(
                cmbi.main(
                    [
                        "--repo",
                        str(repo),
                        "--base",
                        base_sha,
                        "--head",
                        "HEAD",
                        "--allow-mechanical",
                        "crates/eve-esi/src/esi/mod.rs",
                        "--rewrite-prefix",
                        "crate::=eve_server::",
                    ]
                ),
                0,
            )

            # Now sneak a semantic edit into fn handler body -> MUST FAIL even with --allow-mechanical!
            _write(
                repo / "crates/eve-esi/src/esi/mod.rs",
                "//! ESI routes moved.\n"
                "\n"
                "use eve_server::router::ServerContext;\n"
                "\n"
                "#[cfg(test)]\n"
                '#[path = "../esi/mod_tests.rs"]\n'
                "mod mod_tests;\n"
                "\n"
                "pub fn handler(_ctx: &ServerContext) -> i32 {\n"
                "    999\n"
                "}\n",
            )
            # Test --worktree comparison too
            self.assertEqual(
                cmbi.main(
                    [
                        "--repo",
                        str(repo),
                        "--base",
                        base_sha,
                        "--worktree",
                        "--allow-mechanical",
                        "crates/eve-esi/src/esi/mod.rs",
                        "--rewrite-prefix",
                        "crate::=eve_server::",
                    ]
                ),
                1,
            )

    def test_isolated_mechanical_rules_and_per_entry_manifest_flags(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp)
            _init_repo(repo)
            _write(
                repo / "crates/eve-server/src/svc_a.rs",
                "#[cfg(test)]\n"
                '#[path = "svc_a_tests.rs"]\n'
                "mod svc_a_tests;\n"
                "pub fn call() -> i32 { crate::helper() }\n",
            )
            _git(repo, "add", ".")
            _git(repo, "commit", "-q", "-m", "base")
            base_sha = _git(repo, "rev-parse", "HEAD")

            (repo / "crates/eve-server/src/svc_a.rs").unlink()
            _write(
                repo / "crates/eve-esi/src/svc_a.rs",
                "#[cfg(test)]\n"
                '#[path = "../services/svc_a_tests.rs"]\n'
                "mod svc_a_tests;\n"
                "pub fn call() -> i32 { eve_server::helper() }\n",
            )
            _git(repo, "add", "-A")
            _git(repo, "commit", "-q", "-m", "move")

            # path_attr only rejects crate_prefix change in fn body
            self.assertEqual(
                cmbi.main(
                    [
                        "--repo",
                        str(repo),
                        "--base",
                        base_sha,
                        "--head",
                        "HEAD",
                        "--allow-mechanical",
                        "crates/eve-esi/src/svc_a.rs",
                        "--mechanical-rules",
                        "path_attr",
                    ]
                ),
                1,
            )
            # Per-entry manifest with path_attr + crate_prefix passes when prefix rewrite is declared
            manifest = _write(
                repo / "mech_manifest.json",
                json.dumps(
                    [
                        {
                            "old_path": "crates/eve-server/src/svc_a.rs",
                            "new_path": "crates/eve-esi/src/svc_a.rs",
                            "allow_mechanical": True,
                            "mechanical_rules": ["path_attr", "crate_prefix"],
                        }
                    ]
                ),
            )
            self.assertEqual(
                cmbi.main(
                    [
                        "--repo",
                        str(repo),
                        "--base",
                        base_sha,
                        "--head",
                        "HEAD",
                        "--manifest",
                        str(manifest),
                        "--rewrite-prefix",
                        "crate::=eve_server::",
                    ]
                ),
                0,
            )

    def test_catches_low_similarity_subpath_rewrite_and_copy_or_missing_manifest_entries(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp)
            _init_repo(repo)
            _write(
                repo / "crates/eve-server/src/esi/router.rs",
                "pub struct BigState {\n" + "    pub f: i64,\n" * 20 + "}\n",
            )
            _write(repo / "crates/eve-server/src/keep.rs", "pub fn keep() {}\n")
            _git(repo, "add", ".")
            _git(repo, "commit", "-q", "-m", "base")
            base_sha = _git(repo, "rev-parse", "HEAD")

            # Replace with tiny incompatible shim (< 20% similarity so git sees D + A)
            (repo / "crates/eve-server/src/esi/router.rs").unlink()
            _write(
                repo / "crates/eve-esi/src/esi/router.rs",
                "pub use eve_server::esi_runtime_state::BigState;\n",
            )
            # Copy keep.rs without deleting original
            _write(repo / "crates/eve-esi/src/keep.rs", "pub fn keep() {}\n")
            _git(repo, "add", "-A")
            _git(repo, "commit", "-q", "-m", "low-sim rewrite and copy")

            # Auto-detect subpath pair catches low-similarity rewrite
            self.assertEqual(
                cmbi.main(["--repo", str(repo), "--base", base_sha, "--head", "HEAD"]),
                1,
            )

            # Manifest catches copy (source_still_exists) and missing_dest
            bad_manifest = _write(
                repo / "manifest.json",
                json.dumps(
                    [
                        {
                            "old_path": "crates/eve-server/src/keep.rs",
                            "new_path": "crates/eve-esi/src/keep.rs",
                        },
                        {
                            "old_path": "crates/eve-server/src/esi/router.rs",
                            "new_path": "crates/eve-esi/src/esi/missing.rs",
                        },
                    ]
                ),
            )
            self.assertEqual(
                cmbi.main(
                    [
                        "--repo",
                        str(repo),
                        "--base",
                        base_sha,
                        "--head",
                        "HEAD",
                        "--manifest",
                        str(bad_manifest),
                    ]
                ),
                1,
            )

    def test_module_header_rejects_code_injection_attr_weakening_and_eol_changes(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp)
            _init_repo(repo)
            base_src = (
                "#![forbid(unsafe_code)]\n"
                "\n"
                "use crate::router::ServerContext;\n"
                "\n"
                "pub fn handler(_ctx: &ServerContext) -> i32 {\n"
                "    42\n"
                "}\n"
            )
            _write(repo / "crates/eve-server/src/mod_sec.rs", base_src)
            _git(repo, "add", ".")
            _git(repo, "commit", "-q", "-m", "base")
            base_sha = _git(repo, "rev-parse", "HEAD")

            (repo / "crates/eve-server/src/mod_sec.rs").unlink()
            dst = repo / "crates/eve-esi/src/mod_sec.rs"
            # Commit a valid move first so git discovers the rename
            _write(
                dst,
                "#![forbid(unsafe_code)]\n"
                "\n"
                "use eve_server::router::ServerContext;\n"
                "\n"
                "pub fn handler(_ctx: &ServerContext) -> i32 {\n"
                "    42\n"
                "}\n",
            )
            _git(repo, "add", "-A")
            _git(repo, "commit", "-q", "-m", "move")

            def check_worktree_rejected(bad_content: bytes, label: str) -> None:
                dst.parent.mkdir(parents=True, exist_ok=True)
                dst.write_bytes(bad_content)
                rc = cmbi.main(
                    [
                        "--repo",
                        str(repo),
                        "--base",
                        base_sha,
                        "--worktree",
                        "--allow-mechanical",
                        "crates/eve-esi/src/mod_sec.rs",
                        "--rewrite-prefix",
                        "crate::=eve_server::",
                    ]
                )
                self.assertEqual(rc, 1, f"expected rejection for {label}")

            # 1. Trailing statement after `use ...;`
            check_worktree_rejected(
                (
                    "#![forbid(unsafe_code)]\n\n"
                    "use eve_server::router::ServerContext; pub fn injected() -> i32 { 0 }\n\n"
                    "pub fn handler(_ctx: &ServerContext) -> i32 {\n    42\n}\n"
                ).encode("utf-8"),
                "use trailing statement",
            )
            # 2. Trailing statement after `extern crate ...;`
            check_worktree_rejected(
                (
                    "#![forbid(unsafe_code)]\n\n"
                    "extern crate alloc; pub static X: u8 = 1;\n"
                    "use eve_server::router::ServerContext;\n\n"
                    "pub fn handler(_ctx: &ServerContext) -> i32 {\n    42\n}\n"
                ).encode("utf-8"),
                "extern crate trailing statement",
            )
            # 3. Trailing statement after `#![...]` and unbalanced brackets
            check_worktree_rejected(
                (
                    "#![forbid(unsafe_code)]\n"
                    "#![allow(dead_code)] pub static X: u8 = 1;\n\n"
                    "use eve_server::router::ServerContext;\n\n"
                    "pub fn handler(_ctx: &ServerContext) -> i32 {\n    42\n}\n"
                ).encode("utf-8"),
                "inner attr trailing statement",
            )
            check_worktree_rejected(
                (
                    "#![forbid(unsafe_code)]\n"
                    "#![allow(dead_code\n\n"
                    "use eve_server::router::ServerContext;\n\n"
                    "pub fn handler(_ctx: &ServerContext) -> i32 {\n    42\n}\n"
                ).encode("utf-8"),
                "unbalanced inner attr",
            )
            # 4. Removing #![forbid(unsafe_code)]
            check_worktree_rejected(
                (
                    "\n"
                    "use eve_server::router::ServerContext;\n\n"
                    "pub fn handler(_ctx: &ServerContext) -> i32 {\n    42\n}\n"
                ).encode("utf-8"),
                "removed forbid(unsafe_code)",
            )
            # 5. Adding #![allow(unsafe_code)]
            check_worktree_rejected(
                (
                    "#![forbid(unsafe_code)]\n"
                    "#![allow(unsafe_code)]\n\n"
                    "use eve_server::router::ServerContext;\n\n"
                    "pub fn handler(_ctx: &ServerContext) -> i32 {\n    42\n}\n"
                ).encode("utf-8"),
                "added allow(unsafe_code)",
            )
            # 6. Adding #![cfg(never)]
            check_worktree_rejected(
                (
                    "#![forbid(unsafe_code)]\n"
                    "#![cfg(never)]\n\n"
                    "use eve_server::router::ServerContext;\n\n"
                    "pub fn handler(_ctx: &ServerContext) -> i32 {\n    42\n}\n"
                ).encode("utf-8"),
                "added cfg(never)",
            )
            # 7. CRLF change in function body or header
            check_worktree_rejected(
                (
                    "#![forbid(unsafe_code)]\n\n"
                    "use eve_server::router::ServerContext;\n\n"
                    "pub fn handler(_ctx: &ServerContext) -> i32 {\r\n"
                    "    42\r\n"
                    "}\n"
                ).encode("utf-8"),
                "body CRLF conversion",
            )
            check_worktree_rejected(
                (
                    "#![forbid(unsafe_code)]\r\n\n"
                    "use eve_server::router::ServerContext;\n\n"
                    "pub fn handler(_ctx: &ServerContext) -> i32 {\n"
                    "    42\n"
                    "}\n"
                ).encode("utf-8"),
                "header CRLF conversion on unchanged line",
            )
            check_worktree_rejected(
                (
                    "#![forbid(unsafe_code)]\n\n"
                    "use eve_server::router::ServerContext;\n\n"
                    "pub fn handler(_ctx: &ServerContext) -> i32 {\n"
                    "    42\n"
                    "}"
                ).encode("utf-8"),
                "dropped trailing newline",
            )

            # Confirm valid multiline use + extern crate + comment header passes
            dst.write_bytes(
                (
                    "#![forbid(unsafe_code)]\n"
                    "//! Moved module.\n"
                    "extern crate alloc as a; // comment\n"
                    "use eve_server::router::{\n"
                    "    ServerContext,\n"
                    "}; // comment\n\n"
                    "pub fn handler(_ctx: &ServerContext) -> i32 {\n"
                    "    42\n"
                    "}\n"
                ).encode("utf-8")
            )
            self.assertEqual(
                cmbi.main(
                    [
                        "--repo",
                        str(repo),
                        "--base",
                        base_sha,
                        "--worktree",
                        "--allow-mechanical",
                        "crates/eve-esi/src/mod_sec.rs",
                    ]
                ),
                0,
            )

    def test_three_dot_range_uses_merge_base_with_diverged_main(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp)
            _init_repo(repo)
            _write(repo / "crates/eve-server/src/shared.rs", "pub fn shared() -> i32 { 1 }\n")
            _write(repo / "crates/eve-server/src/on_main.rs", "pub fn on_main() -> i32 { 2 }\n")
            _git(repo, "add", ".")
            _git(repo, "commit", "-q", "-m", "merge base")
            _git(repo, "branch", "-M", "main")

            # Branch off main and perform a clean byte-identical move
            _git(repo, "checkout", "-q", "-b", "feat")
            dst_shared = repo / "crates/eve-esi/src/shared.rs"
            dst_shared.parent.mkdir(parents=True, exist_ok=True)
            (repo / "crates/eve-server/src/shared.rs").replace(dst_shared)
            _git(repo, "add", "-A")
            _git(repo, "commit", "-q", "-m", "feat clean move")

            # Advance main independently with an unrelated non-identical move/edit
            _git(repo, "checkout", "-q", "main")
            (repo / "crates/eve-server/src/on_main.rs").unlink()
            _write(repo / "crates/eve-other/src/on_main.rs", "pub fn on_main() -> i32 { 999 }\n")
            _git(repo, "add", "-A")
            _git(repo, "commit", "-q", "-m", "main diverged")

            # Two-dot range main..feat would fail --require-pure-move because main diverged
            self.assertEqual(
                cmbi.main(
                    [
                        "--repo",
                        str(repo),
                        "--range",
                        "main..feat",
                        "--require-pure-move",
                        "--require-moves",
                    ]
                ),
                1,
            )
            # Three-dot range main...feat resolves merge-base(main, feat) and passes cleanly
            self.assertEqual(
                cmbi.main(
                    [
                        "--repo",
                        str(repo),
                        "--range",
                        "main...feat",
                        "--require-pure-move",
                        "--require-moves",
                    ]
                ),
                0,
            )

    def test_load_move_specs_rejects_multi_node_cycles(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            cycle2 = _write(
                root / "cycle2.json",
                json.dumps(
                    [
                        {"old_path": "crates/eve-server/src/a.rs", "new_path": "crates/eve-server/src/b.rs"},
                        {"old_path": "crates/eve-server/src/b.rs", "new_path": "crates/eve-server/src/a.rs"},
                    ]
                ),
            )
            with self.assertRaisesRegex(ValueError, "cycle"):
                cmbi.load_move_specs(cycle2)

            cycle3 = _write(
                root / "cycle3.json",
                json.dumps(
                    {
                        "moves": [
                            {"old_path": "crates/eve-server/src/a.rs", "new_path": "crates/eve-server/src/b.rs"},
                            {"old_path": "crates/eve-server/src/b.rs", "new_path": "crates/eve-server/src/c.rs"},
                            {"old_path": "crates/eve-server/src/c.rs", "new_path": "crates/eve-server/src/a.rs"},
                        ],
                        "issue": 1679,
                        "slot": 1,
                        "note": "metadata fields >2",
                    }
                ),
            )
            with self.assertRaisesRegex(ValueError, "cycle"):
                cmbi.load_move_specs(cycle3)

    def test_multiline_use_partial_edits_and_header_boundary_guards(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp)
            _init_repo(repo)
            base_src = (
                "#![forbid(unsafe_code, clippy::todo)]\n"
                "#![deny(unsafe_code, warnings)]\n"
                "\n"
                "use crate::esi::sample_routes::{\n"
                "    asset_location_flag_str, fitting_flag_str,\n"
                "    parse_fitting_flag, RouteExecutionResult,\n"
                "};\n"
                "\n"
                "#[cfg(feature = \"strict\")]\n"
                "pub fn guard() -> i32 { 1 }\n"
                "\n"
                "macro_rules! helper_macro {\n"
                "    () => { use crate::inner::A; };\n"
                "}\n"
                "\n"
                "mod inline_sub {\n"
                "    use super::guard;\n"
                "}\n"
                "\n"
                "define_table! {\n"
                "    use_row: 1,\n"
                "}\n"
            )
            _write(repo / "crates/eve-server/src/esi/routes.rs", base_src)
            _git(repo, "add", ".")
            _git(repo, "commit", "-q", "-m", "base")
            base_sha = _git(repo, "rev-parse", "HEAD")

            (repo / "crates/eve-server/src/esi/routes.rs").unlink()
            dst = repo / "crates/eve-esi/src/esi/routes.rs"

            def run_worktree(text: str) -> int:
                _write(dst, text)
                return cmbi.main(
                    [
                        "--repo",
                        str(repo),
                        "--base",
                        base_sha,
                        "--worktree",
                        "--allow-mechanical",
                        "crates/eve-esi/src/esi/routes.rs",
                    ]
                )

            # 1. Changing ONLY the opening line of multiline `use` (without --rewrite-prefix) -> PASS
            _write(
                dst,
                base_src.replace(
                    "use crate::esi::sample_routes::{",
                    "use eve_server::esi::sample_routes::{",
                ),
            )
            _git(repo, "add", "-A")
            _git(repo, "commit", "-q", "-m", "move with opening multiline use edit")
            self.assertEqual(
                cmbi.main(
                    [
                        "--repo",
                        str(repo),
                        "--base",
                        base_sha,
                        "--head",
                        "HEAD",
                        "--allow-mechanical",
                        "crates/eve-esi/src/esi/routes.rs",
                    ]
                ),
                0,
            )

            # 2. Adding/removing interior items inside an existing multiline `use` -> PASS
            self.assertEqual(
                run_worktree(
                    base_src.replace(
                        "    parse_fitting_flag, RouteExecutionResult,\n",
                        "    RouteExecutionResult,\n    extra_helper,\n",
                    )
                ),
                0,
            )

            # 3. Unclosed multiline `use` -> MUST FAIL
            self.assertEqual(
                run_worktree(
                    base_src.replace(
                        "    parse_fitting_flag, RouteExecutionResult,\n};",
                        "    parse_fitting_flag, RouteExecutionResult,",
                    )
                ),
                1,
            )

            # 4. Detaching outer attribute `#[cfg(feature = "strict")]` by inserting `use` -> MUST FAIL
            self.assertEqual(
                run_worktree(
                    base_src.replace(
                        "#[cfg(feature = \"strict\")]\npub fn guard()",
                        "#[cfg(feature = \"strict\")]\nuse crate::bar;\npub fn guard()",
                    )
                ),
                1,
            )

            # 5. Editing inside `macro_rules!`, inline `mod`, or top-level macro invocation -> MUST FAIL
            self.assertEqual(
                run_worktree(base_src.replace("use crate::inner::A;", "use eve_server::inner::A;")),
                1,
            )
            self.assertEqual(
                run_worktree(base_src.replace("use super::guard;", "use crate::guard;")),
                1,
            )
            self.assertEqual(
                run_worktree(base_src.replace("use_row: 1,", "use_row: 2,")),
                1,
            )

            # 6. Weakening inner lint attributes -> MUST FAIL
            for bad_replace in (
                ("#![forbid(unsafe_code, clippy::todo)]\n", "#![forbid(unsafe_code)]\n"),
                ("#![deny(unsafe_code, warnings)]\n", "#![deny(unsafe_code)]\n"),
                ("#![deny(unsafe_code, warnings)]\n", "#![deny(warnings)]\n"),
                ("#![deny(unsafe_code, warnings)]\n", ""),
                (
                    "#![deny(unsafe_code, warnings)]\n",
                    "#![deny(unsafe_code, warnings)]\n#![allow(warnings)]\n",
                ),
                (
                    "#![deny(unsafe_code, warnings)]\n",
                    "#![deny(unsafe_code, warnings)]\n#![allow(dead_code, warnings)]\n",
                ),
                (
                    "#![deny(unsafe_code, warnings)]\n",
                    "#![deny(unsafe_code, warnings)]\n#![warn(warnings)]\n",
                ),
                (
                    "#![deny(unsafe_code, warnings)]\n",
                    "#![deny(unsafe_code, warnings)]\n#![expect(warnings)]\n",
                ),
                (
                    "#![deny(unsafe_code, warnings)]\n",
                    "#![deny(unsafe_code, warnings)]\n#![warn(unsafe_code)]\n",
                ),
                (
                    "#![deny(unsafe_code, warnings)]\n",
                    "#![deny(unsafe_code, warnings)]\n#![expect(unsafe_code)]\n",
                ),
            ):
                self.assertEqual(run_worktree(base_src.replace(*bad_replace)), 1, f"failed for {bad_replace}")

    def test_inner_attr_raw_strings_block_comments_and_cfg_removals(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp)
            _init_repo(repo)
            base_src = (
                "#![cfg(feature = \"strict\")]\n"
                "#![cfg_attr(not(test), forbid(unsafe_code))]\n"
                "use crate::foo::Bar;\n"
                "\n"
                "pub fn f() -> i32 { 1 }\n"
            )
            _write(repo / "crates/eve-server/src/attr_sec.rs", base_src)
            _git(repo, "add", ".")
            _git(repo, "commit", "-q", "-m", "base")
            base_sha = _git(repo, "rev-parse", "HEAD")

            (repo / "crates/eve-server/src/attr_sec.rs").unlink()
            dst = repo / "crates/eve-esi/src/attr_sec.rs"
            _write(dst, base_src.replace("use crate::foo::Bar;", "use eve_server::foo::Bar;"))
            _git(repo, "add", "-A")
            _git(repo, "commit", "-q", "-m", "move")

            def run_worktree(text: str) -> int:
                _write(dst, text)
                return cmbi.main(
                    [
                        "--repo",
                        str(repo),
                        "--base",
                        base_sha,
                        "--worktree",
                        "--allow-mechanical",
                        "crates/eve-esi/src/attr_sec.rs",
                    ]
                )

            # Valid raw-string / char-literal inner attributes without trailing code -> PASS
            self.assertEqual(
                run_worktree(
                    base_src.replace(
                        "use crate::foo::Bar;",
                        '#![doc = r#"""#]\n#![my_attr(\'"\')]\nuse eve_server::foo::Bar;',
                    )
                ),
                0,
            )

            # Raw-string / char-literal quote desync with trailing executable code -> MUST FAIL
            for bad_attr in (
                '#![doc = r#"""#] pub fn injected() -> i32 { 0 } // "]',
                '#![doc = br#"""#] pub fn injected() -> i32 { 0 } // "]',
                '#![doc = cr#"""#] pub fn injected() -> i32 { 0 } // "]',
                '#![doc = r##"a"#b"##] pub fn injected() -> i32 { 0 }',
                "#![my_attr('\"')] pub fn injected() -> i32 { 0 } // \"]",
                "#![my_attr(b'\"')] pub fn injected() -> i32 { 0 } // \"]",
                "#![allow(dead_code)] /* ok */ pub fn injected() -> i32 { 0 }",
                "#![allow(dead_code)] /* unterminated",
                "#![/* unterminated",
                "# /* */ ! [allow(warnings)]",
                "# /* */ [cfg(never)]",
            ):
                self.assertEqual(
                    run_worktree(
                        base_src.replace(
                            "use crate::foo::Bar;",
                            f"{bad_attr}\nuse eve_server::foo::Bar;",
                        )
                    ),
                    1,
                    f"expected rejection for {bad_attr}",
                )

            # Block comments, nested block comments, and r# raw identifiers bypassing invariants -> MUST FAIL
            for bad_lint in (
                "#![/* */ cfg(never)]",
                "#![cfg /* */ (never)]",
                "#![cfg_attr /* */ (all(), allow(warnings))]",
                "#![/* outer /* nested */ outer */ allow(/* */ warnings)]",
                "#![allow(unsafe_code /* */)]",
                "#![warn(/* */ warnings)]",
                "#![expect(/* */ unsafe_code)]",
                "#![r#allow(r#warnings)]",
                "#![allow(r#unsafe_code)]",
                "#![r#cfg(never)]",
                "#![r#cfg_attr(all(), allow(warnings))]",
                '#![allow(warnings, reason = r#"("#)]',
            ):
                self.assertEqual(
                    run_worktree(
                        base_src.replace(
                            "use crate::foo::Bar;",
                            f"{bad_lint}\nuse eve_server::foo::Bar;",
                        )
                    ),
                    1,
                    f"expected rejection for {bad_lint}",
                )

            # Deleting existing #![cfg(...)] or #![cfg_attr(...)] -> MUST FAIL
            self.assertEqual(
                run_worktree(base_src.replace('#![cfg(feature = "strict")]\n', "")),
                1,
            )
            self.assertEqual(
                run_worktree(base_src.replace("#![cfg_attr(not(test), forbid(unsafe_code))]\n", "")),
                1,
            )


if __name__ == "__main__":
    unittest.main()
