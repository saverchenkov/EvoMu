#!/usr/bin/env python3
"""Unit tests for apply_move_manifest.py using temporary fixture directories."""

from __future__ import annotations

import json
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import apply_move_manifest as amm  # noqa: E402


def _write(path: Path, text: str) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")
    return path


class ApplyMoveManifestTests(unittest.TestCase):
    def test_load_manifest_formats_and_validation(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            tsv = _write(
                root / "moves.tsv",
                "# comment\n"
                "\n"
                "./crates/eve-server/src/esi/mod.rs\tcrates/eve-esi/src/esi/mod.rs\tbyte-identical\n"
                "crates/eve-server/src/services/a.rs\tcrates/eve-econ/src/services/a.rs\n",
            )
            self.assertEqual(
                amm.load_manifest(tsv),
                {
                    "crates/eve-server/src/esi/mod.rs": "crates/eve-esi/src/esi/mod.rs",
                    "crates/eve-server/src/services/a.rs": "crates/eve-econ/src/services/a.rs",
                },
            )

            obj_json = _write(
                root / "moves_obj.json",
                json.dumps(
                    {
                        "moves": [
                            {"from": "crates/eve-server/src/a.rs", "to": "crates/eve-esi/src/a.rs"},
                            {"old_path": "crates/eve-server/src/b.rs", "new_path": "crates/eve-esi/src/b.rs"},
                        ]
                    }
                ),
            )
            self.assertEqual(
                amm.load_manifest(obj_json),
                {
                    "crates/eve-server/src/a.rs": "crates/eve-esi/src/a.rs",
                    "crates/eve-server/src/b.rs": "crates/eve-esi/src/b.rs",
                },
            )

            pairs_json = _write(
                root / "moves_pairs.json",
                json.dumps([["crates/eve-server/src/x.rs", "crates/eve-esi/src/x.rs"]]),
            )
            self.assertEqual(
                amm.load_manifest(pairs_json),
                {"crates/eve-server/src/x.rs": "crates/eve-esi/src/x.rs"},
            )

            bad_abs = _write(root / "bad_abs.tsv", "/tmp/a.rs\tcrates/eve-esi/src/a.rs\n")
            with self.assertRaises(ValueError):
                amm.load_manifest(bad_abs)

            bad_dotdot = _write(root / "bad_dotdot.tsv", "../a.rs\tcrates/eve-esi/src/a.rs\n")
            with self.assertRaises(ValueError):
                amm.load_manifest(bad_dotdot)

            bad_dup_dst = _write(
                root / "bad_dup.tsv",
                "crates/eve-server/src/a.rs\tcrates/eve-esi/src/same.rs\n"
                "crates/eve-server/src/b.rs\tcrates/eve-esi/src/same.rs\n",
            )
            with self.assertRaises(ValueError):
                amm.load_manifest(bad_dup_dst)

            bad_conflict = _write(
                root / "bad_conflict.tsv",
                "crates/eve-server/src/a.rs\tcrates/eve-esi/src/one.rs\n"
                "crates/eve-server/src/a.rs\tcrates/eve-esi/src/two.rs\n",
            )
            with self.assertRaises(ValueError):
                amm.load_manifest(bad_conflict)

    def test_simultaneous_chain_and_boundary_safety(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            manifest = _write(
                root / "chain.json",
                json.dumps(
                    {
                        "crates/eve-server/src/a.rs": "crates/eve-server/src/b.rs",
                        "crates/eve-server/src/b.rs": "crates/eve-esi/src/b.rs",
                    }
                ),
            )
            doc = _write(
                root / "PLAN.md",
                "See [a](./crates/eve-server/src/a.rs#L10-L20) and "
                "`../crates/eve-server/src/b.rs:42` and "
                "`crates/eve-server/src/a.rs`.\n"
                "Do not touch `crates/eve-server/src/a.rs.bak` or "
                "`other/crates/eve-server/src/a.rs`.\n",
            )
            rc = amm.main(["--root", str(root), "--manifest", str(manifest)])
            self.assertEqual(rc, 0)
            self.assertEqual(
                doc.read_text(encoding="utf-8"),
                "See [a](./crates/eve-server/src/b.rs#L10-L20) and "
                "`../crates/eve-esi/src/b.rs:42` and "
                "`crates/eve-server/src/b.rs`.\n"
                "Do not touch `crates/eve-server/src/a.rs.bak` or "
                "`other/crates/eve-server/src/a.rs`.\n",
            )

    def test_rewrites_ratchets_catalogues_audit_rows_and_docs_with_check_mode(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            manifest = _write(
                root / "moves.json",
                json.dumps(
                    {
                        "crates/eve-server/src/esi/char_social_routes.rs": "crates/eve-esi/src/esi/char_social_routes.rs",
                        "crates/eve-server/src/services/market_orders.rs": "crates/eve-economy/src/services/market_orders.rs",
                        "crates/eve-server/src/services/old_helper.rs": "crates/eve-server/src/services/new_helper.rs",
                        "crates/eve-server/tests/it/abyssal_deadspace.rs": "crates/eve-it/tests/abyssal_deadspace.rs",
                    }
                ),
            )

            # 1. Legacy server-src-relative + services-relative + client_compat + process_global + test_fixture
            class_ratchet = _write(
                root / "crates/eve-testkit/ratchets/classification_ratchet.json",
                json.dumps(
                    {
                        "version": 2,
                        "rules": {
                            "group_cmp": {
                                "files": {
                                    "esi/char_social_routes.rs": 2,
                                    "services/old_helper.rs": 1,
                                    "services/untouched.rs": 4,
                                }
                            }
                        },
                    },
                    indent=2,
                )
                + "\n",
            )
            qty_ratchet = _write(
                root / "crates/eve-testkit/ratchets/quantity_cast_ratchet.json",
                json.dumps(
                    {
                        "version": 2,
                        "rules": {
                            "clamped_quantity_casts": {
                                "files": {
                                    "market_orders.rs": 3,
                                    "old_helper.rs": 1,
                                }
                            }
                        },
                    },
                    indent=2,
                )
                + "\n",
            )
            compat_ratchet = _write(
                root / "crates/eve-testkit/ratchets/client_compat_ratchet.json",
                json.dumps(
                    {
                        "version": 2,
                        "allowed_it_dispatch_rpc_files": [
                            "abyssal_deadspace.rs",
                            "auth.rs",
                        ],
                    },
                    indent=2,
                )
                + "\n",
            )
            pg_ratchet = _write(
                root / "crates/eve-testkit/ratchets/process_global_ratchet.json",
                json.dumps(
                    {
                        "version": 1,
                        "declarations": [
                            {
                                "crate_name": "eve-db",
                                "rel_file": "cow.rs",
                                "symbol": "OTHER",
                            },
                            {
                                "crate_name": "eve-machonet",
                                "rel_file": "lib.rs",
                                "symbol": "NET",
                            },
                            {
                                "crate_name": "eve-proto",
                                "rel_file": "quasar/registry.rs",
                                "symbol": "REG",
                            },
                            {
                                "crate_name": "eve-server",
                                "rel_file": "esi/char_social_routes.rs",
                                "symbol": "CACHE",
                            },
                        ],
                    },
                    indent=2,
                )
                + "\n",
            )
            tf_ratchet = _write(
                root / "crates/eve-testkit/ratchets/test_fixture_ratchet.json",
                json.dumps(
                    {
                        "version": 2,
                        "patterns": {
                            "discarded_rpc_results": {
                                "files": {
                                    "crates/eve-server/tests/it/abyssal_deadspace.rs": 2,
                                    "crates/eve-server/tests/it/auth.rs": 1,
                                }
                            }
                        },
                    },
                    indent=2,
                )
                + "\n",
            )
            # Custom-formatted untouched JSON must stay byte-identical
            untouched_raw = '{\n  "version": 2, "rpcs": {"authentication.Ping": "Public"}\n}\n'
            untouched_ratchet = _write(
                root / "crates/eve-testkit/ratchets/rpc_negative_matrix_allowlist.json",
                untouched_raw,
            )

            # 2. lock_rank_ratchet.txt
            lock_rank = _write(
                root / "crates/eve-db/lock_rank_ratchet.txt",
                "# header\n"
                "40\t40\tcrates/eve-server/src/services/market_orders.rs::foo::db\n"
                "60\t40\tcrates/eve-server/src/esi/char_social_routes.rs::bar::db\n",
            )

            # 3. Catalogue + audit rows + docs (and .agents/ excluded by default)
            catalogue = _write(
                root / "docs/index/module_catalog.json",
                json.dumps(
                    {
                        "entries": [
                            {"source": "crates/eve-server/src/services/market_orders.rs"},
                            {"client": "eve/client/script/ui/services/market.pyj"},
                        ]
                    },
                    indent=2,
                )
                + "\n",
            )
            task_notes = _write(
                root / "docs/parity/task_notes.json",
                json.dumps(
                    {
                        "crates/eve-server/src/esi/char_social_routes.rs": {"note": "ok"},
                    },
                    indent=2,
                )
                + "\n",
            )
            wiki_doc = _write(
                root / "docs/wiki/esi.md",
                "Handler in [`char_social_routes.rs`](../../crates/eve-server/src/esi/char_social_routes.rs#L12-L30).\n",
            )
            action_status = _write(
                root / "docs/ACTION_PLAN_STATUS.md",
                "Generated path crates/eve-server/src/esi/char_social_routes.rs must stay untouched.\n",
            )
            auditor_rows = _write(
                root / ".agents/skills/evomu-adversarial-review/references/parity/auditor_rows.json",
                json.dumps(
                    {
                        "rows": [
                            {
                                "id": "feat:test",
                                "why_missing": "See crates/eve-server/src/services/market_orders.rs:10",
                            }
                        ]
                    },
                    indent=2,
                )
                + "\n",
            )

            # Snapshot initial text before --check / --dry-run
            before_class = class_ratchet.read_text(encoding="utf-8")
            before_auditor = auditor_rows.read_text(encoding="utf-8")

            # --check must exit 1 and modify NOTHING on disk
            self.assertEqual(amm.main(["--root", str(root), "--manifest", str(manifest), "--check"]), 1)
            self.assertEqual(class_ratchet.read_text(encoding="utf-8"), before_class)
            # --dry-run must exit 0 and modify NOTHING on disk
            self.assertEqual(amm.main(["--root", str(root), "--manifest", str(manifest), "--dry-run"]), 0)
            self.assertEqual(class_ratchet.read_text(encoding="utf-8"), before_class)

            # Apply rewrites (without --include-agents)
            self.assertEqual(amm.main(["--root", str(root), "--manifest", str(manifest)]), 0)

            # Verify --check now exits 0
            self.assertEqual(amm.main(["--root", str(root), "--manifest", str(manifest), "--check"]), 0)

            # Verify each rewritten file
            class_obj = json.loads(class_ratchet.read_text(encoding="utf-8"))
            self.assertEqual(
                list(class_obj["rules"]["group_cmp"]["files"].items()),
                [
                    ("crates/eve-esi/src/esi/char_social_routes.rs", 2),
                    ("services/new_helper.rs", 1),
                    ("services/untouched.rs", 4),
                ],
            )
            qty_obj = json.loads(qty_ratchet.read_text(encoding="utf-8"))
            self.assertEqual(
                list(qty_obj["rules"]["clamped_quantity_casts"]["files"].items()),
                [
                    ("crates/eve-economy/src/services/market_orders.rs", 3),
                    ("new_helper.rs", 1),
                ],
            )
            compat_obj = json.loads(compat_ratchet.read_text(encoding="utf-8"))
            self.assertEqual(
                compat_obj["allowed_it_dispatch_rpc_files"],
                ["auth.rs", "crates/eve-it/tests/abyssal_deadspace.rs"],
            )
            pg_obj = json.loads(pg_ratchet.read_text(encoding="utf-8"))
            self.assertEqual(
                [(d["crate_name"], d["rel_file"], d["symbol"]) for d in pg_obj["declarations"]],
                [
                    ("eve-db", "cow.rs", "OTHER"),
                    ("eve-esi", "esi/char_social_routes.rs", "CACHE"),
                    ("eve-machonet", "lib.rs", "NET"),
                    ("eve-proto", "quasar/registry.rs", "REG"),
                ],
            )

            tf_obj = json.loads(tf_ratchet.read_text(encoding="utf-8"))
            self.assertEqual(
                tf_obj["patterns"]["discarded_rpc_results"]["files"],
                {
                    "crates/eve-it/tests/abyssal_deadspace.rs": 2,
                    "crates/eve-server/tests/it/auth.rs": 1,
                },
            )
            self.assertEqual(untouched_ratchet.read_text(encoding="utf-8"), untouched_raw)
            self.assertEqual(
                lock_rank.read_text(encoding="utf-8"),
                "# header\n"
                "40\t40\tcrates/eve-economy/src/services/market_orders.rs::foo::db\n"
                "60\t40\tcrates/eve-esi/src/esi/char_social_routes.rs::bar::db\n",
            )
            self.assertEqual(
                json.loads(catalogue.read_text(encoding="utf-8")),
                {
                    "entries": [
                        {"source": "crates/eve-economy/src/services/market_orders.rs"},
                        {"client": "eve/client/script/ui/services/market.pyj"},
                    ]
                },
            )
            self.assertEqual(
                json.loads(task_notes.read_text(encoding="utf-8")),
                {"crates/eve-esi/src/esi/char_social_routes.rs": {"note": "ok"}},
            )
            self.assertEqual(
                wiki_doc.read_text(encoding="utf-8"),
                "Handler in [`char_social_routes.rs`](../../crates/eve-esi/src/esi/char_social_routes.rs#L12-L30).\n",
            )
            # Generated docs/ACTION_PLAN_STATUS.md and .agents/... untouched by default
            self.assertIn("crates/eve-server/src/esi/char_social_routes.rs", action_status.read_text(encoding="utf-8"))
            self.assertEqual(auditor_rows.read_text(encoding="utf-8"), before_auditor)

            # With --include-agents, auditor_rows.json is rewritten cleanly
            self.assertEqual(
                amm.main(["--root", str(root), "--manifest", str(manifest), "--include-agents", "--check"]),
                1,
            )
            self.assertEqual(
                amm.main(["--root", str(root), "--manifest", str(manifest), "--include-agents"]),
                0,
            )
            self.assertEqual(
                json.loads(auditor_rows.read_text(encoding="utf-8")),
                {
                    "rows": [
                        {
                            "id": "feat:test",
                            "why_missing": "See crates/eve-economy/src/services/market_orders.rs:10",
                        }
                    ]
                },
            )
            self.assertEqual(
                amm.main(["--root", str(root), "--manifest", str(manifest), "--include-agents", "--check"]),
                0,
            )

    def test_collision_and_repo_relative_mode(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            manifest = _write(
                root / "moves.tsv",
                "crates/eve-server/src/services/a.rs\tcrates/eve-server/src/services/b.rs\n",
            )
            ratchet = _write(
                root / "crates/eve-testkit/ratchets/untyped_user_error_ratchet.json",
                json.dumps(
                    {
                        "version": 2,
                        "files": {
                            "services/a.rs": 1,
                            "services/b.rs": 2,
                        },
                    },
                    indent=2,
                )
                + "\n",
            )
            # Collision must fail loudly with exit 2
            self.assertEqual(amm.main(["--root", str(root), "--manifest", str(manifest)]), 2)

            # Non-colliding --repo-relative promotes rewritten key to repo-relative
            _write(
                ratchet,
                json.dumps({"version": 2, "files": {"services/a.rs": 1}}, indent=2) + "\n",
            )
            self.assertEqual(
                amm.main(["--root", str(root), "--manifest", str(manifest), "--repo-relative"]),
                0,
            )
            self.assertEqual(
                json.loads(ratchet.read_text(encoding="utf-8"))["files"],
                {"crates/eve-server/src/services/b.rs": 1},
            )

    def test_manifest_rejects_multi_node_cycles(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            cycle2_json = _write(
                root / "cycle2.json",
                json.dumps(
                    {
                        "crates/eve-server/src/a.rs": "crates/eve-server/src/b.rs",
                        "crates/eve-server/src/b.rs": "crates/eve-server/src/a.rs",
                    }
                ),
            )
            with self.assertRaisesRegex(ValueError, "cycle"):
                amm.load_manifest(cycle2_json)

            cycle3_tsv = _write(
                root / "cycle3.tsv",
                "crates/eve-server/src/a.rs\tcrates/eve-server/src/b.rs\n"
                "crates/eve-server/src/b.rs\tcrates/eve-server/src/c.rs\n"
                "crates/eve-server/src/c.rs\tcrates/eve-server/src/a.rs\n",
            )
            with self.assertRaisesRegex(ValueError, "cycle"):
                amm.load_manifest(cycle3_tsv)

    def test_process_global_sorting_tiebreakers_and_duplicate_rejection(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            manifest = _write(
                root / "moves.json",
                json.dumps(
                    {
                        "crates/eve-server/src/esi/b.rs": "crates/eve-esi/src/esi/b.rs",
                        "crates/eve-server/src/esi/a.rs": "crates/eve-esi/src/esi/a.rs",
                    }
                ),
            )
            pg = _write(
                root / "crates/eve-testkit/ratchets/process_global_ratchet.json",
                json.dumps(
                    {
                        "version": 1,
                        "declarations": [
                            {"crate_name": "eve-machonet", "rel_file": "z.rs", "symbol": "Z"},
                            {"crate_name": "eve-proto", "rel_file": "a.rs", "symbol": "P"},
                            {"crate_name": "eve-server", "rel_file": "esi/b.rs", "symbol": "B2"},
                            {"crate_name": "eve-server", "rel_file": "esi/b.rs", "symbol": "B1"},
                            {"crate_name": "eve-server", "rel_file": "esi/a.rs", "symbol": "A1"},
                            {"crate_name": "eve-server", "rel_file": "z_keep.rs", "symbol": "K"},
                        ],
                    },
                    indent=2,
                )
                + "\n",
            )
            self.assertEqual(amm.main(["--root", str(root), "--manifest", str(manifest)]), 0)
            decls = json.loads(pg.read_text(encoding="utf-8"))["declarations"]
            self.assertEqual(
                [(d["crate_name"], d["rel_file"], d["symbol"]) for d in decls],
                [
                    ("eve-esi", "esi/a.rs", "A1"),
                    ("eve-esi", "esi/b.rs", "B1"),
                    ("eve-esi", "esi/b.rs", "B2"),
                    ("eve-machonet", "z.rs", "Z"),
                    ("eve-proto", "a.rs", "P"),
                    ("eve-server", "z_keep.rs", "K"),
                ],
            )

            # Duplicate (crate_name, rel_file, symbol) after rewrite must fail loudly
            _write(
                pg,
                json.dumps(
                    {
                        "version": 1,
                        "declarations": [
                            {"crate_name": "eve-esi", "rel_file": "esi/a.rs", "symbol": "DUP"},
                            {"crate_name": "eve-server", "rel_file": "esi/a.rs", "symbol": "DUP"},
                        ],
                    },
                    indent=2,
                )
                + "\n",
            )
            self.assertEqual(amm.main(["--root", str(root), "--manifest", str(manifest)]), 2)

    def test_nested_ratchet_paths_caller_trace_and_chained_rewrites(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            manifest = _write(
                root / "chain_moves.json",
                json.dumps(
                    {
                        "moves": [
                            {
                                "old_path": "crates/eve-server/tests/it/notify_events/a.rs",
                                "new_path": "crates/eve-server/tests/it/notify_events/b.rs",
                            },
                            {
                                "old_path": "crates/eve-server/tests/it/notify_events/b.rs",
                                "new_path": "crates/eve-it/tests/notify_events/b.rs",
                            },
                            {
                                "old_path": "crates/eve-server/tests/it/esi_universe_sov_complete/esi_universe_sov_ext_2.rs",
                                "new_path": "crates/eve-it/tests/esi_universe_sov_complete/esi_universe_sov_ext_2.rs",
                            },
                            {
                                "old_path": "crates/eve-server/src/services/sub/one.rs",
                                "new_path": "crates/eve-server/src/services/sub/two.rs",
                            },
                            {
                                "old_path": "crates/eve-server/src/services/sub/two.rs",
                                "new_path": "crates/eve-econ/src/services/sub/two.rs",
                            },
                        ],
                        "issue": 1679,
                        "slot": 1,
                        "extra_meta": "verify >2 metadata fields",
                    }
                ),
            )
            compat = _write(
                root / "crates/eve-testkit/ratchets/client_compat_ratchet.json",
                json.dumps(
                    {
                        "version": 2,
                        "counters": {
                            "service_caller_trace_params": {
                                "crates/eve-server/src/services/sub/one.rs": 1,
                                "crates/eve-server/src/services/sub/two.rs": 2,
                            }
                        },
                        "allowed_service_caller_trace_files": [
                            "crates/eve-server/src/services/sub/one.rs",
                            "services/sub/two.rs",
                        ],
                        "allowed_it_dispatch_rpc_files": [
                            "esi_universe_sov_complete/esi_universe_sov_ext_2.rs",
                            "notify_events/a.rs",
                            "notify_events/b.rs",
                        ],
                    },
                    indent=2,
                )
                + "\n",
            )
            qty = _write(
                root / "crates/eve-testkit/ratchets/quantity_cast_ratchet.json",
                json.dumps(
                    {
                        "version": 2,
                        "description": "See crates/eve-server/src/services/sub/one.rs",
                        "rules": {
                            "clamped_quantity_casts": {
                                "files": {
                                    "sub/one.rs": 4,
                                    "sub/two.rs": 5,
                                }
                            }
                        },
                    },
                    indent=2,
                )
                + "\n",
            )
            self.assertEqual(amm.main(["--root", str(root), "--manifest", str(manifest)]), 0)
            compat_obj = json.loads(compat.read_text(encoding="utf-8"))
            self.assertEqual(
                compat_obj["allowed_it_dispatch_rpc_files"],
                [
                    "crates/eve-it/tests/esi_universe_sov_complete/esi_universe_sov_ext_2.rs",
                    "crates/eve-it/tests/notify_events/b.rs",
                    "notify_events/b.rs",
                ],
            )
            self.assertEqual(
                compat_obj["allowed_service_caller_trace_files"],
                [
                    "crates/eve-econ/src/services/sub/two.rs",
                    "crates/eve-server/src/services/sub/two.rs",
                ],
            )
            self.assertEqual(
                compat_obj["counters"]["service_caller_trace_params"],
                {
                    "crates/eve-econ/src/services/sub/two.rs": 2,
                    "crates/eve-server/src/services/sub/two.rs": 1,
                },
            )
            qty_obj = json.loads(qty.read_text(encoding="utf-8"))
            self.assertEqual(
                qty_obj["rules"]["clamped_quantity_casts"]["files"],
                {
                    "crates/eve-econ/src/services/sub/two.rs": 5,
                    "sub/two.rs": 4,
                },
            )
            self.assertEqual(qty_obj["description"], "See crates/eve-server/src/services/sub/two.rs")

            # Also verify --repo-relative on a fresh chained services_rel file does not double-rewrite
            _write(
                qty,
                json.dumps(
                    {
                        "version": 2,
                        "rules": {
                            "clamped_quantity_casts": {
                                "files": {
                                    "sub/one.rs": 4,
                                    "sub/two.rs": 5,
                                }
                            }
                        },
                    },
                    indent=2,
                )
                + "\n",
            )
            self.assertEqual(
                amm.main(
                    [
                        "--root",
                        str(root),
                        "--manifest",
                        str(manifest),
                        "--targets",
                        str(qty),
                        "--repo-relative",
                    ]
                ),
                0,
            )
            self.assertEqual(
                json.loads(qty.read_text(encoding="utf-8"))["rules"]["clamped_quantity_casts"]["files"],
                {
                    "crates/eve-econ/src/services/sub/two.rs": 5,
                    "crates/eve-server/src/services/sub/two.rs": 4,
                },
            )

    def test_lock_rank_ratchet_numeric_sort_and_duplicate_rejection(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            manifest = _write(
                root / "moves.tsv",
                "crates/eve-server/src/a.rs\tcrates/eve-esi/src/a.rs\n",
            )
            lock_rank = _write(
                root / "crates/eve-db/lock_rank_ratchet.txt",
                "# header\n"
                "10\t5\tcrates/eve-server/src/z.rs::f::db\n"
                "5\t5\tcrates/eve-server/src/a.rs::f::db\n",
            )
            self.assertEqual(amm.main(["--root", str(root), "--manifest", str(manifest)]), 0)
            self.assertEqual(
                lock_rank.read_text(encoding="utf-8"),
                "# header\n"
                "5\t5\tcrates/eve-esi/src/a.rs::f::db\n"
                "10\t5\tcrates/eve-server/src/z.rs::f::db\n",
            )
            _write(
                lock_rank,
                "# header\n"
                "5\t5\tcrates/eve-esi/src/a.rs::f::db\n"
                "5\t5\tcrates/eve-server/src/a.rs::f::db\n",
            )
            self.assertEqual(amm.main(["--root", str(root), "--manifest", str(manifest)]), 2)

    def test_move_to_eve_server_it_preserves_bare_compat_keys_and_rewrites_test_fixture(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            manifest = _write(
                root / "move_to_it_crate.json",
                json.dumps(
                    {
                        "crates/eve-server/tests/it/foo.rs": "crates/eve-server-it/tests/it/foo.rs",
                        "crates/eve-server/tests/it/nested/bar.rs": "crates/eve-server-it/tests/it/nested/bar.rs",
                    }
                ),
            )
            compat_raw = (
                json.dumps(
                    {
                        "version": 2,
                        "allowed_it_dispatch_rpc_files": [
                            "foo.rs",
                            "nested/bar.rs",
                            "untouched.rs",
                        ],
                    },
                    indent=2,
                )
                + "\n"
            )
            compat = _write(root / "crates/eve-testkit/ratchets/client_compat_ratchet.json", compat_raw)
            tf = _write(
                root / "crates/eve-testkit/ratchets/test_fixture_ratchet.json",
                json.dumps(
                    {
                        "version": 2,
                        "patterns": {
                            "discarded_rpc_results": {
                                "files": {
                                    "crates/eve-server/tests/it/foo.rs": 3,
                                    "crates/eve-server/tests/it/nested/bar.rs": 2,
                                    "crates/eve-server/tests/it/untouched.rs": 1,
                                }
                            }
                        },
                    },
                    indent=2,
                )
                + "\n",
            )

            self.assertEqual(amm.main(["--root", str(root), "--manifest", str(manifest), "--check"]), 1)
            self.assertEqual(amm.main(["--root", str(root), "--manifest", str(manifest)]), 0)
            self.assertEqual(amm.main(["--root", str(root), "--manifest", str(manifest), "--check"]), 0)

            # Bare <file>.rs keys preserved untouched in client_compat_ratchet.json
            self.assertEqual(compat.read_text(encoding="utf-8"), compat_raw)
            compat_obj = json.loads(compat.read_text(encoding="utf-8"))
            self.assertEqual(
                compat_obj["allowed_it_dispatch_rpc_files"],
                ["foo.rs", "nested/bar.rs", "untouched.rs"],
            )

            # Full repo-relative paths rewritten in test_fixture_ratchet.json
            tf_obj = json.loads(tf.read_text(encoding="utf-8"))
            self.assertEqual(
                tf_obj["patterns"]["discarded_rpc_results"]["files"],
                {
                    "crates/eve-server-it/tests/it/foo.rs": 3,
                    "crates/eve-server-it/tests/it/nested/bar.rs": 2,
                    "crates/eve-server/tests/it/untouched.rs": 1,
                },
            )

            # Subsequent rename inside crates/eve-server-it/tests/it/ also preserves bare key format
            rename_manifest = _write(
                root / "rename_inside_it.json",
                json.dumps(
                    {
                        "crates/eve-server-it/tests/it/foo.rs": "crates/eve-server-it/tests/it/foo_renamed.rs",
                    }
                ),
            )
            self.assertEqual(amm.main(["--root", str(root), "--manifest", str(rename_manifest)]), 0)
            compat_obj2 = json.loads(compat.read_text(encoding="utf-8"))
            self.assertEqual(
                compat_obj2["allowed_it_dispatch_rpc_files"],
                ["foo_renamed.rs", "nested/bar.rs", "untouched.rs"],
            )
            tf_obj2 = json.loads(tf.read_text(encoding="utf-8"))
            self.assertEqual(
                tf_obj2["patterns"]["discarded_rpc_results"]["files"],
                {
                    "crates/eve-server-it/tests/it/foo_renamed.rs": 3,
                    "crates/eve-server-it/tests/it/nested/bar.rs": 2,
                    "crates/eve-server/tests/it/untouched.rs": 1,
                },
            )


if __name__ == "__main__":
    unittest.main()
