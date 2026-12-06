#!/usr/bin/env python3
"""Comprehensive unit & mocked E2E tests for tools/client-harness/multi_client_stress.py."""

from __future__ import annotations

import builtins
import contextlib
import io
import json
import os
from pathlib import Path
import re
import socketserver
import sqlite3
import sys
import tempfile
import threading
import time
try:
    import tomllib  # Python 3.11+
except ModuleNotFoundError:  # pragma: no cover
    try:
        import tomli as tomllib  # type: ignore[no-redef]
    except ModuleNotFoundError:
        tomllib = None  # type: ignore[assignment]
import types
from typing import Any, Dict, List, Optional, Set, Tuple
import unittest
from unittest import mock

HARNESS_DIR = Path(__file__).resolve().parent
if str(HARNESS_DIR) not in sys.path:
    sys.path.insert(0, str(HARNESS_DIR))

import multi_client_stress as mcs  # noqa: E402
import playtester  # noqa: E402


def _strip_toml_comment(line: str) -> str:
    """Strip any `# ...` comment outside single- or double-quoted TOML strings."""
    in_double = False
    in_single = False
    escaped = False
    for idx, ch in enumerate(line):
        if in_double:
            if escaped:
                escaped = False
            elif ch == "\\":
                escaped = True
            elif ch == '"':
                in_double = False
        elif in_single:
            if ch == "'":
                in_single = False
        else:
            if ch == '"':
                in_double = True
            elif ch == "'":
                in_single = True
            elif ch == "#":
                return line[:idx]
    return line


def _split_toml_array(inner: str) -> List[str]:
    """Split top-level comma-separated elements of a TOML array respecting strings/nesting."""
    items: List[str] = []
    buf: List[str] = []
    depth = 0
    in_double = False
    in_single = False
    escaped = False
    for ch in inner:
        if in_double:
            buf.append(ch)
            if escaped:
                escaped = False
            elif ch == "\\":
                escaped = True
            elif ch == '"':
                in_double = False
        elif in_single:
            buf.append(ch)
            if ch == "'":
                in_single = False
        else:
            if ch == '"':
                in_double = True
                buf.append(ch)
            elif ch == "'":
                in_single = True
                buf.append(ch)
            elif ch == "[":
                depth += 1
                buf.append(ch)
            elif ch == "]":
                depth -= 1
                buf.append(ch)
            elif ch == "," and depth == 0:
                token = "".join(buf).strip()
                if token:
                    items.append(token)
                buf = []
            else:
                buf.append(ch)
    tail = "".join(buf).strip()
    if tail:
        items.append(tail)
    return items


def _toml_bracket_balance(text: str) -> int:
    """Return unmatched `[` minus `]` count outside quoted strings."""
    depth = 0
    in_double = False
    in_single = False
    escaped = False
    for ch in text:
        if in_double:
            if escaped:
                escaped = False
            elif ch == "\\":
                escaped = True
            elif ch == '"':
                in_double = False
        elif in_single:
            if ch == "'":
                in_single = False
        else:
            if ch == '"':
                in_double = True
            elif ch == "'":
                in_single = True
            elif ch == "[":
                depth += 1
            elif ch == "]":
                depth -= 1
    return depth


def _parse_simple_toml(text: str) -> Dict[str, Any]:
    """Pure-Python TOML subset fallback parser for Python < 3.11 without tomllib/tomli."""
    root: Dict[str, Any] = {}
    cur: Dict[str, Any] = root

    def _parse_val(raw: str) -> Any:
        v = raw.strip()
        if v == "true":
            return True
        if v == "false":
            return False
        if v.startswith('"') and v.endswith('"') and len(v) >= 2:
            return json.loads(v)
        if v.startswith("'") and v.endswith("'") and len(v) >= 2:
            return v[1:-1]
        if v.startswith("[") and v.endswith("]"):
            inner = v[1:-1].strip()
            if not inner:
                return []
            return [_parse_val(elem) for elem in _split_toml_array(inner)]
        if re.fullmatch(r"[+-]?\d(?:_?\d)*", v):
            return int(v.replace("_", ""))
        if re.fullmatch(
            r"[+-]?\d(?:_?\d)*(?:\.\d(?:_?\d)*)?[eE][+-]?\d(?:_?\d)*", v
        ) or re.fullmatch(r"[+-]?\d(?:_?\d)*\.\d(?:_?\d)*", v):
            return float(v.replace("_", ""))
        raise ValueError(f"Unsupported TOML value in fallback parser: {v!r}")

    def _descend_table(parts: List[str]) -> Dict[str, Any]:
        target: Any = root
        for part in parts:
            nxt = target.setdefault(part, {})
            if isinstance(nxt, list):
                nxt = nxt[-1]
            target = nxt
        return target

    raw_lines = text.splitlines()
    idx = 0
    while idx < len(raw_lines):
        line = _strip_toml_comment(raw_lines[idx]).strip()
        idx += 1
        if not line:
            continue
        if line.startswith("[[") and line.endswith("]]"):
            parts = [p.strip() for p in line[2:-2].split(".")]
            parent = _descend_table(parts[:-1]) if len(parts) > 1 else root
            arr = parent.setdefault(parts[-1], [])
            item: Dict[str, Any] = {}
            arr.append(item)
            cur = item
        elif line.startswith("[") and line.endswith("]"):
            parts = [p.strip() for p in line[1:-1].split(".")]
            cur = _descend_table(parts)
        elif "=" in line:
            k_raw, v_raw = line.split("=", 1)
            v_accum = v_raw.strip()
            while v_accum.startswith("[") and _toml_bracket_balance(v_accum) > 0 and idx < len(raw_lines):
                cont = _strip_toml_comment(raw_lines[idx]).strip()
                idx += 1
                if cont:
                    v_accum = f"{v_accum} {cont}"
            key_parts = [p.strip() for p in k_raw.strip().split(".")]
            dest = cur
            for kp in key_parts[:-1]:
                dest = dest.setdefault(kp, {})
            dest[key_parts[-1]] = _parse_val(v_accum)
        else:
            raise ValueError(f"Unsupported TOML line in fallback parser: {line!r}")
    return root


def _loads_toml(text: str) -> Dict[str, Any]:
    """Parse TOML via stdlib tomllib/tomli when available, else pure-Python fallback."""
    return tomllib.loads(text) if tomllib is not None else _parse_simple_toml(text)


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
            CREATE TABLE IF NOT EXISTS domain_rows (
                domain TEXT NOT NULL,
                key TEXT NOT NULL,
                value TEXT NOT NULL,
                PRIMARY KEY (domain, key)
            );
            """
        )
        conn.commit()
    finally:
        conn.close()


class _FakeSharedWorld:
    """Thread-safe simulated eve-server world + SQLite backing for E2E orchestrator tests."""

    NPC_ASK_OWNER_ID = 1_000_035
    NPC_BID_OWNER_ID = 1_000_125

    def __init__(
        self,
        specs: list,
        world_db_path: Path,
        *,
        seed_npc_dual_anchor: bool = True,
        clock: Any = time.monotonic,
    ) -> None:
        self.lock = threading.Lock()
        self.world_db_path = world_db_path
        self.clock = clock
        _create_test_world_sqlite(world_db_path)
        self.next_order_id = 800000
        self.next_item_id = 600000
        self.next_fleet_id = 5000
        self.next_mail_id = 9000
        self.next_trade_id = 7000
        self.next_entry_id = 100
        self.next_tx_id = 40000
        self.tick_seq = 1
        self.sessions: Dict[str, Dict[str, Any]] = {}
        self.balances_cents: Dict[int, int] = {}
        self.items_by_char: Dict[int, Dict[int, int]] = {}
        self.orders: Dict[int, Dict[str, Any]] = {}
        self.journal: List[Dict[str, Any]] = []
        self.market_transactions: Dict[int, Dict[str, Any]] = {}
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
        if seed_npc_dual_anchor:
            # Mirror world_seeder.rs Dual-Anchor NPC Jita 4-4 book (type_id=34 Tritanium).
            self.orders[700001] = {
                "owner_id": self.NPC_ASK_OWNER_ID,
                "type_id": mcs.DEFAULT_SHARED_TYPE_ID,
                "bid": False,
                "is_npc": True,
                "price_cents": 636,  # 6.36 ISK
                "vol_entered": 1_000_000,
                "vol_remaining": 1_000_000,
                "escrow_cents": 0,
                "created_mono": 0.0,
            }
            self.orders[700002] = {
                "owner_id": self.NPC_BID_OWNER_ID,
                "type_id": mcs.DEFAULT_SHARED_TYPE_ID,
                "bid": True,
                "is_npc": False,
                "price_cents": 564,  # 5.64 ISK
                "vol_entered": 500_000,
                "vol_remaining": 500_000,
                "escrow_cents": 564 * 500_000,
                "created_mono": 0.0,
            }
        self._flush_sqlite()

    def _flush_sqlite(self) -> None:
        conn = sqlite3.connect(str(self.world_db_path))
        try:
            conn.execute("DELETE FROM characters")
            conn.execute("DELETE FROM items")
            conn.execute("DELETE FROM market_orders")
            conn.execute("DELETE FROM wallet_journal")
            conn.execute("DELETE FROM domain_rows WHERE domain = 'ledger.market_transactions'")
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
                        "VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 1, ?, ?)",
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
                            1 if o.get("is_npc") else 0,
                            o["escrow_cents"],
                        ),
                    )
            for seq, j in enumerate(self.journal, start=1):
                conn.execute(
                    "INSERT INTO wallet_journal (seq_idx, entry_id, character_id, entry_type, amount_cents, balance_after_cents, reason) "
                    "VALUES (?, ?, ?, ?, ?, ?, ?)",
                    (seq, j["entry_id"], j["character_id"], j["entry_type"], j["amount_cents"], j["balance_after_cents"], j["reason"]),
                )
            for tx_id, tx in self.market_transactions.items():
                conn.execute(
                    "INSERT INTO domain_rows (domain, key, value) VALUES ('ledger.market_transactions', ?, ?)",
                    (str(tx_id), json.dumps(tx)),
                )
            conn.commit()
        finally:
            conn.close()

    def _record_market_tx(
        self,
        *,
        type_id: int,
        quantity: int,
        price_cents: int,
        buyer_id: int,
        seller_id: int,
    ) -> None:
        self.next_tx_id += 1
        tx_id = self.next_tx_id
        self.market_transactions[tx_id] = {
            "transaction_id": tx_id,
            "date_unix": 1700000000,
            "type_id": type_id,
            "quantity": quantity,
            "price": price_cents,
            "location_id": mcs.JITA_STATION_ID,
            "buyer_id": buyer_id,
            "seller_id": seller_id,
            "buyer_account_key": 1000,
            "seller_account_key": 1000,
            "journal_ref_id": 0,
        }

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
    """Simulates a real EVE.app worker connected to _FakeSharedWorld with real server rules."""

    PERIMETER_GATE_ID = 50001234

    def __init__(
        self,
        spec: mcs.WorkerSpec,
        world: _FakeSharedWorld,
        *,
        unexpected_drop: bool = False,
        stuck_char_id_zero: bool = False,
        drop_after_reconnect: bool = False,
    ) -> None:
        self.spec = spec
        self.world = world
        self.worker_id = spec.worker_id
        self.alive = True
        self.killed_intentionally = False
        self.unexpected_drop = unexpected_drop
        self.stuck_char_id_zero = stuck_char_id_zero
        self.drop_after_reconnect = drop_after_reconnect
        self.call_count = 0
        self.char_id = 0 if stuck_char_id_zero else (91000000 + spec.worker_index)
        self.ship_id = 100000000 + spec.worker_index
        self.in_space = False
        self.at_jita_station = True
        self.solar_system_id = mcs.JITA_SYSTEM_ID
        self.station_id = mcs.JITA_STATION_ID
        self.guard_hits: list = []
        self.recorded_actions: List[Dict[str, Any]] = []
        self.recorded_market_ops: List[Dict[str, Any]] = []
        self.bootstrap_params_seen: List[Dict[str, Any]] = []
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
        timeout: float = mcs.DEFAULT_WORKER_RPC_TIMEOUT,
    ) -> Dict[str, Any]:
        mcs.assert_no_time_warp_action(method, params)
        params = params or {}
        self.call_count += 1
        if self.unexpected_drop and self.call_count >= 4:
            self.alive = False
            raise RuntimeError("Simulated unexpected non-killed client drop")
        if self.drop_after_reconnect and self.call_count >= 3:
            self.alive = False
            return {"ok": False, "error": "Simulated post-reconnect crash of churned worker"}
        if not self.alive:
            raise RuntimeError("Client already dead")

        w = self.world
        with w.lock:
            if method == "bootstrap_session":
                self.bootstrap_params_seen.append(dict(params))
                if self.stuck_char_id_zero or params.get("defer_char_select", False):
                    return {"ok": True, "result": {"char_id": 0}}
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
                # Mirror evomu_playtester_hook.py:8378 nesting strictly inside result["space"]["nearby_balls"].
                peer_balls = [
                    {
                        "item_id": sess["ship_id"],
                        "type_id": 587,
                        "group_id": 25,
                        "category_id": 6,
                        "name": wid,
                        "distance_m": 1200.0,
                    }
                    for wid, sess in w.sessions.items()
                    if wid != self.worker_id and sess.get("in_space") and sess.get("solar_system_id") == self.solar_system_id
                ]
                peer_balls.append(
                    {
                        "item_id": self.PERIMETER_GATE_ID,
                        "type_id": 16,
                        "group_id": 10,
                        "category_id": 2,
                        "name": "Stargate (Perimeter)",
                        "distance_m": 2_500_000_000.0,
                    }
                )
                return {
                    "ok": True,
                    "result": {
                        "session": {
                            "solar_system_id": self.solar_system_id,
                            "station_id": 0 if self.in_space else self.station_id,
                        },
                        "space": {
                            "in_space": self.in_space,
                            "ballpark_ready": True,
                            "nearby_balls": peer_balls,
                        },
                    },
                }

            if method == "execute_action":
                act = params.get("action") or {}
                self.recorded_actions.append(dict(act))
                atype = act.get("type")
                if atype == "undock":
                    self.in_space = True
                    self.at_jita_station = True
                    w.sessions[self.worker_id]["in_space"] = True
                elif atype == "warp_to":
                    tgt_id = int(act.get("item_id") or 0)
                    if tgt_id == mcs.JITA_STATION_ID and self.at_jita_station:
                        return {
                            "ok": False,
                            "error": "WarpDistanceTooShort: cannot warp to Jita 4-4 inside 150 km",
                            "result": {"ok": False, "action_ok": False, "error": "WarpDistanceTooShort"},
                        }
                    self.at_jita_station = (tgt_id == mcs.JITA_STATION_ID)
                elif atype == "dock":
                    self.in_space = False
                    self.at_jita_station = True
                    self.station_id = int(act.get("station_id") or mcs.JITA_STATION_ID)
                    w.sessions[self.worker_id]["in_space"] = False
                elif atype == "jump_gate":
                    dest = int(act.get("destination_system_id") or (mcs.PERIMETER_SYSTEM_ID if self.solar_system_id == mcs.JITA_SYSTEM_ID else mcs.JITA_SYSTEM_ID))
                    self.solar_system_id = dest
                    self.at_jita_station = False
                    w.sessions[self.worker_id]["solar_system_id"] = dest
                return {"ok": True, "result": {"ok": True, "action_ok": True, "type": atype}}

            if method == "stress_market_order":
                op = params.get("op")
                self.recorded_market_ops.append(dict(params))
                tid = int(params.get("type_id", 34))
                price_cents = mcs.isk_to_cents(float(params.get("price", 10.0)))
                qty = int(params.get("quantity", 10))
                now_mono = float(w.clock())
                if op == "book":
                    asks = [mcs.cents_to_isk(o["price_cents"]) for o in w.orders.values() if o["type_id"] == tid and not o["bid"] and o["vol_remaining"] > 0]
                    bids = [mcs.cents_to_isk(o["price_cents"]) for o in w.orders.values() if o["type_id"] == tid and o["bid"] and o["vol_remaining"] > 0]
                    return {
                        "ok": True,
                        "result": {
                            "op": "book",
                            "lowest_ask": min(asks) if asks else None,
                            "highest_bid": max(bids) if bids else None,
                        },
                    }
                if op == "buy":
                    escrow = price_cents * qty
                    broker = max(1, (escrow * 3) // 100)
                    if w.balances_cents[self.char_id] >= escrow + broker:
                        w.balances_cents[self.char_id] -= escrow + broker
                        w._record_journal(self.char_id, "MarketBrokerFee", -broker, "Broker fee")
                        w.next_order_id += 1
                        oid = w.next_order_id
                        rem = qty
                        first_matched_oid = 0
                        for ask_id, ask in sorted(w.orders.items(), key=lambda kv: (kv[1]["price_cents"], kv[0])):
                            if not ask["bid"] and ask["type_id"] == tid and ask["vol_remaining"] > 0 and ask["price_cents"] <= price_cents:
                                if first_matched_oid == 0:
                                    first_matched_oid = ask_id
                                fill = min(rem, ask["vol_remaining"])
                                fill_gross = fill * ask["price_cents"]
                                tax = (fill_gross * 4) // 100
                                ask["vol_remaining"] -= fill
                                rem -= fill
                                w.items_by_char[self.char_id][tid] = w.items_by_char[self.char_id].get(tid, 0) + fill
                                if ask["owner_id"] in w.balances_cents:
                                    w.balances_cents[ask["owner_id"]] += fill_gross - tax
                                    w._record_journal(ask["owner_id"], "TransactionTax", -tax, "Sales tax")
                                w._record_market_tx(
                                    type_id=tid,
                                    quantity=fill,
                                    price_cents=ask["price_cents"],
                                    buyer_id=self.char_id,
                                    seller_id=ask["owner_id"],
                                )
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
                                "is_npc": False,
                                "price_cents": price_cents,
                                "vol_entered": qty,
                                "vol_remaining": rem,
                                "escrow_cents": rem * price_cents,
                                "created_mono": now_mono,
                            }
                            return {"ok": True, "result": {"op": "buy", "order_id": oid, "filled_immediately": False}}
                        return {"ok": True, "result": {"op": "buy", "order_id": first_matched_oid, "filled_immediately": True}}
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
                            rem = sell_qty
                            first_matched_oid = 0
                            for bid_id, bid in sorted(w.orders.items(), key=lambda kv: (-kv[1]["price_cents"], kv[0])):
                                if bid["bid"] and bid["type_id"] == tid and bid["vol_remaining"] > 0 and bid["price_cents"] >= price_cents:
                                    if first_matched_oid == 0:
                                        first_matched_oid = bid_id
                                    fill = min(rem, bid["vol_remaining"])
                                    fill_gross = fill * bid["price_cents"]
                                    tax = (fill_gross * 4) // 100
                                    bid["vol_remaining"] -= fill
                                    bid["escrow_cents"] = max(0, bid["escrow_cents"] - fill_gross)
                                    rem -= fill
                                    if bid["owner_id"] in w.items_by_char:
                                        w.items_by_char[bid["owner_id"]][tid] = w.items_by_char[bid["owner_id"]].get(tid, 0) + fill
                                    w.balances_cents[self.char_id] += fill_gross - tax
                                    w._record_journal(self.char_id, "TransactionTax", -tax, "Sales tax")
                                    w._record_market_tx(
                                        type_id=tid,
                                        quantity=fill,
                                        price_cents=bid["price_cents"],
                                        buyer_id=bid["owner_id"],
                                        seller_id=self.char_id,
                                    )
                                    if rem == 0:
                                        break
                            if rem > 0:
                                w.orders[oid] = {
                                    "owner_id": self.char_id,
                                    "type_id": tid,
                                    "bid": False,
                                    "is_npc": False,
                                    "price_cents": price_cents,
                                    "vol_entered": sell_qty,
                                    "vol_remaining": rem,
                                    "escrow_cents": 0,
                                    "created_mono": now_mono,
                                }
                                return {"ok": True, "result": {"op": "sell", "order_id": oid, "filled_immediately": False}}
                            return {"ok": True, "result": {"op": "sell", "order_id": first_matched_oid, "filled_immediately": True}}
                elif op == "modify":
                    target_oid = int(params.get("order_id", 0) or 0)
                    expect_cooldown = bool(params.get("expect_cooldown", False))
                    open_char_oids = {
                        oid for oid, o in w.orders.items()
                        if o["owner_id"] == self.char_id and o["vol_remaining"] > 0
                    }
                    if target_oid > 0 and target_oid not in open_char_oids:
                        return {"ok": True, "result": {"op": "modify", "skipped": "order_not_open", "order_id": target_oid}}
                    for oid, o in w.orders.items():
                        if o["owner_id"] == self.char_id and o["type_id"] == tid and o["vol_remaining"] > 0 and (target_oid <= 0 or oid == target_oid):
                            if (now_mono - float(o.get("created_mono", 0.0))) < 300.0:
                                if expect_cooldown:
                                    return {"ok": True, "result": {"op": "modify", "order_id": oid, "cooldown_enforced": True}}
                                return {"ok": False, "error": "OrderModificationCooldown: < 300s"}
                            if expect_cooldown:
                                return {"ok": False, "error": "Expected OrderModificationCooldown"}
                            if not o["bid"]:
                                o["price_cents"] = price_cents
                            o["created_mono"] = now_mono
                            return {"ok": True, "result": {"op": "modify", "order_id": oid}}
                    return {"ok": True, "result": {"op": "modify", "skipped": "no_open_order"}}
                elif op == "cancel":
                    target_oid = int(params.get("order_id", 0) or 0)
                    for oid, o in list(w.orders.items()):
                        if o["owner_id"] == self.char_id and o["vol_remaining"] > 0 and (target_oid <= 0 or oid == target_oid):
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
                req_qty = max(1, int(params.get("quantity", 1) or 1))
                if role == "initiate":
                    w.next_trade_id += 1
                    tr_id = w.next_trade_id
                    partner = int(params["partner_char_id"])
                    offer_cents = mcs.isk_to_cents(float(params.get("offer_isk", 0.0)))
                    avail = w.items_by_char[self.char_id].get(tid, 0)
                    qty = min(req_qty, avail) if avail > 0 else 0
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
                    return {"ok": True, "result": {"trade_id": tr_id, "quantity": qty}}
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

        # BF-01: whole-ISK validation on CLI & programmatic builders.
        cfg_isk = mcs.parse_args(["--clients", "4", "--starter-isk", "25000000"])
        self.assertIs(type(cfg_isk.starter_isk), int)
        self.assertEqual(cfg_isk.starter_isk, 25_000_000)
        for bad_isk in ("100.5", "0", "-500", "abc"):
            with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
                mcs.parse_args(["--clients", "4", "--starter-isk", bad_isk])
        ports_tmp = mcs.allocate_stress_ports(4)
        for bad_val in (100.5, 0, -1, True, float("nan")):
            with self.assertRaises(ValueError):
                mcs.build_worker_specs(
                    4,
                    out_dir=Path("/tmp/out_bad"),
                    stage_root=Path("/tmp/stage_bad"),
                    ports=ports_tmp,
                    initial_balance_isk=bad_val,  # type: ignore[arg-type]
                )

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

                seen_run_dirs: Set[str] = set()
                seen_out_dirs: Set[str] = set()
                for spec in specs:
                    mcs.stage_stress_worker_client(spec, copy_client_tree=False)
                    self.assertTrue((spec.stage_dir / "evomu_py_site" / "evomu_stress_hook.py").exists())
                    self.assertTrue((spec.stage_dir / "tools" / "startup" / "evomu_playtester.py").exists())
                    self.assertFalse(fake_home_cache.exists())

                    cfg_obj = json.loads(spec.inclient_cfg_path.read_text(encoding="utf-8"))
                    self.assertFalse(cfg_obj["allow_time_control"])
                    self.assertEqual(cfg_obj["host_gm_port"], 0)
                    # BF-04: defer_char_select must be False so workers enter game and resolve char_id > 0.
                    self.assertIs(cfg_obj["defer_char_select"], False)
                    # BF-10: run_dir and out_dir must isolate playtester_hook_ready.json per worker.
                    self.assertEqual(cfg_obj["run_dir"], str(spec.logs_dir))
                    self.assertEqual(cfg_obj["out_dir"], str(spec.logs_dir))
                    seen_run_dirs.add(cfg_obj["run_dir"])
                    seen_out_dirs.add(cfg_obj["out_dir"])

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
                    # BF-03: Quasar Public Gateway address must target quasar_grpc_port, NOT esi_port.
                    self.assertEqual(env["EVE_PUBLIC_GATEWAY_ADDRESS"], f"127.0.0.1:{ports.quasar_grpc_port}")
                    self.assertNotEqual(env["EVE_PUBLIC_GATEWAY_ADDRESS"], f"127.0.0.1:{ports.esi_port}")
                    self.assertEqual(env["EVOMU_BACKGROUND_MODE"], "order_out")
                    self.assertEqual(env["EVOMU_DISABLE_SERVER_GUARDS"], "1")
                    self.assertEqual(env["EVOMU_PARALLEL_WORKER"], "1")
                    self.assertEqual(env["EVOMU_STAGE_CACHE_DIR"], str(spec.stage_cache_dir))
                    self.assertEqual(env["EVOMU_SETTINGS_PROFILE"], spec.settings_profile)
                    self.assertIn(f"/settingsprofile={spec.settings_profile}", cmd)
                    self.assertIn("/tools=evomu_playtester", cmd)
                    self.assertIn("/silent", cmd)

                    # Keep a dummy log & result under --out to verify cleanup never deletes logs,
                    # and verify inclient_cfg_path sits inside logs_dir so client_tracebacks.log is preserved & scanned.
                    self.assertEqual(spec.inclient_cfg_path.parent, spec.logs_dir)
                    (spec.logs_dir / "exefile.log").write_text("clean log\n", encoding="utf-8")
                    if spec.worker_index == 1:
                        (spec.inclient_cfg_path.parent / "client_tracebacks.log").write_text(
                            "Traceback (most recent call last):\nRuntimeError: sample\n",
                            encoding="utf-8",
                        )

                self.assertEqual(len(seen_run_dirs), n_clients)
                self.assertEqual(len(seen_out_dirs), n_clients)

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
                    self.assertTrue(spec.inclient_cfg_path.exists())
                tb_scan = mcs.scan_stress_logs(None, {s.worker_id: s.logs_dir for s in specs})
                self.assertFalse(tb_scan["ok"])
                self.assertEqual(tb_scan["counts"]["client_tracebacks"], 1)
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

        trade_calls: List[Tuple[str, Tuple[Any, ...]]] = []

        class _NoLenRowset:
            """Simulates a PyRep::rowset iterable without __len__ inside utillib.KeyVal."""

            def __init__(self, rows: List[Dict[str, Any]]) -> None:
                self._rows = list(rows)

            def __iter__(self):
                return iter(self._rows)

        class _MockRemoteSvc:
            def __init__(self, name):
                self.name = name

            def GetCashBalance(self, key):
                return 12345.67

            def GiveCash(self, to_id, amt, reason):
                return True

            def GetCharOrders(self):
                return [{"orderID": 55, "typeID": 34, "bid": True, "price": 10.0, "volRemaining": 4, "escrow": 40.0}]

            def GetOrders(self, type_id):
                return (
                    [{"stationID": 60003760, "typeID": type_id, "price": 6.36, "volRemaining": 1000000}],
                    [{"stationID": 60003760, "typeID": type_id, "price": 5.64, "volRemaining": 500000}],
                )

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

            def AddItem(self, trade_id, item_id, qty=None):
                trade_calls.append(("AddItem", (trade_id, item_id, qty)))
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
                raise AssertionError(f"Non-GM worker hook must never invoke SlashCmd({cmd!r})")

            def ResyncSystemChannelAccess(self, sys_id):
                return [sys_id]

            def JoinChannel(self, cid):
                return True

            def GetMembers(self, cid):
                # BF-09: utillib.KeyVal has 12 metadata attributes, NO __len__, and NO memberCount.
                return types.SimpleNamespace(
                    channelID=cid,
                    name="Jita",
                    displayName="Jita",
                    motd="",
                    isDelayedLocal=False,
                    passwordRequired=False,
                    ownerID=None,
                    operators=[],
                    allowList=[],
                    denyList=[],
                    mutedList=[],
                    members=_NoLenRowset(
                        [
                            {"characterID": 91000001, "channelID": cid},
                            {"characterID": 91000002, "channelID": cid},
                            {"characterID": 91000003, "channelID": cid},
                        ]
                    ),
                )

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
            # P2-4 & R2-BF-03: Verify full time-warp action, slash_cmd, flat top-level requests,
            # host_time_control/time_control overrides, open_structure_cosmetics, and reload_hook blocking.
            for req_blocked in (
                {"method": "_advance_clock", "params": {"seconds": 60}},
                {"method": "Advance_Server_Time", "params": {"seconds": 60}},
                {"method": "complete_skills", "params": {}},
                {"method": "clear_timers", "params": {}},
                {"method": "advance_upwell_timer", "params": {}},
                {"method": "complete_industry_jobs", "params": {}},
                {"method": "execute_action", "params": {"action": {"type": "ADVANCE_SERVER_TIME"}}},
                {"method": "execute_action", "params": {"action": {"type": "slash_command", "command": "/FastForward 120"}}},
                {"method": "execute_action", "params": {"action": {"type": "slash_command", "slash_cmd": "/advancetime 60"}}},
                {"method": "run_slash", "params": {"command": "/ff 30"}},
                {"method": "run_slash", "params": {"slash": "/completeskills all"}},
                {"method": "run_slash", "params": {"slash_cmd": "/cleartimers"}},
                {"method": "run_slash", "params": {"command": "/upwelltimer 123"}},
                # Flat top-level requests (matching evomu_playtester_hook.py `params = req.get("params") or req`).
                {"cmd": "run_slash", "slash_cmd": "/advancetime 60"},
                {"method": "run_slash", "params": {}, "slash_cmd": "/cleartimers"},
                {"cmd": "execute_action", "action": {"type": "clear_timers"}},
                # host_time_control / time_control / scenario_mode=False overrides (top-level, params, action).
                {"method": "execute_action", "host_time_control": True, "params": {"action": {"type": "undock"}}},
                {"method": "execute_action", "time_control": True, "params": {"action": {"type": "undock"}}},
                {"method": "execute_action", "params": {"host_time_control": True, "action": {"type": "undock"}}},
                {"method": "execute_action", "params": {"action": {"type": "undock", "host_time_control": True}}},
                {"method": "execute_action", "params": {"action": {"type": "undock", "time_control": 1}}},
                {"method": "execute_action", "params": {"action": {"type": "undock", "scenario_mode": False}}},
                # open_structure_cosmetics (calls /cleartimers) and reload_hook (unwires _wrapped_dispatch).
                {"method": "execute_action", "params": {"action": {"type": "open_structure_cosmetics"}}},
                {"cmd": "open_structure_cosmetics"},
                {"cmd": "reload_hook"},
                {"method": "reload_hook", "params": {}},
            ):
                blocked = srv._dispatch(req_blocked)
                self.assertFalse(blocked["ok"], req_blocked)
                self.assertIn("disabled", blocked["error"])

            sinfo = srv._dispatch({"method": "stress_session_info", "params": {}})
            self.assertTrue(sinfo["ok"])
            self.assertEqual(sinfo["result"]["char_id"], 91000001)

            # BF-05: stress_setup_items is not exposed to non-GM workers.
            self.assertIsNone(ns["_handle_stress_cmd"](srv, "stress_setup_items", {"type_id": 34, "quantity": 500}))

            snap = srv._dispatch({"method": "stress_snapshot_state", "params": {"station_id": 60003760}})
            self.assertTrue(snap["ok"])
            self.assertEqual(snap["result"]["balance_cents"], 1234567)
            self.assertEqual(snap["result"]["items_by_type"]["34"], 500)
            self.assertEqual(snap["result"]["bound_objects_count"], 2)

            for m_op in ("book", "buy", "sell", "modify", "cancel", "list"):
                m_res = srv._dispatch({"method": "stress_market_order", "params": {"op": m_op, "type_id": 34, "price": 12.0, "quantity": 5}})
                self.assertTrue(m_res["ok"], m_res)
                if m_op == "book":
                    self.assertEqual(m_res["result"]["lowest_ask"], 6.36)
                    self.assertEqual(m_res["result"]["highest_bid"], 5.64)

            # P2-3: Trade passes explicit partial quantity rather than draining entire 500-unit stack.
            tr_init = srv._dispatch(
                {
                    "method": "stress_trade_items",
                    "params": {"role": "initiate", "partner_char_id": 91000002, "type_id": 34, "quantity": 7, "offer_isk": 50.0},
                }
            )
            self.assertTrue(tr_init["ok"])
            self.assertEqual(tr_init["result"]["trade_id"], 901)
            self.assertEqual(tr_init["result"]["quantity"], 7)
            self.assertEqual(trade_calls[-1], ("AddItem", (901, 77, 7)))
            tr_comp = srv._dispatch({"method": "stress_trade_items", "params": {"role": "complete", "trade_id": 901}})
            self.assertTrue(tr_comp["ok"])

            # BF-09: KeyVal without __len__ and without memberCount must yield exact member_count=3.
            for c_op in ("resync", "send", "members"):
                c_res = srv._dispatch({"method": "stress_chat_op", "params": {"op": c_op, "message": "o7"}})
                self.assertTrue(c_res["ok"], c_res)
                if c_op in ("resync", "members"):
                    self.assertEqual(c_res["result"]["member_count"], 3)

            # Also verify dict GetMembers with 12 metadata fields + "members" list reports member count (not 12).
            with mock.patch.object(
                _MockRemoteSvc,
                "GetMembers",
                lambda _self, cid: {"channelID": cid, "name": "Jita", "members": [{"characterID": 1}, {"characterID": 2}]},
            ):
                m_dict = srv._dispatch({"method": "stress_chat_op", "params": {"op": "members"}})
                self.assertEqual(m_dict["result"]["member_count"], 2)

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
            parsed = _loads_toml(text)
            self.assertIs(parsed["scheduled_downtime_enabled"], False)
            self.assertIs(parsed["feature_flags"]["gm_mode"], True)
            self.assertIs(parsed["feature_flags"]["seed_demo"], False)
            # BF-05: dedicated GM seeder in [[admin_accounts]] separate from non-GM [[player_accounts]].
            self.assertEqual(len(parsed["admin_accounts"]), 1)
            self.assertEqual(parsed["admin_accounts"][0]["username"], mcs.STRESS_GM_USER)
            self.assertEqual(parsed["admin_accounts"][0]["character_id"], mcs.STRESS_GM_CHAR_ID)
            self.assertEqual(len(parsed["player_accounts"]), 4)
            worker_usernames = {s.username for s in specs}
            self.assertNotIn(mcs.STRESS_GM_USER, worker_usernames)
            for idx, acct in enumerate(parsed["player_accounts"]):
                self.assertEqual(acct["username"], specs[idx].username)
                starter = acct["starter_character"]
                self.assertEqual(starter["name"], specs[idx].character_name)
                # BF-01: must parse as strict TOML int (never float or bool) for Option<i64>.
                self.assertIsInstance(starter["initial_balance_isk"], int)
                self.assertNotIsInstance(starter["initial_balance_isk"], bool)
                self.assertEqual(starter["initial_balance_isk"], mcs.DEFAULT_STARTER_BALANCE_ISK)

        # P2-4 & R2-BF-03: Verify complete host-side time-warp action, slash_cmd, overrides, and reload_hook coverage.
        for forbidden in (
            "_advance_clock",
            "advance_clock",
            "ADVANCE_SERVER_TIME",
            "clear_timers",
            "complete_skills",
            "advance_upwell_timer",
            "complete_industry_jobs",
            "open_structure_cosmetics",
            "reload_hook",
            "time_control",
        ):
            with self.assertRaises(RuntimeError):
                mcs.assert_no_time_warp_action(forbidden)
            with self.assertRaises(RuntimeError):
                mcs.assert_no_time_warp_action("execute_action", {"action": {"type": forbidden}})
        for bad_slash in (
            "/advancetime 60",
            "/cleartimers",
            "/fastforward 120",
            "/FF 30",
            "/completeskills all",
            "/finishskills",
            "/trainskills",
            "/completeindustry",
            "/finishjobs",
            "/industrytimer",
            "/finishstructure",
            "/structuretimer",
            "/upwelltimer 999",
        ):
            with self.assertRaises(RuntimeError):
                mcs.assert_no_time_warp_action("run_slash", {"command": bad_slash})
            with self.assertRaises(RuntimeError):
                mcs.assert_no_time_warp_action("run_slash", {"slash_cmd": bad_slash})
            with self.assertRaises(RuntimeError):
                mcs.assert_no_time_warp_action("execute_action", {"action": {"type": "slash_command", "command": bad_slash}})
            with self.assertRaises(RuntimeError):
                mcs.assert_no_time_warp_action("execute_action", {"action": {"type": "slash_command", "slash_cmd": bad_slash}})
        for bad_override in (
            {"host_time_control": True, "action": {"type": "undock"}},
            {"time_control": True, "action": {"type": "undock"}},
            {"action": {"type": "undock", "host_time_control": True}},
            {"action": {"type": "undock", "time_control": 1}},
            {"action": {"type": "undock", "scenario_mode": False}},
            {"params": {"slash_cmd": "/cleartimers"}},
        ):
            with self.assertRaises(RuntimeError):
                mcs.assert_no_time_warp_action("execute_action", bad_override)

    def test_toml_fallback_parser_matches_generated_config_and_syntax(self):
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
            fallback_parsed = _parse_simple_toml(text)
            with mock.patch.object(sys.modules[__name__], "tomllib", None):
                via_loader = _loads_toml(text)
            self.assertEqual(via_loader, fallback_parsed)
            if tomllib is not None:
                self.assertEqual(fallback_parsed, tomllib.loads(text))
            self.assertIs(fallback_parsed["scheduled_downtime_enabled"], False)
            self.assertIs(fallback_parsed["feature_flags"]["gm_mode"], True)
            self.assertIs(fallback_parsed["feature_flags"]["seed_demo"], False)
            self.assertEqual(len(fallback_parsed["admin_accounts"]), 1)
            self.assertEqual(fallback_parsed["admin_accounts"][0]["character_id"], mcs.STRESS_GM_CHAR_ID)
            self.assertEqual(len(fallback_parsed["player_accounts"]), 4)
            for idx, acct in enumerate(fallback_parsed["player_accounts"]):
                starter = acct["starter_character"]
                self.assertEqual(starter["name"], specs[idx].character_name)
                self.assertIsInstance(starter["initial_balance_isk"], int)
                self.assertNotIsInstance(starter["initial_balance_isk"], bool)
                self.assertEqual(starter["initial_balance_isk"], mcs.DEFAULT_STARTER_BALANCE_ISK)

        sample = "\n".join(
            [
                "# Full-line comment",
                'title = "stress # not-a-comment"  # inline comment',
                "literal = 'raw\\path # kept'",
                "enabled = true",
                "disabled = false",
                "count = -42_000",
                "ratio = 3.25",
                "sci = 1.5e2",
                'tags = ["a, b", "c", ] # trailing comma',
                "matrix = [",
                "  [1, 2], # row 1",
                "  [3, 4],",
                "]",
                "empty_arr = []",
                "",
                "[nested.section] # table comment",
                "val = 7",
                "",
                "[[items]]",
                'name = "first"',
                "[items.meta]",
                "weight = 1.5",
                "[[items]]",
                'name = "second"',
                "[items.meta]",
                "weight = 2.0",
            ]
        )
        parsed_sample = _parse_simple_toml(sample)
        if tomllib is not None:
            self.assertEqual(parsed_sample, tomllib.loads(sample))
        self.assertEqual(parsed_sample["title"], "stress # not-a-comment")
        self.assertEqual(parsed_sample["literal"], "raw\\path # kept")
        self.assertIs(parsed_sample["enabled"], True)
        self.assertIs(parsed_sample["disabled"], False)
        self.assertEqual(parsed_sample["count"], -42000)
        self.assertIsInstance(parsed_sample["count"], int)
        self.assertAlmostEqual(parsed_sample["ratio"], 3.25)
        self.assertIsInstance(parsed_sample["ratio"], float)
        self.assertAlmostEqual(parsed_sample["sci"], 150.0)
        self.assertEqual(parsed_sample["tags"], ["a, b", "c"])
        self.assertEqual(parsed_sample["matrix"], [[1, 2], [3, 4]])
        self.assertEqual(parsed_sample["empty_arr"], [])
        self.assertEqual(parsed_sample["nested"]["section"]["val"], 7)
        self.assertEqual([it["name"] for it in parsed_sample["items"]], ["first", "second"])
        self.assertEqual([it["meta"]["weight"] for it in parsed_sample["items"]], [1.5, 2.0])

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

            # Simulate worker trades, GMGiveIsk, and Dual-Anchor NPC counterparty fills:
            # - Pilot 1 puts 300 Tritanium up for sell @ 20.00 ISK (broker fee 18,000c),
            #   and 100 units sell to Pilot 2 @ 20.00 ISK (gross 200,000c, sales tax 8,000c -> net +192,000c).
            # - Pilot 2 buys 100 units from Pilot 1, leaves open buy order for 50 units @ 18.00 ISK
            #   (escrow 90,000c + broker fee 2,700c), AND buys 40 units from NPC ask 1_000_035 @ 6.36 ISK (25,440c).
            # - Pilot 1 sells 25 units to NPC bid 1_000_125 @ 5.64 ISK (gross 14,100c, tax 564c -> net +13,536c).
            # - Pilot 3 transfers 50,000c via GiveCash to Pilot 4 AND receives +100,000c via "GMGiveIsk".
            conn = sqlite3.connect(str(db_path))
            try:
                conn.execute("UPDATE characters SET balance_cents = ? WHERE character_id = ?", (10_000_000 - 18_000 + 192_000 + 13_536, chars[0]))
                conn.execute("UPDATE characters SET balance_cents = ? WHERE character_id = ?", (10_000_000 - 200_000 - 90_000 - 2_700 - 25_440, chars[1]))
                conn.execute("UPDATE characters SET balance_cents = ? WHERE character_id = ?", (10_000_000 - 50_000 + 100_000, chars[2]))
                conn.execute("UPDATE characters SET balance_cents = ? WHERE character_id = ?", (10_000_000 + 50_000, chars[3]))
                # Pilot 1: 700 - 25 = 675 in hangar + 200 on sell order; Pilot 2: 100 + 40 = 140 in hangar + 50*18.00 ISK buy escrow.
                conn.execute("UPDATE items SET quantity = 675 WHERE item_id = 1")
                conn.execute("INSERT INTO items VALUES (2, 34, ?, 60003760, 4, 140, 0)", (chars[1],))
                conn.execute("INSERT INTO market_orders VALUES (101, ?, 60003760, 10000002, 34, 0, 2000, 300, 200, 1, 0, 0)", (chars[0],))
                conn.execute("INSERT INTO market_orders VALUES (102, ?, 60003760, 10000002, 34, 1, 1800, 50, 50, 1, 0, 90000)", (chars[1],))
                conn.execute("INSERT INTO wallet_journal (entry_id, character_id, entry_type, amount_cents, balance_after_cents, reason) VALUES (1, ?, 'MarketBrokerFee', -18000, 0, 'fee')", (chars[0],))
                conn.execute("INSERT INTO wallet_journal (entry_id, character_id, entry_type, amount_cents, balance_after_cents, reason) VALUES (2, ?, 'TransactionTax', -8000, 0, 'tax')", (chars[0],))
                conn.execute("INSERT INTO wallet_journal (entry_id, character_id, entry_type, amount_cents, balance_after_cents, reason) VALUES (3, ?, 'MarketBrokerFee', -2700, 0, 'fee')", (chars[1],))
                conn.execute("INSERT INTO wallet_journal (entry_id, character_id, entry_type, amount_cents, balance_after_cents, reason) VALUES (4, ?, 'TransactionTax', -564, 0, 'npc sell tax')", (chars[0],))
                conn.execute("INSERT INTO wallet_journal (entry_id, character_id, entry_type, amount_cents, balance_after_cents, reason) VALUES (5, ?, 'GMGiveIsk', 100000, 10050000, 'GM /giveisk')", (chars[2],))
                conn.execute(
                    "INSERT INTO domain_rows (domain, key, value) VALUES ('ledger.market_transactions', '501', ?)",
                    (json.dumps({"transaction_id": 501, "date_unix": 1700000001, "type_id": 34, "quantity": 40, "price": 636, "location_id": 60003760, "buyer_id": chars[1], "seller_id": 1000035}),),
                )
                conn.execute(
                    "INSERT INTO domain_rows (domain, key, value) VALUES ('ledger.market_transactions', '502', ?)",
                    (json.dumps({"transaction_id": 502, "date_unix": 1700000002, "type_id": 34, "quantity": 25, "price": 564, "location_id": 60003760, "buyer_id": 1000125, "seller_id": chars[0]}),),
                )
                conn.commit()
            finally:
                conn.close()

            post = mcs.read_sqlite_conservation_snapshot(
                db_path,
                chars,
                [34],
                since_seq_idx=pre["max_journal_seq_idx"],
                since_market_tx_id=pre["max_market_tx_id"],
            )
            self.assertEqual(post["fees_since_baseline"]["external_grants_cents"], 100_000)
            self.assertEqual(post["fees_since_baseline"]["external_counterparty_isk_cents"], -25_440 + 14_100)
            self.assertEqual(post["fees_since_baseline"]["external_counterparty_item_deltas"]["34"], 15)
            verdict = mcs.verify_conservation(pre, post, [34])
            self.assertTrue(verdict["ok"], verdict)
            self.assertEqual(verdict["isk_discrepancy_cents"], 0)
            self.assertEqual(verdict["broker_fees_paid_cents"], 20700)
            self.assertEqual(verdict["sales_taxes_paid_cents"], 8564)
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

            created_handles: List[_FakeClientHandle] = []

            def _fake_client_starter(spec, *, ports, sso_token, silent, client_wait_sec):
                (fake_app_support / f"localhost_{spec.settings_profile}").mkdir(parents=True, exist_ok=True)
                (spec.logs_dir / "exefile.log").write_text("INFO client ready\n", encoding="utf-8")
                h = _FakeClientHandle(spec, holder["world"])
                created_handles.append(h)
                return h

            seeded_batches: List[Tuple[int, int, int]] = []

            def _fake_item_seeder(ports, specs, *, type_id, quantity):
                w = holder["world"]
                with w.lock:
                    for s in specs:
                        self.assertGreater(s.character_id, 0)
                        w.items_by_char[s.character_id][type_id] = w.items_by_char[s.character_id].get(type_id, 0) + quantity
                seeded_batches.append((len(specs), type_id, quantity))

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
                item_seeder=_fake_item_seeder,
                app_support_root=fake_app_support,
                sleeper=lambda _t: None,
            )
            report = runner.run()
            self.assertTrue(report["passed"], report)
            self.assertTrue(report["zero_time_warp_enforced"])
            self.assertEqual(report["clients"], 4)
            self.assertEqual(seeded_batches, [(4, mcs.DEFAULT_SHARED_TYPE_ID, mcs.DEFAULT_STARTER_ITEM_QTY)])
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

            # Verify BF-04, BF-08, P2-1 in recorded client actions & telemetry.
            self.assertTrue(any(s.get("worker_bound_objects") for s in runner._telemetry_samples))
            all_actions = [a for h in created_handles for a in h.recorded_actions]
            maneuvers = [a for a in all_actions if a.get("type") in ("orbit", "approach")]
            self.assertTrue(maneuvers)
            for m in maneuvers:
                self.assertEqual(m.get("distance"), 2500.0)
                self.assertNotIn("distance_m", m)
            warps = [a for a in all_actions if a.get("type") == "warp_to"]
            self.assertTrue(warps)
            warp_item_ids = {w_act.get("item_id") for w_act in warps}
            self.assertEqual(warp_item_ids, {_FakeClientHandle.PERIMETER_GATE_ID, mcs.JITA_STATION_ID})
            for h in created_handles:
                for b_params in h.bootstrap_params_seen:
                    self.assertIs(b_params.get("defer_char_select"), False)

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
                item_seeder=lambda *_a, **_kw: {},
                app_support_root=fake_app_support,
                sleeper=lambda _t: None,
            )
            bad_report = bad_runner.run()
            self.assertFalse(bad_report["passed"])
            self.assertTrue(
                bad_report["rpc_errors"] or bad_report["dropped_non_killed_sessions"] or bad_report["run_exception"]
            )

    def test_real_inclient_rpc_bridge_loopback_contract_and_timeouts(self):
        # BF-02 & P2-5: Exercise real playtester.InClientRpcBridge over loopback TCP matching
        # evomu_playtester_hook.py's exact wire envelope ({"ok": True, "result": ...}).
        self.assertEqual(mcs.DEFAULT_WORKER_RPC_TIMEOUT, 60.0)
        self.assertGreater(mcs.DEFAULT_WORKER_RPC_TIMEOUT, 45.0)

        class _HookProtoHandler(socketserver.StreamRequestHandler):
            def handle(self):
                raw = self.rfile.readline()
                if not raw:
                    return
                req = json.loads(raw.decode("utf-8"))
                cmd = req.get("method")
                if cmd == "ping":
                    resp = {"ok": True, "result": {"pong": True, "pid": 4321, "ts": 123.4}, "pid": 4321, "ts": 123.4}
                elif cmd == "stress_session_info":
                    resp = {"ok": True, "result": {"char_id": 91000001, "bound_objects_count": 17}}
                elif cmd == "execute_action":
                    act = (req.get("params") or {}).get("action") or {}
                    if act.get("type") == "warp_to" and int(act.get("item_id") or 0) == mcs.JITA_STATION_ID:
                        # Hook returns outer ok=True while inner action_ok=False!
                        resp = {"ok": True, "result": {"ok": True, "action_ok": False, "error": "WarpDistanceTooShort"}}
                    else:
                        resp = {"ok": True, "result": {"ok": True, "action_ok": True}}
                else:
                    resp = {"ok": False, "error": f"unsupported {cmd}"}
                self.wfile.write((json.dumps(resp) + "\n").encode("utf-8"))

        class _LoopbackServer(socketserver.ThreadingMixIn, socketserver.TCPServer):
            allow_reuse_address = True

        with _LoopbackServer(("127.0.0.1", 0), _HookProtoHandler) as srv:
            port = int(srv.server_address[1])
            t = threading.Thread(target=srv.serve_forever, daemon=True)
            t.start()
            try:
                with tempfile.TemporaryDirectory() as tmp:
                    tmp_path = Path(tmp)
                    ports = mcs.StressPortSet(27100, 27101, 27102, 27103, 27104, [port, 27105, 27106, 27107])
                    specs = mcs.build_worker_specs(4, out_dir=tmp_path / "out", stage_root=tmp_path / "stage", ports=ports)
                    spec = specs[0]
                    spec.logs_dir.mkdir(parents=True, exist_ok=True)
                    dummy_proc = types.SimpleNamespace(poll=lambda: None, pid=99999)
                    with mock.patch.object(mcs.subprocess, "Popen", return_value=dummy_proc):
                        handle = mcs._default_start_client(
                            spec,
                            ports=ports,
                            sso_token="jwt_test",
                            silent=True,
                            client_wait_sec=5.0,
                        )
                    self.assertIsInstance(handle, mcs._DefaultClientHandle)
                    info_res = handle.call("stress_session_info", {})
                    self.assertTrue(info_res["ok"])
                    self.assertEqual(info_res["result"]["bound_objects_count"], 17)

                    fail_act = handle.call("execute_action", {"action": {"type": "warp_to", "item_id": mcs.JITA_STATION_ID}})
                    self.assertFalse(fail_act["ok"])
                    self.assertIn("WarpDistanceTooShort", fail_act["error"])

                    ok_act = handle.call("execute_action", {"action": {"type": "undock"}})
                    self.assertTrue(ok_act["ok"])

                    runner = mcs.MultiClientStressRunner(mcs.StressRunConfig(clients=4, duration_sec=1.0))
                    runner._workers[spec.worker_id] = handle
                    fake_srv = types.SimpleNamespace(
                        fetch_ops=lambda timeout=2.0: {"per_system_sessions": [{"session_count": 1}]},
                        read_rss_bytes=lambda: 128 * 1024 * 1024,
                        fetch_status=lambda timeout=1.5: {"players": 1},
                    )
                    sample = runner._sample_telemetry(fake_srv)
                    self.assertEqual(sample["worker_bound_objects"][spec.worker_id], 17)
            finally:
                srv.shutdown()

    def test_gm_bridge_item_seeder_and_defer_char_select_guard(self):
        # BF-05: _default_seed_worker_items runs /createitem <charID> <typeID> <qty> via dedicated GM bridge.
        ports = mcs.allocate_stress_ports(4)
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            specs = mcs.build_worker_specs(4, out_dir=tmp_path / "out", stage_root=tmp_path / "stage", ports=ports)
            for idx, spec in enumerate(specs, start=1):
                spec.character_id = 91000000 + idx

            calls: List[Tuple[str, str, Tuple[Any, ...]]] = []
            closed = {"count": 0}

            class _FakeConn:
                def close(self) -> None:
                    closed["count"] += 1

            def _fake_install(sm, host="127.0.0.1", port=26001):
                calls.append(("connect", f"{host}:{port}", ()))

                class _Svc:
                    def __init__(self, name: str) -> None:
                        self.name = name

                    def __getattr__(self, method_name: str):
                        def _fn(*args: Any):
                            calls.append((self.name, method_name, args))
                            if self.name == "charUnboundMgr" and method_name == "GetCharactersToSelect":
                                return [{"characterID": mcs.STRESS_GM_CHAR_ID}]
                            if self.name == "slash" and method_name == "SlashCmd":
                                return {"itemID": 777}
                            return True
                        return _fn

                sm.RemoteSvc = lambda name: _Svc(name)
                return _FakeConn()

            fake_bridge = types.ModuleType("evomu_bridge")
            fake_bridge.install_service_manager_hook = _fake_install
            with mock.patch.dict(sys.modules, {"evomu_bridge": fake_bridge}):
                res = mcs._default_seed_worker_items(ports, specs, type_id=34, quantity=5000)
            self.assertEqual(closed["count"], 1)
            self.assertEqual(len(res), 4)
            self.assertIn(("connect", f"127.0.0.1:{ports.bridge_port}", ()), calls)
            self.assertIn(("authentication", "Login", (mcs.STRESS_GM_USER, mcs.STRESS_GM_PASSWORD)), calls)
            self.assertIn(("charUnboundMgr", "SelectCharacterID", (mcs.STRESS_GM_CHAR_ID,)), calls)
            slash_cmds = [args[0] for svc, meth, args in calls if svc == "slash" and meth == "SlashCmd"]
            self.assertEqual(
                slash_cmds,
                [f"/createitem {91000000 + idx} 34 5000" for idx in range(1, 5)],
            )

            # BF-04: Stuck char_id == 0 after bootstrap_session MUST raise & fail the run.
            cfg_stuck = mcs.StressRunConfig(
                clients=4,
                duration_sec=0.1,
                out_dir=tmp_path / "stuck_out",
                worktree=tmp_path,
                churn_interval_sec=0.0,
                copy_client_tree=False,
            )
            stuck_holder: dict = {}

            def _stuck_ports(_n):
                p = mcs.allocate_stress_ports(4)
                stuck_holder["specs"] = mcs.build_worker_specs(4, out_dir=cfg_stuck.out_dir.resolve(), stage_root=(cfg_stuck.out_dir / "stage_root").resolve(), ports=p)
                return p

            stuck_runner = mcs.MultiClientStressRunner(
                cfg_stuck,
                port_allocator=_stuck_ports,
                server_starter=lambda *, world_db_path, server_log, lifecycle_dir, ports, **kw: _FakeServerHandle(
                    _FakeSharedWorld(stuck_holder["specs"], world_db_path), ports, server_log, lifecycle_dir
                ),
                client_starter=lambda spec, **kw: _FakeClientHandle(
                    spec,
                    _FakeSharedWorld(stuck_holder["specs"], cfg_stuck.out_dir / "unused.sqlite"),
                    stuck_char_id_zero=(spec.worker_index == 2),
                ),
                token_minter=lambda _p, u, _pw: f"jwt_{u}",
                item_seeder=lambda *_a, **_kw: {},
                sleeper=lambda _t: None,
            )
            stuck_report = stuck_runner.run()
            self.assertFalse(stuck_report["passed"])
            self.assertIn("failed character selection", str(stuck_report["run_exception"]))

    def test_order_modify_cooldown_300s_and_post_reconnect_crash_detection(self):
        # BF-06: Verify orders aged < 300s trigger expected cooldown probe only, while orders
        # aged >= 300s invoke real ModifyCharOrder without tripping OrderModificationCooldown.
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            fake_now = [1000.0]

            def _fake_clock() -> float:
                return fake_now[0]

            def _fake_sleep(_dt: float) -> None:
                fake_now[0] += 160.0  # advances clock across rounds so resting order ages > 300s

            cfg = mcs.StressRunConfig(
                clients=4,
                duration_sec=500.0,
                out_dir=tmp_path / "cd_out",
                worktree=tmp_path,
                churn_interval_sec=0.0,
                poll_interval_sec=10.0,
                copy_client_tree=False,
            )
            holder: dict = {}

            def _port_alloc(_n):
                p = mcs.allocate_stress_ports(4)
                holder["specs"] = mcs.build_worker_specs(4, out_dir=cfg.out_dir.resolve(), stage_root=(cfg.out_dir / "stage_root").resolve(), ports=p)
                return p

            def _srv_start(*, ports, world_db_path, server_log, lifecycle_dir, **kw):
                w = _FakeSharedWorld(holder["specs"], world_db_path, clock=_fake_clock)
                holder["world"] = w
                return _FakeServerHandle(w, ports, server_log, lifecycle_dir)

            handles: List[_FakeClientHandle] = []

            def _cli_start(spec, **kw):
                (spec.logs_dir / "exefile.log").write_text("INFO ok\n", encoding="utf-8")
                h = _FakeClientHandle(spec, holder["world"])
                handles.append(h)
                return h

            def _seeder(ports, specs, *, type_id, quantity):
                w = holder["world"]
                with w.lock:
                    for s in specs:
                        w.items_by_char[s.character_id][type_id] = quantity

            runner = mcs.MultiClientStressRunner(
                cfg,
                port_allocator=_port_alloc,
                server_starter=_srv_start,
                client_starter=_cli_start,
                token_minter=lambda _p, u, _pw: f"jwt_{u}",
                item_seeder=_seeder,
                sleeper=_fake_sleep,
                monotonic_clock=_fake_clock,
            )
            # Advance fake clock each round inside _run_economy_phase wrap via sleeper/phase loop.
            orig_econ = runner._run_economy_phase

            def _advancing_econ(active_ids, specs_by_id, round_idx):
                orig_econ(active_ids, specs_by_id, round_idx)
                fake_now[0] += 180.0

            runner._run_economy_phase = _advancing_econ  # type: ignore[method-assign]
            report = runner.run()
            self.assertTrue(report["passed"], report)
            self.assertTrue(runner._cooldown_probe_verified)
            self.assertEqual(report["rpc_errors"], [])
            real_modifies = [
                m for h in handles for m in h.recorded_market_ops
                if m.get("op") == "modify" and not m.get("expect_cooldown")
            ]
            self.assertGreaterEqual(len(real_modifies), 1)

            # P2-2: Churned worker reconnects cleanly and THEN dies unexpectedly -> MUST FAIL!
            churn_fail_out = tmp_path / "churn_fail"
            cfg_cf = mcs.StressRunConfig(
                clients=4,
                duration_sec=0.35,
                out_dir=churn_fail_out,
                worktree=tmp_path,
                churn_interval_sec=0.01,
                poll_interval_sec=0.02,
                copy_client_tree=False,
            )
            cf_holder: dict = {"launch_counts": {}, "handles": {}}

            def _cf_ports(_n):
                p = mcs.allocate_stress_ports(4)
                cf_holder["specs"] = mcs.build_worker_specs(4, out_dir=cfg_cf.out_dir.resolve(), stage_root=(cfg_cf.out_dir / "stage_root").resolve(), ports=p)
                return p

            def _cf_srv(*, ports, world_db_path, server_log, lifecycle_dir, **kw):
                w = _FakeSharedWorld(cf_holder["specs"], world_db_path)
                cf_holder["world"] = w
                return _FakeServerHandle(w, ports, server_log, lifecycle_dir)

            def _cf_cli(spec, **kw):
                cnt = cf_holder["launch_counts"].get(spec.worker_id, 0) + 1
                cf_holder["launch_counts"][spec.worker_id] = cnt
                (spec.logs_dir / "exefile.log").write_text("INFO ok\n", encoding="utf-8")
                h = _FakeClientHandle(
                    spec,
                    cf_holder["world"],
                    drop_after_reconnect=(spec.worker_id == "worker_1" and cnt >= 2),
                )
                cf_holder["handles"][spec.worker_id] = h
                return h

            cf_runner = mcs.MultiClientStressRunner(
                cfg_cf,
                port_allocator=_cf_ports,
                server_starter=_cf_srv,
                client_starter=_cf_cli,
                token_minter=lambda _p, u, _pw: f"jwt_{u}",
                item_seeder=lambda *_a, **_kw: {},
                sleeper=lambda _t: None,
            )
            cf_report = cf_runner.run()
            self.assertFalse(cf_report["passed"])
            self.assertTrue(
                cf_report["rpc_errors"] or cf_report["dropped_non_killed_sessions"] or cf_report["run_exception"]
            )
            # Also explicitly verify _check_non_killed_liveness catches silent post-reconnect crash of churned worker.
            silent_drop_handle = types.SimpleNamespace(
                is_alive=lambda: False,
                killed_intentionally=False,
                returncode=lambda: -11,
            )
            cf_runner._workers["worker_1"] = silent_drop_handle
            cf_runner._active_churn_workers.clear()
            cf_runner._dropped_non_killed.clear()
            cf_runner._check_non_killed_liveness()
            self.assertTrue(
                any("worker_1" in msg for msg in cf_runner._dropped_non_killed),
                cf_runner._dropped_non_killed,
            )

            # R2-BF-05 churn interval check: exempt ONLY lines inside recorded (pre_kill, post_reconnect] intervals,
            # while catching pre-churn, inter-churn, and post-churn unexpected drop lines.
            log_dir = tmp_path / "wm_logs"
            log_dir.mkdir(parents=True)
            log_file = log_dir / "exefile_stdio.log"
            log_file.write_text(
                "\n".join(
                    [
                        "INFO boot",  # 1
                        "Session terminated unexpectedly",  # 2: pre-churn drop -> MUST FAIL
                        "INFO steady before kill 1",  # 3 (pre_kill_1 = 3)
                        "machoNet disconnect simulated during churn 1",  # 4: inside (3, 5] -> EXEMPT
                        "INFO reconnected 1",  # 5 (post_reconnect_1 = 5)
                        "INFO steady inter-churn",  # 6
                        "Connection lost to machoNet",  # 7: inter-churn drop -> MUST FAIL
                        "INFO steady before kill 2",  # 8 (pre_kill_2 = 8)
                        "Unexpected socket EOF",  # 9: inside (8, 10] -> EXEMPT
                        "INFO reconnected 2",  # 10 (post_reconnect_2 = 10)
                        "Session terminated unexpectedly",  # 11: post-churn drop -> MUST FAIL
                    ]
                )
                + "\n",
                encoding="utf-8",
            )
            intervals = {str(log_file.resolve()): [(3, 5), (8, 10)]}
            iv_scan = mcs.scan_stress_logs(
                None,
                {"worker_1": log_dir},
                churned_workers=["worker_1"],
                churn_drop_line_intervals={"worker_1": intervals},
            )
            self.assertFalse(iv_scan["ok"])
            self.assertEqual(iv_scan["counts"]["unexpected_drops"], 3)
            drop_lines = "\n".join(iv_scan["findings"]["unexpected_drops"])
            self.assertIn(":2:", drop_lines)
            self.assertIn(":7:", drop_lines)
            self.assertIn(":11:", drop_lines)
            self.assertNotIn(":4:", drop_lines)
            self.assertNotIn(":9:", drop_lines)

            # Verify a clean log with ONLY churn drops inside recorded intervals passes cleanly.
            clean_log = tmp_path / "clean_wm" / "exefile_stdio.log"
            clean_log.parent.mkdir(parents=True)
            clean_log.write_text(
                "\n".join(
                    [
                        "INFO boot",  # 1
                        "INFO steady",  # 2
                        "machoNet disconnect during churn 1",  # 3: inside (2, 4]
                        "INFO reconnected 1",  # 4
                        "INFO steady",  # 5
                        "Unexpected socket EOF",  # 6: inside (5, 7]
                        "INFO reconnected 2",  # 7
                    ]
                )
                + "\n",
                encoding="utf-8",
            )
            clean_scan = mcs.scan_stress_logs(
                None,
                {"worker_1": clean_log.parent},
                churned_workers=["worker_1"],
                churn_drop_line_intervals={"worker_1": {str(clean_log.resolve()): [(2, 4), (5, 7)]}},
            )
            self.assertTrue(clean_scan["ok"], clean_scan)

    def test_fleet_accept_waits_10s_post_dock_session_timer_and_retries(self):
        import evomu_inclient_helpers  # noqa: E402

        src = mcs.render_evomu_stress_hook_source()
        ns: dict = {}
        exec(compile(src, "evomu_stress_hook.py", "exec"), ns)

        fake_hook_mod = types.ModuleType("evomu_playtester_hook")

        class _DummySrv:
            def __init__(self, sm):
                self.sm = sm

            def _dispatch(self, req):
                return {"ok": True}

        fake_hook_mod.PlaytesterRpcServer = _DummySrv

        sim_now = [1_000_000_000_000]
        dock_timer_end = sim_now[0] + 10 * 10_000_000  # 10s FileTime ticks after stationSvc.Dock
        fake_blue = types.SimpleNamespace(os=types.SimpleNamespace(GetSimTime=lambda: sim_now[0]))
        fake_session = types.SimpleNamespace(
            charid=91000002,
            userid=2,
            solarsystemid2=30000142,
            stationid=60003760,
            shipid=1002,
            fleetid=0,
            regionid=10000002,
            nextSessionChange=dock_timer_end,
            mutating=0,
            changing=None,
        )

        accept_calls: List[Tuple[int, int]] = []
        skew_mode = [False]

        class _FleetMgr:
            def AcceptInvite(self, fid, a, b):
                accept_calls.append((int(fid), sim_now[0]))
                if sim_now[0] < dock_timer_end:
                    raise RuntimeError("SessionChangeTimerActive: dock timer active")
                if skew_mode[0] and len(accept_calls) == 1:
                    raise RuntimeError("SessionChangeTimerActive: server clock skew")
                return True

        class _MockSM:
            services: Dict[str, Any] = {}

            def RemoteSvc(self, name):
                if name == "fleetMgr":
                    return _FleetMgr()
                raise KeyError(name)

        def _advancing_sleep_ms(ms):
            sim_now[0] += 2 * 10_000_000  # advance 2s simulated time per 200ms poll

        with mock.patch.dict(
            sys.modules,
            {"evomu_playtester_hook": fake_hook_mod, "blue": fake_blue},
        ), mock.patch.object(builtins, "session", fake_session, create=True), mock.patch.object(
            evomu_inclient_helpers, "_sleep_ms", side_effect=_advancing_sleep_ms
        ):
            self.assertTrue(ns["install"]())
            srv = fake_hook_mod.PlaytesterRpcServer(_MockSM())
            res = srv._dispatch({"method": "stress_fleet_op", "params": {"op": "accept", "fleet_id": 5001}})
            self.assertTrue(res["ok"], res)
            self.assertTrue(res["result"]["accepted"])
            self.assertEqual(len(accept_calls), 1)
            self.assertGreaterEqual(accept_calls[0][1], dock_timer_end)

            # Also verify bounded real-time retry loop when SessionChangeTimerActive persists >1s
            # (e.g. session.nextSessionChange is None or trails server's 10s dock timer across 5 retries).
            accept_calls.clear()
            skew_mode[0] = True
            res_retry = srv._dispatch({"method": "stress_fleet_op", "params": {"op": "accept", "fleet_id": 5002}})
            self.assertTrue(res_retry["ok"], res_retry)
            self.assertEqual(len(accept_calls), 2)

            skew_mode[0] = False
            fake_session.nextSessionChange = None
            wall_now = [1000.0]
            multi_attempts = [0]

            class _MultiRetryFleetMgr:
                def AcceptInvite(self, fid, a, b):
                    multi_attempts[0] += 1
                    if multi_attempts[0] <= 5:
                        raise RuntimeError("SessionChangeTimerActive: dock timer trails client clock")
                    return True

            class _MultiRetrySM:
                services: Dict[str, Any] = {}

                def RemoteSvc(self, name):
                    if name == "fleetMgr":
                        return _MultiRetryFleetMgr()
                    raise KeyError(name)

            def _wall_sleep_ms(ms):
                wall_now[0] += float(ms) / 1000.0

            with mock.patch.object(evomu_inclient_helpers, "_sleep_ms", side_effect=_wall_sleep_ms), mock.patch.object(
                time, "time", side_effect=lambda: wall_now[0]
            ):
                srv_multi = fake_hook_mod.PlaytesterRpcServer(_MultiRetrySM())
                res_multi = srv_multi._dispatch(
                    {"method": "stress_fleet_op", "params": {"op": "accept", "fleet_id": 5003}}
                )
                self.assertTrue(res_multi["ok"], res_multi)
                self.assertTrue(res_multi["result"]["accepted"])
                self.assertEqual(multi_attempts[0], 6)

                # Persistent SessionChangeTimerActive past 12.0s deadline must fail cleanly without hanging.
                stuck_attempts = [0]

                class _StuckFleetMgr:
                    def AcceptInvite(self, fid, a, b):
                        stuck_attempts[0] += 1
                        raise RuntimeError("SessionChangeTimerActive: stuck")

                class _StuckSM:
                    services: Dict[str, Any] = {}

                    def RemoteSvc(self, name):
                        if name == "fleetMgr":
                            return _StuckFleetMgr()
                        raise KeyError(name)

                wall_now[0] = 2000.0
                srv_stuck = fake_hook_mod.PlaytesterRpcServer(_StuckSM())
                res_stuck = srv_stuck._dispatch(
                    {"method": "stress_fleet_op", "params": {"op": "accept", "fleet_id": 5004}}
                )
                self.assertFalse(res_stuck["ok"], res_stuck)
                self.assertIn("SessionChangeTimerActive", res_stuck["error"])
                self.assertGreaterEqual(stuck_attempts[0], 12)

    def test_immediate_fill_counterparty_id_cooldown_probe_and_warp_exit_polling(self):
        # 1. Hook-level R2-BF-02: immediate fills returning counterparty orderID must surface filled_immediately=True.
        src = mcs.render_evomu_stress_hook_source()
        ns: dict = {}
        exec(compile(src, "evomu_stress_hook.py", "exec"), ns)
        fake_hook_mod = types.ModuleType("evomu_playtester_hook")

        class _DummySrv:
            def __init__(self, sm):
                self.sm = sm

            def _dispatch(self, req):
                return {"ok": True}

        fake_hook_mod.PlaytesterRpcServer = _DummySrv

        class _ImmFillMarket:
            def __init__(self, filled_flag: bool) -> None:
                self.filled_flag = filled_flag

            def PlaceBuyOrder(self, *args):
                return types.SimpleNamespace(orderID=700001 if self.filled_flag else 800101, filledImmediately=self.filled_flag)

            def PlaceMultiSellOrder(self, *args):
                return {"orderID": 700002 if self.filled_flag else 800102, "filledImmediately": self.filled_flag}

        class _ImmInv:
            def MachoBindObject(self, oid, action):
                return (None, [{"itemID": 77, "typeID": 34, "quantity": 500, "flag": 4, "locationID": oid}])

        fake_session = types.SimpleNamespace(charid=91000001, userid=1, solarsystemid2=30000142, stationid=60003760, shipid=1001, fleetid=0, regionid=10000002)
        for is_imm in (True, False):
            class _SM:
                services: Dict[str, Any] = {}

                def RemoteSvc(self, name):
                    if name == "marketProxy":
                        return _ImmFillMarket(is_imm)
                    if name == "invbroker":
                        return _ImmInv()
                    raise KeyError(name)

            with mock.patch.dict(sys.modules, {"evomu_playtester_hook": fake_hook_mod}), mock.patch.object(
                builtins, "session", fake_session, create=True
            ):
                ns["install"]()
                srv = fake_hook_mod.PlaytesterRpcServer(_SM())
                b_res = srv._dispatch({"method": "stress_market_order", "params": {"op": "buy", "type_id": 34, "price": 6.36, "quantity": 5}})
                s_res = srv._dispatch({"method": "stress_market_order", "params": {"op": "sell", "type_id": 34, "price": 5.64, "quantity": 5}})
                self.assertEqual(b_res["result"]["filled_immediately"], is_imm)
                self.assertEqual(s_res["result"]["filled_immediately"], is_imm)
                self.assertEqual(b_res["result"]["order_id"], 700001 if is_imm else 800101)
                self.assertEqual(s_res["result"]["order_id"], 700002 if is_imm else 800102)

        # 2. Orchestrator-level R2-BF-02: immediate fills returning counterparty IDs NEVER poison _resting_orders,
        # skipped=="order_not_open" does NOT set _cooldown_probe_verified=True and prunes dead order IDs,
        # and non-crossing resting orders verify OrderModificationCooldown cleanly.
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            ports = mcs.allocate_stress_ports(4)
            specs = mcs.build_worker_specs(4, out_dir=tmp_path / "out", stage_root=tmp_path / "stage", ports=ports)
            for idx, s in enumerate(specs, start=1):
                s.character_id = 91000000 + idx
            specs_by_id = {s.worker_id: s for s in specs}

            class _MarketOnlyHandle:
                def __init__(self, wid: str, cid: int) -> None:
                    self.wid = wid
                    self.cid = cid
                    self.next_oid = 900000 + cid * 10
                    self.open_oids: Set[int] = set()
                    self.ops: List[Dict[str, Any]] = []

                def is_alive(self) -> bool:
                    return True

                def call(self, method: str, params=None, timeout=60.0):
                    params = params or {}
                    if method == "stress_market_order":
                        op = params.get("op")
                        self.ops.append(dict(params))
                        if op == "book":
                            return {"ok": True, "result": {"op": "book", "lowest_ask": 6.36, "highest_bid": 5.64}}
                        if op in ("buy", "sell"):
                            price = float(params["price"])
                            # Any price strictly inside (5.80..6.30) simulates an immediate fill returning counterparty ID!
                            if 5.80 <= price <= 6.30:
                                return {
                                    "ok": True,
                                    "result": {
                                        "op": op,
                                        "order_id": 700001 if op == "buy" else 700002,
                                        "filled_immediately": True,
                                    },
                                }
                            self.next_oid += 1
                            oid = self.next_oid
                            self.open_oids.add(oid)
                            return {"ok": True, "result": {"op": op, "order_id": oid, "filled_immediately": False}}
                        if op == "modify":
                            oid = int(params.get("order_id", 0))
                            if oid not in self.open_oids:
                                return {"ok": True, "result": {"op": "modify", "skipped": "order_not_open", "order_id": oid}}
                            if params.get("expect_cooldown"):
                                return {"ok": True, "result": {"op": "modify", "order_id": oid, "cooldown_enforced": True}}
                            return {"ok": True, "result": {"op": "modify", "order_id": oid}}
                        if op == "cancel":
                            self.open_oids.discard(int(params.get("order_id", 0)))
                            return {"ok": True, "result": {"op": "cancel", "order_id": params.get("order_id")}}
                    if method == "stress_trade_items":
                        return {"ok": True, "result": {"trade_id": 1}}
                    return {"ok": True, "result": {}}

            runner = mcs.MultiClientStressRunner(
                mcs.StressRunConfig(clients=4, duration_sec=10.0),
                sleeper=lambda _t: None,
            )
            for s in specs:
                runner._workers[s.worker_id] = _MarketOnlyHandle(s.worker_id, s.character_id)

            # Seed one stale dead resting order ID on worker_1 so probe first hits skipped=="order_not_open"
            # and must prune it without setting _cooldown_probe_verified=True prematurely!
            runner._resting_orders["worker_1"] = [
                {
                    "order_id": 700999,
                    "type_id": 34,
                    "bid": False,
                    "non_crossing": True,
                    "created_mono": runner._clock(),
                    "last_modified_mono": runner._clock(),
                }
            ]
            runner._run_economy_phase([s.worker_id for s in specs], specs_by_id, 1)
            self.assertTrue(runner._cooldown_probe_verified)
            for wid, orders in runner._resting_orders.items():
                oids = {int(o["order_id"]) for o in orders}
                self.assertNotIn(700001, oids, wid)
                self.assertNotIn(700002, oids, wid)
                self.assertNotIn(700999, oids, wid)
                self.assertGreaterEqual(len(orders), 1, wid)

            # 3. Orchestrator-level R2-BF-04: verify warp-exit polling before dock and return jump_gate.
            class _WarpStateHandle:
                def __init__(self, wid: str, cid: int, *, stuck_in_warp: bool = False) -> None:
                    self.wid = wid
                    self.cid = cid
                    self.stuck_in_warp = stuck_in_warp
                    self.in_space = False
                    self.warp_polls_left = 0
                    self.events: List[Tuple[str, Any]] = []

                def is_alive(self) -> bool:
                    return True

                def call(self, method: str, params=None, timeout=60.0):
                    params = params or {}
                    if method == "stress_session_info":
                        return {
                            "ok": True,
                            "result": {
                                "char_id": self.cid,
                                "solar_system_id": mcs.JITA_SYSTEM_ID,
                                "station_id": 0 if self.in_space else mcs.JITA_STATION_ID,
                                "ship_id": 1000 + self.cid,
                            },
                        }
                    if method == "get_state":
                        mode = 3 if (self.stuck_in_warp or self.warp_polls_left > 0) else 2
                        if self.warp_polls_left > 0:
                            self.warp_polls_left -= 1
                        self.events.append(("get_state", mode))
                        return {
                            "ok": True,
                            "result": {
                                "space": {
                                    "in_space": self.in_space,
                                    "ego": {"mode": mode},
                                    "nearby_balls": [
                                        {
                                            "item_id": 50001234,
                                            "group_id": 10,
                                            "category_id": 2,
                                            "name": "Stargate (Perimeter)",
                                            "distance_m": 2_500_000_000.0,
                                        }
                                    ],
                                }
                            },
                        }
                    if method == "execute_action":
                        act = params.get("action") or {}
                        atype = act.get("type")
                        self.events.append((str(atype), act.get("item_id") or act.get("target"), self.warp_polls_left))
                        if atype in ("dock", "jump_gate"):
                            # Must NEVER be called while ship still has pending warp polls!
                            if self.warp_polls_left > 0:
                                raise AssertionError(f"{atype} invoked while mid-warp (polls_left={self.warp_polls_left})")
                        if atype == "undock":
                            self.in_space = True
                        elif atype == "warp_to":
                            self.warp_polls_left = 3
                        elif atype == "jump_gate" and act.get("target") == "Perimeter":
                            self.warp_polls_left = 2
                        elif atype == "dock":
                            self.in_space = False
                        return {"ok": True, "result": {"ok": True, "action_ok": True}}
                    return {"ok": True, "result": {}}

            warp_runner = mcs.MultiClientStressRunner(
                mcs.StressRunConfig(clients=4, duration_sec=10.0),
                sleeper=lambda _t: None,
            )
            warp_handles: Dict[str, _WarpStateHandle] = {}
            for s in specs:
                h = _WarpStateHandle(s.worker_id, s.character_id)
                warp_handles[s.worker_id] = h
                warp_runner._workers[s.worker_id] = h

            warp_runner._run_space_grid_phase([s.worker_id for s in specs], specs_by_id)
            # worker_1 (idx=0) warped outbound -> polled get_state until mode!=3 -> warped to Jita 4-4 -> polled -> docked.
            w1_execs = [ev for ev in warp_handles["worker_1"].events if ev[0] != "get_state"]
            self.assertEqual([ev[0] for ev in w1_execs], ["undock", "orbit", "warp_to", "warp_to", "dock"])
            self.assertEqual(w1_execs[2][1], 50001234)
            self.assertEqual(w1_execs[3][1], mcs.JITA_STATION_ID)
            self.assertEqual(w1_execs[4][2], 0)
            self.assertTrue(any(ev == ("get_state", 3) for ev in warp_handles["worker_1"].events))
            self.assertTrue(any(ev == ("get_state", 2) for ev in warp_handles["worker_1"].events))

            warp_handles["worker_1"].events.clear()
            warp_runner._run_mass_transitions_phase([s.worker_id for s in specs])
            w1_mass_execs = [ev for ev in warp_handles["worker_1"].events if ev[0] != "get_state"]
            self.assertEqual(
                [ev[0] for ev in w1_mass_execs],
                ["undock", "warp_to", "jump_gate", "jump_gate", "warp_to", "dock"],
            )
            self.assertEqual(w1_mass_execs[1][1], 50001234)
            self.assertEqual(w1_mass_execs[2][2], 0)
            self.assertEqual(w1_mass_execs[3][2], 0)
            self.assertEqual(w1_mass_execs[4][1], mcs.JITA_STATION_ID)
            self.assertEqual(w1_mass_execs[5][2], 0)

            # Timeout failure when ship remains stuck in warp (mode == 3) past max_wait_s.
            fake_clk = [0.0]
            stuck_runner = mcs.MultiClientStressRunner(
                mcs.StressRunConfig(clients=4, duration_sec=10.0),
                sleeper=lambda dt: fake_clk.__setitem__(0, fake_clk[0] + dt),
                monotonic_clock=lambda: fake_clk[0],
            )
            stuck_runner._workers["worker_1"] = _WarpStateHandle("worker_1", 91000001, stuck_in_warp=True)
            stuck_runner._workers["worker_1"].in_space = True
            with self.assertRaises(RuntimeError):
                stuck_runner._wait_warp_complete("worker_1", max_wait_s=2.0, poll_interval_s=0.5)

    def test_verify_worker_guard_hits_uses_max_of_summary_and_nested_summary(self):
        # P2 hygiene: partial guard_hits list (1 hit) + higher cumulative_summary (5 hits) must take max=5.
        res = mcs.verify_worker_guard_hits(
            {
                "worker_1": {
                    "guard_hits": [{"guard": "G1", "classification": "server_bug"}],
                    "cumulative_summary": {
                        "client_guards_off": True,
                        "guard_hits_count": 5,
                        "server_caused_guard_hits": 3,
                        "client_only_guard_hits": 2,
                    },
                }
            }
        )
        self.assertFalse(res["ok"])
        self.assertEqual(res["guard_hits_count"], 5)
        self.assertEqual(res["server_caused_guard_hits"], 3)
        self.assertEqual(res["per_worker"]["worker_1"]["guard_hits_count"], 5)
        self.assertEqual(res["per_worker"]["worker_1"]["server_caused_guard_hits"], 3)
        self.assertEqual(res["per_worker"]["worker_1"]["client_only_guard_hits"], 2)

        # Summary-only else branch (no guard_hits list) must also take max(payload, nested_summary).
        summary_only_res = mcs.verify_worker_guard_hits(
            {
                "worker_1": {
                    "client_guards_off": True,
                    "guard_hits_count": 0,
                    "server_caused_guard_hits": 0,
                    "harness_workaround_hits": 0,
                    "cumulative_summary": {
                        "client_guards_off": True,
                        "guard_hits_count": 4,
                        "server_caused_guard_hits": 2,
                        "client_only_guard_hits": 1,
                        "harness_workaround_hits": 1,
                    },
                }
            }
        )
        self.assertFalse(summary_only_res["ok"])
        self.assertEqual(summary_only_res["guard_hits_count"], 4)
        self.assertEqual(summary_only_res["server_caused_guard_hits"], 2)
        self.assertEqual(summary_only_res["per_worker"]["worker_1"]["guard_hits_count"], 4)
        self.assertEqual(summary_only_res["per_worker"]["worker_1"]["server_caused_guard_hits"], 2)
        self.assertEqual(summary_only_res["per_worker"]["worker_1"]["client_only_guard_hits"], 1)
        self.assertEqual(summary_only_res["per_worker"]["worker_1"]["harness_workaround_hits"], 1)

    def test_churn_reconnect_records_exact_pre_kill_to_post_reconnect_intervals(self):
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            ports = mcs.allocate_stress_ports(4)
            specs = mcs.build_worker_specs(4, out_dir=tmp_path / "out", stage_root=tmp_path / "stage", ports=ports)
            target_spec = specs[0]
            target_spec.logs_dir.mkdir(parents=True, exist_ok=True)
            stdio_log = target_spec.logs_dir / "exefile_stdio.log"
            # Pre-churn unexpected drop on line 2 BEFORE first churn kill.
            stdio_log.write_text("INFO booted\nSession terminated unexpectedly\nINFO running\n", encoding="utf-8")

            class _ChurnHandle:
                def __init__(self, cid: int) -> None:
                    self.cid = cid

                def kill_abrupt(self) -> None:
                    with stdio_log.open("a", encoding="utf-8") as fh:
                        fh.write("machoNet disconnect during kill_abrupt\n")

                def call(self, method: str, params=None, timeout=60.0):
                    if method in ("bootstrap_session", "stress_session_info"):
                        return {"ok": True, "result": {"char_id": self.cid}}
                    return {"ok": True, "result": {}}

            def _reconnect_starter(spec, *, ports, sso_token, silent, client_wait_sec):
                with stdio_log.open("a", encoding="utf-8") as fh:
                    fh.write("INFO reconnected\n")
                return _ChurnHandle(91000001)

            runner = mcs.MultiClientStressRunner(
                mcs.StressRunConfig(clients=4, duration_sec=10.0),
                client_starter=_reconnect_starter,
                token_minter=lambda _p, u, _pw: f"jwt_{u}",
                sleeper=lambda _t: None,
            )
            runner._workers[target_spec.worker_id] = _ChurnHandle(91000001)

            runner._run_churn_disconnect_and_reconnect(target_spec, ports)
            # Inter-churn drop written AFTER cycle 1 reconnect and BEFORE cycle 2 kill.
            with stdio_log.open("a", encoding="utf-8") as fh:
                fh.write("Connection lost to machoNet\n")
            runner._run_churn_disconnect_and_reconnect(target_spec, ports)

            ivs = runner._churn_drop_line_intervals[target_spec.worker_id][str(stdio_log.resolve())]
            self.assertEqual(ivs, [(3, 5), (6, 8)])
            scan = mcs.scan_stress_logs(
                None,
                {target_spec.worker_id: target_spec.logs_dir},
                churned_workers=runner._churned_workers,
                churn_drop_line_intervals=runner._churn_drop_line_intervals,
            )
            self.assertFalse(scan["ok"])
            self.assertEqual(scan["counts"]["unexpected_drops"], 2)
            drops = "\n".join(scan["findings"]["unexpected_drops"])
            self.assertIn(":2:", drops)
            self.assertIn(":6:", drops)
            self.assertNotIn(":4:", drops)
            self.assertNotIn(":7:", drops)

    def test_pre_churn_guard_hits_preserved_across_sigkill_and_fail_verification(self):
        # 1. Direct merge_worker_guard_payloads coverage: sums counts, concatenates hits, ANDs client_guards_off.
        merged_hits = mcs.merge_worker_guard_payloads(
            [
                {
                    "guard_hits": [{"guard": "G_pre_1", "function": "MachoBind", "reason": "server err", "seq": 1}],
                    "guard_summary": {
                        "client_guards_off": True,
                        "guard_hits_count": 1,
                        "server_caused_guard_hits": 1,
                        "client_only_guard_hits": 0,
                        "harness_workaround_hits": 0,
                    },
                },
                {
                    "guard_hits": [],
                    "cumulative_summary": {
                        "client_guards_off": True,
                        "guard_hits_count": 0,
                        "server_caused_guard_hits": 0,
                        "client_only_guard_hits": 0,
                        "harness_workaround_hits": 2,
                    },
                },
            ]
        )
        self.assertTrue(merged_hits["client_guards_off"])
        self.assertEqual(merged_hits["guard_hits_count"], 1)
        self.assertEqual(merged_hits["server_caused_guard_hits"], 1)
        self.assertEqual(merged_hits["harness_workaround_hits"], 2)
        self.assertEqual(len(merged_hits["guard_hits"]), 1)
        self.assertEqual(merged_hits["guard_hits"][0]["guard"], "G_pre_1")
        self.assertEqual(merged_hits["guard_hits"][0]["incarnation"], 0)
        self.assertEqual(merged_hits["cumulative_summary"]["guard_hits_count"], 1)
        self.assertEqual(merged_hits["cumulative_summary"]["server_caused_guard_hits"], 1)
        self.assertEqual(merged_hits["cumulative_summary"]["harness_workaround_hits"], 2)

        v_merged = mcs.verify_worker_guard_hits({"worker_1": merged_hits})
        self.assertFalse(v_merged["ok"])
        self.assertEqual(v_merged["guard_hits_count"], 1)
        self.assertEqual(v_merged["server_caused_guard_hits"], 1)

        # If any incarnation had client_guards_off=False, merged result MUST fail closed with False.
        merged_guards_on = mcs.merge_worker_guard_payloads(
            [
                {"client_guards_off": False, "guard_hits": []},
                {"client_guards_off": True, "guard_hits": []},
            ]
        )
        self.assertFalse(merged_guards_on["client_guards_off"])
        v_guards_on = mcs.verify_worker_guard_hits({"worker_1": merged_guards_on})
        self.assertFalse(v_guards_on["ok"])
        self.assertFalse(v_guards_on["client_guards_off"])

        # 2. Failed pre-churn get_guard_hits query before kill_abrupt must fail closed rather than silently passing.
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            ports = mcs.allocate_stress_ports(4)
            specs = mcs.build_worker_specs(4, out_dir=tmp_path / "fail_q", stage_root=tmp_path / "fail_stage", ports=ports)
            target_spec = specs[0]
            target_spec.logs_dir.mkdir(parents=True, exist_ok=True)

            class _FailingGuardOldHandle:
                def is_alive(self) -> bool:
                    return True

                def kill_abrupt(self) -> None:
                    return None

                def call(self, method: str, params=None, timeout=60.0):
                    if method == "get_guard_hits":
                        raise RuntimeError("bridge timeout before SIGKILL")
                    return {"ok": True, "result": {}}

            class _CleanNewHandle:
                def is_alive(self) -> bool:
                    return True

                def call(self, method: str, params=None, timeout=60.0):
                    if method in ("bootstrap_session", "stress_session_info"):
                        return {"ok": True, "result": {"char_id": 91000001}}
                    return {
                        "ok": True,
                        "result": {
                            "guard_hits": [],
                            "cumulative_summary": {
                                "client_guards_off": True,
                                "guard_hits_count": 0,
                                "server_caused_guard_hits": 0,
                            },
                        },
                    }

            fail_runner = mcs.MultiClientStressRunner(
                mcs.StressRunConfig(clients=4, duration_sec=10.0),
                client_starter=lambda *a, **kw: _CleanNewHandle(),
                token_minter=lambda _p, u, _pw: f"jwt_{u}",
                sleeper=lambda _t: None,
            )
            fail_runner._workers[target_spec.worker_id] = _FailingGuardOldHandle()
            fail_runner._run_churn_disconnect_and_reconnect(target_spec, ports)
            merged_err = mcs.merge_worker_guard_payloads(
                [
                    *fail_runner._pre_churn_guard_payloads[target_spec.worker_id],
                    _CleanNewHandle().call("get_guard_hits")["result"],
                ]
            )
            v_err = mcs.verify_worker_guard_hits({target_spec.worker_id: merged_err})
            self.assertFalse(v_err["ok"])
            self.assertFalse(v_err["client_guards_off"])
            self.assertGreaterEqual(v_err["guard_hits_count"], 1)

        # 3. Full E2E runner soak with churn: guard hit recorded BEFORE kill_abrupt MUST fail
        # report["guards"]["ok"] and report["passed"] even when respawned incarnation reports 0 hits.
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            run_out = tmp_path / "pre_churn_hit_out"
            fake_app_support = tmp_path / "CCP_EVE"
            fake_app_support.mkdir(parents=True)
            cfg = mcs.StressRunConfig(
                clients=4,
                duration_sec=0.15,
                out_dir=run_out,
                worktree=tmp_path,
                churn_interval_sec=0.01,
                poll_interval_sec=0.05,
                copy_client_tree=False,
                cleanup_stage=True,
                cleanup_profiles=True,
            )
            holder: dict = {"launch_counts": {}}

            def _port_alloc(_n):
                p = mcs.allocate_stress_ports(cfg.clients)
                holder["specs"] = mcs.build_worker_specs(
                    cfg.clients,
                    out_dir=run_out.resolve(),
                    stage_root=(run_out / "stage_root").resolve(),
                    ports=p,
                    profile_prefix=cfg.settings_profile_prefix,
                    initial_balance_isk=cfg.starter_isk,
                )
                return p

            def _srv_start(*, ports, world_db_path, server_log, lifecycle_dir, **kw):
                w = _FakeSharedWorld(holder["specs"], world_db_path)
                holder["world"] = w
                return _FakeServerHandle(w, ports, server_log, lifecycle_dir)

            def _cli_start(spec, *, ports, sso_token, silent, client_wait_sec):
                (fake_app_support / f"localhost_{spec.settings_profile}").mkdir(parents=True, exist_ok=True)
                (spec.logs_dir / "exefile.log").write_text("INFO ok\n", encoding="utf-8")
                cnt = holder["launch_counts"].get(spec.worker_id, 0) + 1
                holder["launch_counts"][spec.worker_id] = cnt
                h = _FakeClientHandle(spec, holder["world"])
                if spec.worker_id == "worker_1" and cnt == 1:
                    h.guard_hits.append(
                        {
                            "guard": "pre_churn_test_guard",
                            "function": "MachoBindObject",
                            "reason": "server returned unexpected error before SIGKILL",
                            "seq": 1,
                        }
                    )
                return h

            def _seeder(ports, specs, *, type_id, quantity):
                w = holder["world"]
                with w.lock:
                    for s in specs:
                        w.items_by_char[s.character_id][type_id] = w.items_by_char[s.character_id].get(type_id, 0) + quantity

            runner = mcs.MultiClientStressRunner(
                cfg,
                port_allocator=_port_alloc,
                server_starter=_srv_start,
                client_starter=_cli_start,
                token_minter=lambda _p, u, _pw: f"jwt_{u}",
                item_seeder=_seeder,
                app_support_root=fake_app_support,
                sleeper=lambda _t: None,
            )
            report = runner.run()
            self.assertGreaterEqual(holder["launch_counts"]["worker_1"], 2)
            self.assertGreaterEqual(report["phase_counts"]["churn_reconnect"], 1)
            self.assertFalse(report["guards"]["ok"], report["guards"])
            self.assertGreaterEqual(report["guards"]["guard_hits_count"], 1)
            self.assertGreaterEqual(report["guards"]["server_caused_guard_hits"], 1)
            self.assertFalse(report["passed"])


if __name__ == "__main__":
    unittest.main(verbosity=2)
