#!/usr/bin/env python3
"""Comprehensive unit & mocked E2E tests for tools/client-harness/multi_client_stress.py."""

from __future__ import annotations

import builtins
import contextlib
import io
import json
import os
from pathlib import Path
import sqlite3
import sys
import tempfile
import threading
import types
from typing import Any, Dict, List, Optional, Set, Tuple
import unittest
from unittest import mock

HARNESS_DIR = Path(__file__).resolve().parent
if str(HARNESS_DIR) not in sys.path:
    sys.path.insert(0, str(HARNESS_DIR))

import multi_client_stress as mcs  # noqa: E402


def _create_test_world_sqlite(db_path: Path) -> None:
    """Create minimal schema matching crates/eve-db/src/sqlite_store/schema.rs."""
    conn = sqlite3.connect(str(db_path))
    try:
        conn.executescript(
            """
            CREATE TABLE IF NOT EXISTS characters (
                character_id INTEGER PRIMARY KEY,
                user_id INTEGER NOT NULL,
                name TEXT NOT NULL,
                balance_cents INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS items (
                item_id INTEGER PRIMARY KEY,
                type_id INTEGER NOT NULL,
                owner_id INTEGER NOT NULL,
                location_id INTEGER NOT NULL,
                flag INTEGER NOT NULL,
                quantity INTEGER NOT NULL,
                singleton INTEGER NOT NULL DEFAULT 0
            );
            CREATE TABLE IF NOT EXISTS market_orders (
                order_id INTEGER PRIMARY KEY,
                owner_id INTEGER NOT NULL,
                station_id INTEGER NOT NULL,
                region_id INTEGER NOT NULL,
                type_id INTEGER NOT NULL,
                is_bid INTEGER NOT NULL,
                price_cents INTEGER NOT NULL,
                vol_entered INTEGER NOT NULL,
                vol_remaining INTEGER NOT NULL,
                min_volume INTEGER NOT NULL DEFAULT 1,
                is_npc INTEGER NOT NULL DEFAULT 0,
                escrow_cents INTEGER NOT NULL DEFAULT 0
            );
            CREATE TABLE IF NOT EXISTS wallet_journal (
                seq_idx INTEGER PRIMARY KEY AUTOINCREMENT,
                entry_id INTEGER NOT NULL,
                character_id INTEGER NOT NULL,
                entry_type TEXT NOT NULL,
                amount_cents INTEGER NOT NULL,
                balance_after_cents INTEGER NOT NULL,
                reason TEXT NOT NULL
            );
            """
        )
        conn.commit()
    finally:
        conn.close()


class _FakeSharedWorld:
    """Thread-safe simulated eve-server world + SQLite backing for E2E orchestrator tests."""

    def __init__(self, specs: list, world_db_path: Path, starter_item_qty: int = 5000) -> None:
        self.lock = threading.Lock()
        self.world_db_path = world_db_path
        _create_test_world_sqlite(world_db_path)
        self.next_order_id = 800000
        self.next_item_id = 600000
        self.next_fleet_id = 5000
        self.next_mail_id = 9000
        self.next_trade_id = 7000
        self.next_entry_id = 100
        self.tick_seq = 1
        self.sessions: Dict[str, Dict[str, Any]] = {}
        self.balances_cents: Dict[int, int] = {}
        self.items_by_char: Dict[int, Dict[int, int]] = {}
        self.orders: Dict[int, Dict[str, Any]] = {}
        self.journal: List[Dict[str, Any]] = []
        self.trades: Dict[int, Dict[str, Any]] = {}
        self.chat_members: Set[int] = set()
        self.chat_messages: List[Tuple[int, str]] = []
        self.fleet_members: Dict[int, Set[int]] = {}
        self.mails: Dict[int, Dict[str, Any]] = {}
        self.specs_by_user = {s.username: s for s in specs}
        for idx, s in enumerate(specs, start=1):
            cid = 91000000 + idx
            self.balances_cents[cid] = mcs.isk_to_cents(s.initial_balance_isk)
            self.items_by_char[cid] = {}
        self._flush_sqlite()

    def _flush_sqlite(self) -> None:
        conn = sqlite3.connect(str(self.world_db_path))
        try:
            conn.execute("DELETE FROM characters")
            conn.execute("DELETE FROM items")
            conn.execute("DELETE FROM market_orders")
            conn.execute("DELETE FROM wallet_journal")
            for idx, (user, spec) in enumerate(sorted(self.specs_by_user.items()), start=1):
                cid = 91000000 + idx
                conn.execute(
                    "INSERT INTO characters (character_id, user_id, name, balance_cents) VALUES (?, ?, ?, ?)",
                    (cid, idx, spec.character_name, self.balances_cents[cid]),
                )
            iid = 1
            for cid, tmap in self.items_by_char.items():
                for tid, qty in tmap.items():
                    if qty > 0:
                        conn.execute(
                            "INSERT INTO items (item_id, type_id, owner_id, location_id, flag, quantity, singleton) "
                            "VALUES (?, ?, ?, ?, 4, ?, 0)",
                            (iid, tid, cid, mcs.JITA_STATION_ID, qty),
                        )
                        iid += 1
            for oid, o in self.orders.items():
                if o["vol_remaining"] > 0:
                    conn.execute(
                        "INSERT INTO market_orders (order_id, owner_id, station_id, region_id, type_id, is_bid, "
                        "price_cents, vol_entered, vol_remaining, min_volume, is_npc, escrow_cents) "
                        "VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 1, 0, ?)",
                        (
                            oid,
                            o["owner_id"],
                            mcs.JITA_STATION_ID,
                            mcs.JITA_REGION_ID,
                            o["type_id"],
                            1 if o["bid"] else 0,
                            o["price_cents"],
                            o["vol_entered"],
                            o["vol_remaining"],
                            o["escrow_cents"],
                        ),
                    )
            for seq, j in enumerate(self.journal, start=1):
                conn.execute(
                    "INSERT INTO wallet_journal (seq_idx, entry_id, character_id, entry_type, amount_cents, balance_after_cents, reason) "
                    "VALUES (?, ?, ?, ?, ?, ?, ?)",
                    (seq, j["entry_id"], j["character_id"], j["entry_type"], j["amount_cents"], j["balance_after_cents"], j["reason"]),
                )
            conn.commit()
        finally:
            conn.close()

    def _record_journal(self, cid: int, entry_type: str, amount_cents: int, reason: str) -> None:
        self.next_entry_id += 1
        self.journal.append(
            {
                "entry_id": self.next_entry_id,
                "character_id": cid,
                "entry_type": entry_type,
                "amount_cents": amount_cents,
                "balance_after_cents": self.balances_cents[cid],
                "reason": reason,
            }
        )


class _FakeClientHandle:
    """Simulates a real EVE.app worker connected to _FakeSharedWorld."""

    def __init__(self, spec: mcs.WorkerSpec, world: _FakeSharedWorld, *, unexpected_drop: bool = False) -> None:
        self.spec = spec
        self.world = world
        self.worker_id = spec.worker_id
        self.alive = True
        self.killed_intentionally = False
        self.unexpected_drop = unexpected_drop
        self.call_count = 0
        self.char_id = 91000000 + spec.worker_index
        self.ship_id = 100000000 + spec.worker_index
        self.in_space = False
        self.solar_system_id = mcs.JITA_SYSTEM_ID
        self.station_id = mcs.JITA_STATION_ID
        self.guard_hits: list = []
        with world.lock:
            world.sessions[self.worker_id] = {
                "char_id": self.char_id,
                "ship_id": self.ship_id,
                "solar_system_id": self.solar_system_id,
                "in_space": False,
                "bound_objects": 6,
            }

    def is_alive(self) -> bool:
        return self.alive

    def returncode(self):
        return None if self.alive else -9

    def kill_abrupt(self) -> None:
        self.killed_intentionally = True
        self.alive = False
        with self.world.lock:
            self.world.sessions.pop(self.worker_id, None)

    def shutdown_graceful(self, timeout: float = 10.0) -> None:
        self.alive = False
        with self.world.lock:
            self.world.sessions.pop(self.worker_id, None)

    def call(
        self,
        method: str,
        params: Optional[Dict[str, Any]] = None,
        timeout: float = 30.0,
    ) -> Dict[str, Any]:
        mcs.assert_no_time_warp_action(method, params)
        params = params or {}
        self.call_count += 1
        if self.unexpected_drop and self.call_count >= 4:
            self.alive = False
            raise RuntimeError("Simulated unexpected non-killed client drop")
        if not self.alive:
            raise RuntimeError("Client already dead")

        w = self.world
        with w.lock:
            if method == "bootstrap_session":
                return {"ok": True, "result": {"char_id": self.char_id}}

            if method == "stress_session_info":
                return {
                    "ok": True,
                    "result": {
                        "char_id": self.char_id,
                        "solar_system_id": self.solar_system_id,
                        "station_id": 0 if self.in_space else self.station_id,
                        "ship_id": self.ship_id,
                        "bound_objects_count": 6 if not self.in_space else 11,
                    },
                }

            if method == "stress_setup_items":
                tid = int(params.get("type_id", 34))
                qty = int(params.get("quantity", 5000))
                w.items_by_char[self.char_id][tid] = w.items_by_char[self.char_id].get(tid, 0) + qty
                return {"ok": True, "result": {"type_id": tid, "quantity": qty}}

            if method == "stress_snapshot_state":
                orders_out = [
                    {
                        "order_id": oid,
                        "type_id": o["type_id"],
                        "bid": o["bid"],
                        "price_cents": o["price_cents"],
                        "vol_remaining": o["vol_remaining"],
                        "escrow_cents": o["escrow_cents"],
                    }
                    for oid, o in w.orders.items()
                    if o["owner_id"] == self.char_id and o["vol_remaining"] > 0
                ]
                return {
                    "ok": True,
                    "result": {
                        "char_id": self.char_id,
                        "balance_cents": w.balances_cents[self.char_id],
                        "balance_isk": mcs.cents_to_isk(w.balances_cents[self.char_id]),
                        "orders": orders_out,
                        "items_by_type": {str(k): v for k, v in w.items_by_char[self.char_id].items()},
                    },
                }

            if method == "get_guard_hits":
                return {
                    "ok": True,
                    "result": {
                        "guard_hits": list(self.guard_hits),
                        "guard_summary": {
                            "guard_hits_count": len(self.guard_hits),
                            "server_caused_guard_hits": 0,
                            "harness_workaround_hits": 0,
                            "client_guards_off": True,
                        },
                        "cumulative_summary": {
                            "guard_hits_count": len(self.guard_hits),
                            "server_caused_guard_hits": 0,
                            "harness_workaround_hits": 0,
                            "client_guards_off": True,
                        },
                    },
                }

            if method == "get_state":
                peer_balls = [
                    {"item_id": sess["ship_id"]}
                    for wid, sess in w.sessions.items()
                    if wid != self.worker_id and sess.get("in_space") and sess.get("solar_system_id") == self.solar_system_id
                ]
                return {
                    "ok": True,
                    "state": {
                        "solar_system_id": self.solar_system_id,
                        "station_id": 0 if self.in_space else self.station_id,
                        "nearby_balls": peer_balls,
                    },
                }

            if method == "execute_action":
                act = params.get("action") or {}
                atype = act.get("type")
                if atype == "undock":
                    self.in_space = True
                    w.sessions[self.worker_id]["in_space"] = True
                elif atype == "dock":
                    self.in_space = False
                    self.station_id = int(act.get("station_id") or mcs.JITA_STATION_ID)
                    w.sessions[self.worker_id]["in_space"] = False
                elif atype == "jump_gate":
                    dest = int(act.get("destination_system_id") or (mcs.PERIMETER_SYSTEM_ID if self.solar_system_id == mcs.JITA_SYSTEM_ID else mcs.JITA_SYSTEM_ID))
                    self.solar_system_id = dest
                    w.sessions[self.worker_id]["solar_system_id"] = dest
                return {"ok": True, "action_result": {"ok": True, "type": atype}}

            if method == "stress_market_order":
                op = params.get("op")
                tid = int(params.get("type_id", 34))
                price_cents = mcs.isk_to_cents(float(params.get("price", 10.0)))
                qty = int(params.get("quantity", 10))
                if op == "buy":
                    escrow = price_cents * qty
                    broker = max(1, (escrow * 3) // 100)
                    if w.balances_cents[self.char_id] >= escrow + broker:
                        w.balances_cents[self.char_id] -= escrow + broker
                        w._record_journal(self.char_id, "MarketBrokerFee", -broker, "Broker fee")
                        w.next_order_id += 1
                        oid = w.next_order_id
                        # Check crossing resting sell orders cleanly with exact conservation.
                        rem = qty
                        for ask_id, ask in sorted(w.orders.items()):
                            if not ask["bid"] and ask["type_id"] == tid and ask["vol_remaining"] > 0 and ask["price_cents"] <= price_cents:
                                fill = min(rem, ask["vol_remaining"])
                                fill_gross = fill * ask["price_cents"]
                                tax = (fill_gross * 4) // 100
                                ask["vol_remaining"] -= fill
                                rem -= fill
                                w.items_by_char[self.char_id][tid] = w.items_by_char[self.char_id].get(tid, 0) + fill
                                w.balances_cents[ask["owner_id"]] += fill_gross - tax
                                w._record_journal(ask["owner_id"], "TransactionTax", -tax, "Sales tax")
                                refund = fill * (price_cents - ask["price_cents"])
                                w.balances_cents[self.char_id] += refund
                                escrow -= fill * price_cents
                                if rem == 0:
                                    break
                        if rem > 0:
                            w.orders[oid] = {
                                "owner_id": self.char_id,
                                "type_id": tid,
                                "bid": True,
                                "price_cents": price_cents,
                                "vol_entered": qty,
                                "vol_remaining": rem,
                                "escrow_cents": rem * price_cents,
                            }
                        return {"ok": True, "result": {"op": "buy", "order_id": oid}}
                elif op == "sell":
                    avail = w.items_by_char[self.char_id].get(tid, 0)
                    sell_qty = min(qty, avail)
                    if sell_qty > 0:
                        gross = sell_qty * price_cents
                        broker = max(1, (gross * 3) // 100)
                        if w.balances_cents[self.char_id] >= broker:
                            w.items_by_char[self.char_id][tid] -= sell_qty
                            w.balances_cents[self.char_id] -= broker
                            w._record_journal(self.char_id, "MarketBrokerFee", -broker, "Broker fee")
                            w.next_order_id += 1
                            oid = w.next_order_id
                            w.orders[oid] = {
                                "owner_id": self.char_id,
                                "type_id": tid,
                                "bid": False,
                                "price_cents": price_cents,
                                "vol_entered": sell_qty,
                                "vol_remaining": sell_qty,
                                "escrow_cents": 0,
                            }
                            return {"ok": True, "result": {"op": "sell", "order_id": oid}}
                elif op == "modify":
                    for oid, o in w.orders.items():
                        if o["owner_id"] == self.char_id and o["type_id"] == tid and o["vol_remaining"] > 0:
                            if not o["bid"]:
                                o["price_cents"] = price_cents
                            return {"ok": True, "result": {"op": "modify", "order_id": oid}}
                    return {"ok": True, "result": {"op": "modify", "skipped": "no_open_order"}}
                elif op == "cancel":
                    for oid, o in list(w.orders.items()):
                        if o["owner_id"] == self.char_id and o["vol_remaining"] > 0:
                            if o["bid"]:
                                w.balances_cents[self.char_id] += o["escrow_cents"]
                                o["escrow_cents"] = 0
                            else:
                                w.items_by_char[self.char_id][o["type_id"]] = (
                                    w.items_by_char[self.char_id].get(o["type_id"], 0) + o["vol_remaining"]
                                )
                            o["vol_remaining"] = 0
                            return {"ok": True, "result": {"op": "cancel", "order_id": oid}}
                    return {"ok": True, "result": {"op": "cancel", "skipped": "no_open_order"}}
                return {"ok": True, "result": {"op": op}}

            if method == "stress_give_cash":
                to_cid = int(params["target_char_id"])
                amt_cents = mcs.isk_to_cents(float(params["amount_isk"]))
                if w.balances_cents[self.char_id] >= amt_cents:
                    w.balances_cents[self.char_id] -= amt_cents
                    w.balances_cents[to_cid] += amt_cents
                return {"ok": True, "result": {"to": to_cid}}

            if method == "stress_trade_items":
                role = params.get("role")
                tid = int(params.get("type_id", 34))
                if role == "initiate":
                    w.next_trade_id += 1
                    tr_id = w.next_trade_id
                    partner = int(params["partner_char_id"])
                    offer_cents = mcs.isk_to_cents(float(params.get("offer_isk", 0.0)))
                    has_item = w.items_by_char[self.char_id].get(tid, 0) > 0
                    qty = 1 if has_item else 0
                    if qty > 0:
                        w.items_by_char[self.char_id][tid] -= qty
                    if w.balances_cents[self.char_id] >= offer_cents:
                        w.balances_cents[self.char_id] -= offer_cents
                    else:
                        offer_cents = 0
                    w.trades[tr_id] = {
                        "from": self.char_id,
                        "to": partner,
                        "type_id": tid,
                        "qty": qty,
                        "cents": offer_cents,
                    }
                    return {"ok": True, "result": {"trade_id": tr_id}}
                tr_id = int(params["trade_id"])
                tr = w.trades.pop(tr_id, None)
                if tr is not None:
                    w.items_by_char[tr["to"]][tr["type_id"]] = (
                        w.items_by_char[tr["to"]].get(tr["type_id"], 0) + tr["qty"]
                    )
                    w.balances_cents[tr["to"]] += tr["cents"]
                return {"ok": True, "result": {"trade_id": tr_id, "completed": True}}

            if method == "stress_chat_op":
                op = params.get("op")
                if op == "resync":
                    w.chat_members.add(self.char_id)
                elif op == "send":
                    w.chat_messages.append((self.char_id, str(params.get("message", ""))))
                return {"ok": True, "result": {"member_count": len(w.chat_members), "sent": True}}

            if method == "stress_fleet_op":
                op = params.get("op")
                if op == "create":
                    w.next_fleet_id += 1
                    w.fleet_members[w.next_fleet_id] = {self.char_id}
                    return {"ok": True, "result": {"fleet_id": w.next_fleet_id}}
                if op == "accept":
                    fid = int(params["fleet_id"])
                    w.fleet_members.setdefault(fid, set()).add(self.char_id)
                return {"ok": True, "result": {"ok": True}}

            if method == "stress_mail_op":
                op = params.get("op")
                if op == "send":
                    w.next_mail_id += 1
                    mid = w.next_mail_id
                    w.mails[mid] = {"subject": params.get("subject"), "body": params.get("body")}
                    return {"ok": True, "result": {"mail_id": mid}}
                mid = int(params["mail_id"])
                return {"ok": True, "result": {"mail_id": mid, "has_body": mid in w.mails}}

        return {"ok": True, "result": {}}


class _FakeServerHandle:
    def __init__(self, world: _FakeSharedWorld, ports: mcs.StressPortSet, server_log: Path, lifecycle_dir: Path) -> None:
        self.world = world
        self.ports = ports
        self.server_log = server_log
        self.lifecycle_dir = lifecycle_dir
        self.world_db_path = world.world_db_path
        self.alive = True
        lifecycle_dir.mkdir(parents=True, exist_ok=True)
        server_log.write_text("INFO eve_server booted for multi_client_stress\n", encoding="utf-8")

    def pid(self) -> int:
        return 424242

    def is_alive(self) -> bool:
        return self.alive

    def read_rss_bytes(self) -> int:
        with self.world.lock:
            n = len(self.world.sessions)
        return (160 + 4 * n) * 1024 * 1024

    def fetch_ops(self, timeout: float = 2.5) -> dict:
        with self.world.lock:
            self.world.tick_seq += 1
            active_sessions = len(self.world.sessions)
            bound_total = sum(s.get("bound_objects", 0) for s in self.world.sessions.values())
            return {
                "gm_mode": True,
                "per_system_sessions": [{"solar_system_id": mcs.JITA_SYSTEM_ID, "session_count": active_sessions}],
                "last_ticks": [
                    {
                        "tick_seq": self.world.tick_seq,
                        "timestamp_unix": 1700000000,
                        "duration_ms": 8 + active_sessions,
                        "lateness_ms": 0,
                        "active_systems": 2,
                    }
                ],
                "latency_histograms": {
                    "total_calls": self.world.tick_seq * 5,
                    "overall_p99_micros": 14500,
                    "overall_p99_ms": 14.5,
                    "methods": [
                        {
                            "service": "marketProxy",
                            "method": "PlaceBuyOrder",
                            "count": 12,
                            "min_micros": 1200,
                            "p50_micros": 4200,
                            "p95_micros": 11000,
                            "p99_micros": 14500,
                            "max_micros": 16000,
                            "avg_micros": 4800,
                        }
                    ],
                },
                "sequencer": {
                    "dropped_dependent_notifications_total": 0,
                    "invariant_violations_total": 0,
                },
                "bound_objects_count": bound_total,
            }

    def fetch_status(self, timeout: float = 2.5) -> dict:
        with self.world.lock:
            return {"players": len(self.world.sessions)}

    def stop(self, timeout: float = 15.0) -> int:
        with self.world.lock:
            self.world._flush_sqlite()
        self.alive = False
        return 0


class MultiClientStressTests(unittest.TestCase):
    def test_cli_parse_args_valid_bounds_and_flags(self):
        cfg4 = mcs.parse_args(["--clients", "4", "--duration", "420", "--dry-run"])
        self.assertEqual(cfg4.clients, 4)
        self.assertEqual(cfg4.duration_sec, 420.0)
        self.assertTrue(cfg4.dry_run)
        self.assertTrue(cfg4.cleanup_stage)
        self.assertTrue(cfg4.cleanup_profiles)

        cfg8 = mcs.parse_args(
            ["--clients", "8", "--no-cleanup-stage", "--no-cleanup-profiles", "--silent", "--churn-interval", "0"]
        )
        self.assertEqual(cfg8.clients, 8)
        self.assertFalse(cfg8.cleanup_stage)
        self.assertFalse(cfg8.cleanup_profiles)
        self.assertTrue(cfg8.silent)
        self.assertEqual(cfg8.churn_interval_sec, 0.0)

        for bad_clients in ("0", "2", "3", "9", "16"):
            with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
                mcs.parse_args(["--clients", bad_clients])

        with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
            mcs.parse_args(["--duration", "0"])

    def test_worker_provisioning_isolation_and_profile_cleanup_4_and_8_clients(self):
        for n_clients in (4, 8):
            with tempfile.TemporaryDirectory() as tmp:
                tmp_path = Path(tmp)
                out_dir = tmp_path / "out"
                stage_root = tmp_path / "stage_root"
                fake_app_support = tmp_path / "CCP_EVE"
                fake_app_support.mkdir(parents=True)
                # Pre-existing non-stress user profile MUST survive cleanup untouched.
                unrelated_profile = fake_app_support / "c_tq_existing_player"
                unrelated_profile.mkdir(parents=True)
                (unrelated_profile / "user_prefs.dat").write_text("keep", encoding="utf-8")

                fake_home_cache = tmp_path / "shared_cache_evomu"
                ports = mcs.allocate_stress_ports(n_clients)
                self.assertEqual(len(ports.all_ports()), 5 + n_clients)
                self.assertEqual(len(set(ports.all_ports())), 5 + n_clients)

                specs = mcs.build_worker_specs(
                    n_clients,
                    out_dir=out_dir,
                    stage_root=stage_root,
                    ports=ports,
                    profile_prefix="Test Stress#1",
                )
                self.assertEqual(len(specs), n_clients)

                for spec in specs:
                    mcs.stage_stress_worker_client(spec, copy_client_tree=False)
                    self.assertTrue((spec.stage_dir / "evomu_py_site" / "evomu_stress_hook.py").exists())
                    self.assertTrue((spec.stage_dir / "tools" / "startup" / "evomu_playtester.py").exists())
                    self.assertFalse(fake_home_cache.exists())

                    cfg_obj = json.loads(spec.inclient_cfg_path.read_text(encoding="utf-8"))
                    self.assertFalse(cfg_obj["allow_time_control"])
                    self.assertEqual(cfg_obj["host_gm_port"], 0)

                    # Simulate EVE creating per-worker CCP profile dirs under ~/Library/Application Support/CCP/EVE.
                    pdir = fake_app_support / f"localhost_{spec.settings_profile}"
                    pdir.mkdir(parents=True, exist_ok=True)
                    (pdir / "core.yaml").write_text("temp", encoding="utf-8")

                    with mock.patch.dict(
                        os.environ,
                        {"EVOMU_HOST_GM_PORT": "9999", "EVOMU_FORCE_FOREGROUND": "1"},
                        clear=False,
                    ):
                        env, cmd = mcs.build_worker_launch_env_and_cmd(
                            spec,
                            ports=ports,
                            sso_token=f"jwt_{spec.worker_id}",
                            silent=True,
                            platform_name="darwin",
                        )
                    self.assertNotIn("EVOMU_HOST_GM_PORT", env)
                    self.assertNotIn("EVOMU_FORCE_FOREGROUND", env)
                    self.assertEqual(env["EVOMU_BACKGROUND_MODE"], "order_out")
                    self.assertEqual(env["EVOMU_DISABLE_SERVER_GUARDS"], "1")
                    self.assertEqual(env["EVOMU_PARALLEL_WORKER"], "1")
                    self.assertEqual(env["EVOMU_STAGE_CACHE_DIR"], str(spec.stage_cache_dir))
                    self.assertEqual(env["EVOMU_SETTINGS_PROFILE"], spec.settings_profile)
                    self.assertIn(f"/settingsprofile={spec.settings_profile}", cmd)
                    self.assertIn("/tools=evomu_playtester", cmd)
                    self.assertIn("/silent", cmd)

                    # Keep a dummy log & result under --out to verify cleanup never deletes logs.
                    (spec.logs_dir / "exefile.log").write_text("clean log\n", encoding="utf-8")

                (out_dir / "result.json").write_text("{}", encoding="utf-8")

                cleanup = mcs.cleanup_stress_artifacts(
                    specs,
                    remove_stage=True,
                    remove_profiles=True,
                    app_support_root=fake_app_support,
                    platform_name="darwin",
                )
                self.assertTrue(cleanup["ok"])
                self.assertEqual(len(cleanup["removed_stage_dirs"]), n_clients)
                self.assertEqual(len(cleanup["removed_profile_dirs"]), n_clients)
                for spec in specs:
                    self.assertFalse(spec.stage_root.exists())
                    self.assertTrue((spec.logs_dir / "exefile.log").exists())
                self.assertTrue((out_dir / "result.json").exists())
                self.assertTrue((unrelated_profile / "user_prefs.dat").exists())

    def test_inclient_stress_hook_compiles_and_blocks_time_warp(self):
        src = mcs.render_evomu_stress_hook_source()
        code_obj = compile(src, "evomu_stress_hook.py", "exec")
        ns: dict = {}
        exec(code_obj, ns)

        # Install onto a mock PlaytesterRpcServer class and verify command execution + _advance_clock block.
        fake_hook_mod = types.ModuleType("evomu_playtester_hook")

        class _DummySrv:
            def __init__(self, sm):
                self.sm = sm

            def _dispatch(self, req):
                return {"ok": True, "orig": req.get("method")}

        fake_hook_mod.PlaytesterRpcServer = _DummySrv

        class _MockRemoteSvc:
            def __init__(self, name):
                self.name = name

            def GetCashBalance(self, key):
                return 12345.67

            def GiveCash(self, to_id, amt, reason):
                return True

            def GetCharOrders(self):
                return [{"orderID": 55, "typeID": 34, "bid": True, "price": 10.0, "volRemaining": 4, "escrow": 40.0}]

            def PlaceBuyOrder(self, *args):
                return 888

            def PlaceMultiSellOrder(self, *args):
                return [889]

            def ModifyCharOrder(self, *args):
                return True

            def CancelCharOrder(self, *args):
                return True

            def InitiateTrade(self, partner_id, station_id):
                return 901

            def AddItem(self, trade_id, item_id):
                return True

            def OfferMoney(self, trade_id, amt):
                return True

            def MakeOffer(self, trade_id, accept=False):
                return True

            def CreateFleet(self):
                return 404

            def Invite(self, cid, *args):
                return True

            def AcceptInvite(self, fid, *args):
                return True

            def SendBroadcast(self, *args):
                return True

            def LeaveFleet(self):
                return True

            def SendMail(self, *args):
                return 707

            def GetBody(self, *args):
                return {"body": "hello"}

            def SlashCmd(self, cmd):
                return {"itemID": 77}

            def ResyncSystemChannelAccess(self, sys_id):
                return [sys_id]

            def JoinChannel(self, cid):
                return True

            def GetMembers(self, cid):
                return {"memberCount": 4}

            def SendMessage(self, cid, msg):
                return {"sent": True}

            def MachoBindObject(self, oid, action):
                if self.name == "invbroker":
                    return (None, [{"itemID": 77, "typeID": 34, "quantity": 500, "flag": 4, "locationID": oid}])
                if self.name == "fleetObjectHandler":
                    return (types.SimpleNamespace(Init=lambda *a: None), None)
                return (None, None)

        class _MockFleetSvc:
            def GetMyShipTypeID(self):
                return 587

            def InitFleet(self):
                return True

        class _MockSM:
            services = {"machoNet": types.SimpleNamespace(boundObjects={"a": 1, "b": 2}), "fleet": _MockFleetSvc()}

            def RemoteSvc(self, name):
                return _MockRemoteSvc(name)

            def GetService(self, name):
                return self.services.get(name)

        fake_session = types.SimpleNamespace(charid=91000001, userid=1, solarsystemid2=30000142, stationid=60003760, shipid=1001, fleetid=0, regionid=10000002)
        with mock.patch.dict(sys.modules, {"evomu_playtester_hook": fake_hook_mod}), mock.patch.object(
            builtins, "session", fake_session, create=True
        ):
            self.assertTrue(ns["install"]())
            srv = fake_hook_mod.PlaytesterRpcServer(_MockSM())
            blocked = srv._dispatch({"method": "_advance_clock", "params": {"seconds": 60}})
            self.assertFalse(blocked["ok"])
            self.assertIn("disabled", blocked["error"])

            sinfo = srv._dispatch({"method": "stress_session_info", "params": {}})
            self.assertTrue(sinfo["ok"])
            self.assertEqual(sinfo["result"]["char_id"], 91000001)

            setup = srv._dispatch({"method": "stress_setup_items", "params": {"type_id": 34, "quantity": 500}})
            self.assertTrue(setup["ok"])
            self.assertEqual(setup["result"]["item_id"], 77)

            snap = srv._dispatch({"method": "stress_snapshot_state", "params": {"station_id": 60003760}})
            self.assertTrue(snap["ok"])
            self.assertEqual(snap["result"]["balance_cents"], 1234567)
            self.assertEqual(snap["result"]["items_by_type"]["34"], 500)
            self.assertEqual(snap["result"]["bound_objects_count"], 2)

            for m_op in ("buy", "sell", "modify", "cancel", "list"):
                m_res = srv._dispatch({"method": "stress_market_order", "params": {"op": m_op, "type_id": 34, "price": 12.0, "quantity": 5}})
                self.assertTrue(m_res["ok"], m_res)

            g_res = srv._dispatch({"method": "stress_give_cash", "params": {"target_char_id": 91000002, "amount_isk": 100.0}})
            self.assertTrue(g_res["ok"])

            tr_init = srv._dispatch({"method": "stress_trade_items", "params": {"role": "initiate", "partner_char_id": 91000002, "type_id": 34, "offer_isk": 50.0}})
            self.assertTrue(tr_init["ok"])
            self.assertEqual(tr_init["result"]["trade_id"], 901)
            tr_comp = srv._dispatch({"method": "stress_trade_items", "params": {"role": "complete", "trade_id": 901}})
            self.assertTrue(tr_comp["ok"])

            for c_op in ("resync", "send", "members"):
                c_res = srv._dispatch({"method": "stress_chat_op", "params": {"op": c_op, "message": "o7"}})
                self.assertTrue(c_res["ok"], c_res)

            for f_op in ("create", "invite", "accept", "broadcast", "leave"):
                f_res = srv._dispatch({"method": "stress_fleet_op", "params": {"op": f_op, "target_char_id": 91000002, "fleet_id": 404}})
                self.assertTrue(f_res["ok"], f_res)

            ms = srv._dispatch({"method": "stress_mail_op", "params": {"op": "send", "recipients": [91000002], "subject": "S", "body": "B"}})
            self.assertEqual(ms["result"]["mail_id"], 707)
            mr = srv._dispatch({"method": "stress_mail_op", "params": {"op": "read", "mail_id": 707}})
            self.assertTrue(mr["result"]["has_body"])

    def test_server_toml_config_and_time_warp_guard(self):
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            ports = mcs.allocate_stress_ports(4)
            specs = mcs.build_worker_specs(4, out_dir=tmp_path / "out", stage_root=tmp_path / "stage", ports=ports)
            toml_path = mcs.write_stress_server_config(
                tmp_path / "stress_server.toml",
                ports=ports,
                sde_path=tmp_path / "evomu_sde.sqlite",
                world_db_path=tmp_path / "stress_world.sqlite",
                worker_specs=specs,
            )
            text = toml_path.read_text(encoding="utf-8")
            self.assertIn("scheduled_downtime_enabled = false", text)
            self.assertIn("gm_mode = true", text)
            self.assertIn("seed_demo = false", text)
            self.assertEqual(text.count("[[player_accounts]]"), 4)
            for s in specs:
                self.assertIn(s.username, text)
                self.assertIn(s.character_name, text)

        for forbidden in ("_advance_clock", "advance_clock", "time_control"):
            with self.assertRaises(RuntimeError):
                mcs.assert_no_time_warp_action(forbidden)
        with self.assertRaises(RuntimeError):
            mcs.assert_no_time_warp_action("execute_action", {"action": {"type": "_advance_clock"}})
        with self.assertRaises(RuntimeError):
            mcs.assert_no_time_warp_action("run_slash", {"command": "/advancetime 60"})

    def test_conservation_exact_isk_escrow_fees_taxes_and_mismatch_detection(self):
        with tempfile.TemporaryDirectory() as tmp:
            db_path = Path(tmp) / "world.sqlite"
            _create_test_world_sqlite(db_path)
            chars = [91000001, 91000002, 91000003, 91000004]
            conn = sqlite3.connect(str(db_path))
            try:
                # Baseline: 100,000.00 ISK (10,000,000 cents) each + 1,000 Tritanium for worker 1.
                for idx, cid in enumerate(chars, start=1):
                    conn.execute(
                        "INSERT INTO characters VALUES (?, ?, ?, ?)",
                        (cid, idx, f"Pilot {idx}", 10_000_000),
                    )
                conn.execute("INSERT INTO items VALUES (1, 34, ?, 60003760, 4, 1000, 0)", (chars[0],))
                conn.commit()
            finally:
                conn.close()

            pre = mcs.read_sqlite_conservation_snapshot(db_path, chars, [34])
            self.assertEqual(pre["total_isk_cents"], 40_000_000)
            self.assertEqual(pre["items_total_by_type"]["34"], 1000)

            # Simulate:
            # - Pilot 1 puts 300 Tritanium up for sell @ 20.00 ISK (broker fee 18,000 cents),
            #   and later 100 units sell to Pilot 2 @ 20.00 ISK (gross 200,000c, sales tax 8,000c -> net +192,000c).
            # - Pilot 2 buys 100 units from Pilot 1 AND leaves open buy order for 50 units @ 18.00 ISK
            #   (escrow 90,000c + broker fee 2,700c).
            # - Pilot 3 transfers 50,000c via GiveCash to Pilot 4.
            conn = sqlite3.connect(str(db_path))
            try:
                conn.execute("UPDATE characters SET balance_cents = ? WHERE character_id = ?", (10_000_000 - 18_000 + 192_000, chars[0]))
                conn.execute("UPDATE characters SET balance_cents = ? WHERE character_id = ?", (10_000_000 - 200_000 - 90_000 - 2_700, chars[1]))
                conn.execute("UPDATE characters SET balance_cents = ? WHERE character_id = ?", (10_000_000 - 50_000, chars[2]))
                conn.execute("UPDATE characters SET balance_cents = ? WHERE character_id = ?", (10_000_000 + 50_000, chars[3]))
                # Pilot 1: 700 in hangar + 200 remaining on sell order; Pilot 2: 100 in hangar + 50*18.00 ISK buy escrow.
                conn.execute("UPDATE items SET quantity = 700 WHERE item_id = 1")
                conn.execute("INSERT INTO items VALUES (2, 34, ?, 60003760, 4, 100, 0)", (chars[1],))
                conn.execute("INSERT INTO market_orders VALUES (101, ?, 60003760, 10000002, 34, 0, 2000, 300, 200, 1, 0, 0)", (chars[0],))
                conn.execute("INSERT INTO market_orders VALUES (102, ?, 60003760, 10000002, 34, 1, 1800, 50, 50, 1, 0, 90000)", (chars[1],))
                conn.execute("INSERT INTO wallet_journal (entry_id, character_id, entry_type, amount_cents, balance_after_cents, reason) VALUES (1, ?, 'MarketBrokerFee', -18000, 0, 'fee')", (chars[0],))
                conn.execute("INSERT INTO wallet_journal (entry_id, character_id, entry_type, amount_cents, balance_after_cents, reason) VALUES (2, ?, 'TransactionTax', -8000, 0, 'tax')", (chars[0],))
                conn.execute("INSERT INTO wallet_journal (entry_id, character_id, entry_type, amount_cents, balance_after_cents, reason) VALUES (3, ?, 'MarketBrokerFee', -2700, 0, 'fee')", (chars[1],))
                conn.commit()
            finally:
                conn.close()

            post = mcs.read_sqlite_conservation_snapshot(db_path, chars, [34], since_seq_idx=pre["max_journal_seq_idx"])
            verdict = mcs.verify_conservation(pre, post, [34])
            self.assertTrue(verdict["ok"], verdict)
            self.assertEqual(verdict["isk_discrepancy_cents"], 0)
            self.assertEqual(verdict["broker_fees_paid_cents"], 20700)
            self.assertEqual(verdict["sales_taxes_paid_cents"], 8000)
            self.assertEqual(verdict["items"]["34"]["discrepancy_qty"], 0)

            # Corrupt 1 cent & 1 item -> conservation check MUST FAIL.
            bad_post = json.loads(json.dumps(post))
            bad_post["total_isk_cents"] -= 1
            bad_post["items_total_by_type"]["34"] += 1
            bad_verdict = mcs.verify_conservation(pre, bad_post, [34])
            self.assertFalse(bad_verdict["ok"])
            self.assertFalse(bad_verdict["isk_ok"])
            self.assertFalse(bad_verdict["items_ok"])
            self.assertEqual(bad_verdict["isk_discrepancy_cents"], -1)
            self.assertEqual(bad_verdict["items"]["34"]["discrepancy_qty"], 1)

    def test_percentiles_ops_summary_and_resource_leak_checks(self):
        stats = mcs.summarize_latencies_ms([10.0, 20.0, 30.0, 40.0, 100.0])
        self.assertEqual(stats["count"], 5)
        self.assertEqual(stats["p50_ms"], 30.0)
        self.assertGreaterEqual(stats["p99_ms"], stats["p95_ms"])
        self.assertEqual(stats["max_ms"], 100.0)

        healthy_samples = [
            {"rss_bytes": 160 * 1024 * 1024, "active_sessions": 4, "worker_bound_objects": {"worker_1": 8, "worker_2": 8}, "server_bound_objects_total": 32},
            {"rss_bytes": 192 * 1024 * 1024, "active_sessions": 4, "worker_bound_objects": {"worker_1": 12, "worker_2": 10}, "server_bound_objects_total": 44},
        ]
        healthy_res = mcs.evaluate_resource_stability(
            healthy_samples,
            post_disconnect_sample={"rss_bytes": 180 * 1024 * 1024, "active_sessions": 0, "server_bound_objects_total": 0},
            max_rss_mb=512.0,
            max_rss_growth_mb=64.0,
            max_bound_objects_per_session=50,
        )
        self.assertTrue(healthy_res["ok"], healthy_res)

        # Leak regression (#1707/#1708): unbounded RSS growth + leaked bound objects after disconnect.
        leaked_samples = [
            {"rss_bytes": 150 * 1024 * 1024, "active_sessions": 4, "worker_bound_objects": {"worker_1": 20}},
            {"rss_bytes": 900 * 1024 * 1024, "active_sessions": 4, "worker_bound_objects": {"worker_1": 650}},
        ]
        leaked_res = mcs.evaluate_resource_stability(
            leaked_samples,
            post_disconnect_sample={"rss_bytes": 900 * 1024 * 1024, "active_sessions": 1, "server_bound_objects_total": 14},
            max_rss_mb=512.0,
            max_rss_growth_mb=200.0,
            max_bound_objects_per_session=500,
        )
        self.assertFalse(leaked_res["ok"])
        self.assertGreaterEqual(len(leaked_res["issues"]), 4)
        self.assertGreater(mcs.read_process_rss_bytes(os.getpid()) or 0, 0)

    def test_log_scanning_and_guard_hit_detection(self):
        with tempfile.TemporaryDirectory() as tmp:
            p = Path(tmp)
            # Also verify no-cleanup flags preserve stage and nested settings_<profile> discovery.
            fake_ccp = p / "CCP"
            nested_parent = fake_ccp / "some_dir"
            nested_parent.mkdir(parents=True)
            specs_no_clean = mcs.build_worker_specs(
                4,
                out_dir=p / "out_nc",
                stage_root=p / "stage_nc",
                ports=mcs.allocate_stress_ports(4),
                profile_prefix="keepme",
            )
            for s in specs_no_clean:
                s.stage_root.mkdir(parents=True, exist_ok=True)
                (nested_parent / f"settings_{s.settings_profile}").mkdir(parents=True, exist_ok=True)
            kept = mcs.cleanup_stress_artifacts(
                specs_no_clean,
                remove_stage=False,
                remove_profiles=False,
                app_support_root=fake_ccp,
                platform_name="darwin",
            )
            self.assertTrue(kept["ok"])
            self.assertEqual(kept["removed_stage_dirs"], [])
            self.assertEqual(kept["removed_profile_dirs"], [])
            self.assertEqual(len(mcs.find_eve_settings_profile_dirs(specs_no_clean, app_support_root=fake_ccp)), 4)

            srv_log = p / "server.log"
            lc_dir = p / "lifecycle"
            lc_dir.mkdir()
            w1_dir = p / "worker_1"
            w2_dir = p / "worker_2"
            w1_dir.mkdir()
            w2_dir.mkdir()

            srv_log.write_text("INFO healthy tick\n", encoding="utf-8")
            (w1_dir / "exefile.log").write_text("INFO logged in cleanly\n", encoding="utf-8")
            (w2_dir / "exefile.log").write_text("machoNet disconnect simulated during churn\n", encoding="utf-8")

            # Intentional churn worker disconnect does not fail log scan.
            ok_scan = mcs.scan_stress_logs(srv_log, {"worker_1": w1_dir, "worker_2": w2_dir}, lifecycle_dir=lc_dir, churned_workers=["worker_2"])
            self.assertTrue(ok_scan["ok"], ok_scan)

            # Inject panic, lock-rank violation, UnimplementedRPC, traceback, and non-killed drop.
            srv_log.write_text(
                "thread 'worker' panicked at 'boom'\n"
                "lock-rank violation (acquired rank 40 while holding rank 50)\n"
                "WARN UnimplementedRPC FooSvc.Bar\n",
                encoding="utf-8",
            )
            (w1_dir / "client_tracebacks.log").write_text(
                "Traceback (most recent call last):\n"
                "Session terminated unexpectedly\n",
                encoding="utf-8",
            )
            bad_scan = mcs.scan_stress_logs(srv_log, {"worker_1": w1_dir, "worker_2": w2_dir}, lifecycle_dir=lc_dir, churned_workers=["worker_2"])
            self.assertFalse(bad_scan["ok"])
            self.assertEqual(bad_scan["counts"]["server_panics"], 1)
            self.assertEqual(bad_scan["counts"]["lock_rank_violations"], 1)
            self.assertEqual(bad_scan["counts"]["unimplemented_rpcs"], 1)
            self.assertEqual(bad_scan["counts"]["client_tracebacks"], 1)
            self.assertEqual(bad_scan["counts"]["unexpected_drops"], 1)

        # Guard-hit checks (good vs guards-on or guard hit triggered).
        g_ok = mcs.verify_worker_guard_hits(
            {
                "worker_1": {"client_guards_off": True, "guard_hits": []},
                "worker_2": {"cumulative_summary": {"client_guards_off": True, "guard_hits_count": 0, "server_caused_guard_hits": 0}},
            }
        )
        self.assertTrue(g_ok["ok"], g_ok)

        g_bad = mcs.verify_worker_guard_hits(
            {
                "worker_1": {"client_guards_off": False, "guard_hits_count": 0},
                "worker_2": {"client_guards_off": True, "guard_hits": [{"guard": "G1", "classification": "server_bug"}]},
            }
        )
        self.assertFalse(g_bad["ok"])
        self.assertFalse(g_bad["client_guards_off"])
        self.assertGreater(g_bad["guard_hits_count"], 0)

    def test_dry_run_and_mocked_orchestrator_end_to_end_with_churn(self):
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            # 1. Dry-run E2E via CLI main().
            dry_out = tmp_path / "dry_out"
            with contextlib.redirect_stdout(io.StringIO()):
                rc = mcs.main(
                    [
                        "--clients",
                        "6",
                        "--duration",
                        "10",
                        "--out",
                        str(dry_out),
                        "--dry-run",
                    ]
                )
            self.assertEqual(rc, 0)
            dry_report = json.loads((dry_out / "result.json").read_text(encoding="utf-8"))
            self.assertTrue(dry_report["passed"])
            self.assertEqual(dry_report["mode"], "dry_run")
            self.assertEqual(dry_report["clients"], 6)
            self.assertTrue(dry_report["zero_time_warp_enforced"])
            self.assertEqual(len(dry_report["workers"]), 6)

            # 2. Full mocked 4-client orchestrator soak with churn, telemetry, and SQLite conservation.
            run_out = tmp_path / "stress_out"
            fake_app_support = tmp_path / "CCP_EVE"
            fake_app_support.mkdir(parents=True)
            cfg = mcs.StressRunConfig(
                clients=4,
                duration_sec=0.15,
                out_dir=run_out,
                worktree=tmp_path,
                churn_interval_sec=0.01,
                poll_interval_sec=0.03,
                copy_client_tree=False,
                cleanup_stage=True,
                cleanup_profiles=True,
            )

            holder: dict = {}

            def _fake_server_starter(*, config_path, ports, world_db_path, server_log, lifecycle_dir, **kwargs):
                specs = holder["specs"]
                world = _FakeSharedWorld(specs, world_db_path)
                holder["world"] = world
                return _FakeServerHandle(world, ports, server_log, lifecycle_dir)

            def _fake_client_starter(spec, *, ports, sso_token, silent, client_wait_sec):
                (fake_app_support / f"localhost_{spec.settings_profile}").mkdir(parents=True, exist_ok=True)
                (spec.logs_dir / "exefile.log").write_text("INFO client ready\n", encoding="utf-8")
                return _FakeClientHandle(spec, holder["world"])

            orig_build = mcs.build_worker_specs

            def _capturing_port_run():
                ports = mcs.allocate_stress_ports(cfg.clients)
                holder["specs"] = orig_build(
                    cfg.clients,
                    out_dir=run_out.resolve(),
                    stage_root=(run_out / "stage_root").resolve(),
                    ports=ports,
                    profile_prefix=cfg.settings_profile_prefix,
                    initial_balance_isk=cfg.starter_isk,
                )
                return ports

            runner = mcs.MultiClientStressRunner(
                cfg,
                port_allocator=lambda _n: _capturing_port_run(),
                server_starter=_fake_server_starter,
                client_starter=_fake_client_starter,
                token_minter=lambda _p, user, _pw: f"jwt_{user}",
                app_support_root=fake_app_support,
                sleeper=lambda _t: None,
            )
            report = runner.run()
            self.assertTrue(report["passed"], report)
            self.assertTrue(report["zero_time_warp_enforced"])
            self.assertEqual(report["clients"], 4)
            self.assertGreaterEqual(report["phase_counts"]["space_grid"], 1)
            self.assertGreaterEqual(report["phase_counts"]["economy_market"], 1)
            self.assertGreaterEqual(report["phase_counts"]["comms_fleet_mail"], 1)
            self.assertGreaterEqual(report["phase_counts"]["mass_transitions"], 1)
            self.assertGreaterEqual(report["phase_counts"]["churn_reconnect"], 1)
            self.assertGreater(report["peer_grid_sightings"], 0)
            self.assertTrue(all(cnt >= 3 for cnt in report["chat_member_observations"]))
            self.assertTrue(report["conservation"]["ok"])
            self.assertEqual(report["conservation"]["isk_discrepancy_cents"], 0)
            self.assertEqual(report["conservation"]["items"]["34"]["discrepancy_qty"], 0)
            self.assertGreater(report["conservation"]["broker_fees_paid_cents"], 0)
            self.assertTrue(report["guards"]["ok"])
            self.assertTrue(report["logs"]["ok"])
            self.assertTrue(report["resources"]["ok"])
            self.assertEqual(report["resources"]["post_disconnect_active_sessions"], 0)
            self.assertEqual(report["resources"]["post_disconnect_bound_objects"], 0)
            self.assertGreater(report["latency_summary"]["client_rpc_ms"]["count"], 0)
            self.assertGreater(report["latency_summary"]["server_tick_ms"]["count"], 0)
            self.assertTrue((run_out / "result.json").exists())

            # 3. Unexpected drop of non-killed sibling client MUST cause overall failure.
            bad_out = tmp_path / "bad_out"
            bad_cfg = mcs.StressRunConfig(
                clients=4,
                duration_sec=0.2,
                out_dir=bad_out,
                worktree=tmp_path,
                churn_interval_sec=0.0,
                poll_interval_sec=0.05,
                copy_client_tree=False,
            )
            bad_holder: dict = {}

            def _bad_port_alloc(_n):
                ports = mcs.allocate_stress_ports(bad_cfg.clients)
                bad_holder["specs"] = orig_build(
                    bad_cfg.clients,
                    out_dir=bad_out.resolve(),
                    stage_root=(bad_out / "stage_root").resolve(),
                    ports=ports,
                    profile_prefix=bad_cfg.settings_profile_prefix,
                    initial_balance_isk=bad_cfg.starter_isk,
                )
                return ports

            def _bad_server_starter(*, config_path, ports, world_db_path, server_log, lifecycle_dir, **kwargs):
                world = _FakeSharedWorld(bad_holder["specs"], world_db_path)
                bad_holder["world"] = world
                return _FakeServerHandle(world, ports, server_log, lifecycle_dir)

            def _bad_client_starter(spec, *, ports, sso_token, silent, client_wait_sec):
                (spec.logs_dir / "exefile.log").write_text("INFO ok\n", encoding="utf-8")
                return _FakeClientHandle(
                    spec,
                    bad_holder["world"],
                    unexpected_drop=(spec.worker_id == "worker_3"),
                )

            bad_runner = mcs.MultiClientStressRunner(
                bad_cfg,
                port_allocator=_bad_port_alloc,
                server_starter=_bad_server_starter,
                client_starter=_bad_client_starter,
                token_minter=lambda _p, user, _pw: f"jwt_{user}",
                app_support_root=fake_app_support,
                sleeper=lambda _t: None,
            )
            bad_report = bad_runner.run()
            self.assertFalse(bad_report["passed"])
            self.assertTrue(
                bad_report["rpc_errors"] or bad_report["dropped_non_killed_sessions"] or bad_report["run_exception"]
            )


if __name__ == "__main__":
    unittest.main(verbosity=2)
