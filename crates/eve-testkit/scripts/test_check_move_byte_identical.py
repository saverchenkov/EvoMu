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
            (repo / "crates/eve-server/src/mod_a.rs").rename(
                _write(repo / "crates/eve-esi/src/mod_a.rs", "").with_suffix(".rs")
            )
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


if __name__ == "__main__":
    unittest.main()
