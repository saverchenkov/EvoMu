#!/usr/bin/python3
# -*- coding: utf-8 -*-
"""Comprehensive unit and two-session loopback bridge tests for Probes 10 & 11 (GH #1241).

Covers:
  - Declarative JSON spec static validation (positive + cross-probe & fail-closed mutations)
  - Real EvoMu binary `SetState['state']` decoder/encoder across all 13 Destiny ball modes
  - Probe 10 Trade 1 strict ISK + item + itemID conservation oracle & mutations
  - Probe 10 Trade 2 mid-trade disconnect rollback, zero duplication, zero stuck escrow & per-item re-stage unlock
  - Probe 11 fleet hierarchy, AlignTo broadcast (`recipientIDs` enforcement), binary `SetState` staging proximity,
    #1175 `ctx.active_warps` non-force-stop (including SetState-only without Stop action), and zero-fallback co-arrival
  - Full 2-session loopback `evomu_bridge` TCP end-to-end runs with global static stargates, real binary `SetState`,
    injected faults, and CLI `--spec` account/timeout preservation & cross-probe rejection
"""

from __future__ import annotations

import copy
import io
import json
import os
from pathlib import Path
import socket
import struct
import sys
import tempfile
import threading
import unittest
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
REPO_ROOT = os.path.abspath(os.path.join(HERE, "..", ".."))
BRIDGE_DIR = os.path.join(REPO_ROOT, "client-bridge")
for _p in (HERE, BRIDGE_DIR):
    if _p not in sys.path:
        sys.path.insert(0, _p)

import evomu_bridge  # noqa: E402
import partner_driver as pd  # noqa: E402
import partner_probes_trade_fleet as probes  # noqa: E402
import playtester  # noqa: E402


# ---------------------------------------------------------------------------
# Helpers for Real EvoMu Wire `SetState` Payloads (Binary `state` + Global Static Gates)
# ---------------------------------------------------------------------------

STATION_POS = (0.0, 0.0, 0.0)
PERIMETER_GATE_POS = (-4.067676e12, -7.105770e11, -3.956622e12)
SOBASEKI_GATE_POS = (-3.487431e12, 4.569656e12, 2.555351e12)
DEEP_SPACE_MID_POS = (-3.777553e12, 1.929539e12, -7.006355e11)

STATIC_SYSTEM_CELESTIALS = (
    {"id": 60003760, "type_id": 1529, "group_id": 15, "category_id": 3, "name": "Jita IV - Moon 4", "radius": 10000.0, "position": STATION_POS},
    {"id": 50001249, "type_id": 16, "group_id": 10, "category_id": 2, "name": "Stargate (Perimeter)", "radius": 5000.0, "position": PERIMETER_GATE_POS},
    {"id": 50013876, "type_id": 29629, "group_id": 10, "category_id": 2, "name": "Stargate (Sobaseki)", "radius": 5000.0, "position": SOBASEKI_GATE_POS},
)


def _build_real_set_state_kv(
    ego_ship_id: int,
    dynamic_balls: list,
    *,
    stamp: int = 1,
    include_binary_state: bool = True,
) -> dict:
    """Builds a real EvoMu `SetState` KeyVal (`crates/eve-destiny/src/wire.rs:605-717`).

    Includes all system-wide static stargates/stations in BOTH `slims` and the packed
    binary `state` buffer (`Ballpark::visible_balls_for_observer`), and NEVER emits
    invented dict keys (`ballModes`/`ballPositions`/`balls`/slim `mode`/`position`).
    """
    all_ball_specs = []
    slims = []
    for cel in STATIC_SYSTEM_CELESTIALS:
        all_ball_specs.append(
            {
                "id": cel["id"],
                "mode": probes.DST_BALL_RIGID,
                "radius": cel["radius"],
                "position": cel["position"],
                "flags": probes.BALL_FLAG_IS_GLOBAL,
            }
        )
        slims.append(
            {
                "itemID": cel["id"],
                "typeID": cel["type_id"],
                "groupID": cel["group_id"],
                "categoryID": cel["category_id"],
                "ownerID": 1000035,
                "name": cel["name"],
            }
        )
    for dyn in dynamic_balls:
        all_ball_specs.append(dict(dyn))
        slims.append(
            {
                "itemID": dyn["id"],
                "typeID": dyn.get("type_id", 587),
                "groupID": 25,
                "categoryID": 6,
                "ownerID": dyn.get("owner_id", 90000001),
                "charID": dyn.get("char_id", 90000001),
                "name": dyn.get("name", "Rifter"),
            }
        )

    kv: dict = {
        "stamp": stamp,
        "ego": ego_ship_id,
        "damageState": {},
        "aggressors": {},
        "slims": slims,
        "effectStates": [],
        "allianceBridges": [],
        "industryLevel": 0,
        "researchLevel": 0,
        "dbuffState": [],
    }
    if include_binary_state:
        kv["state"] = probes.encode_destiny_state_buffer(all_ball_specs, packet_type=0, stamp=stamp)
    return kv


# ---------------------------------------------------------------------------
# Stateful Two-Player Loopback Server Modeling Direct Trade & Fleet Warp (#1175)
# ---------------------------------------------------------------------------


class _ProbeLoopbackRouter(object):
    """Stateful multi-player router backing a real loopback `evomu_bridge` TCP server."""

    def __init__(self) -> None:
        self.lock = threading.RLock()
        self.sessions: dict = {}
        self.char_to_session: dict = {}
        self.next_id = 600000
        self.login_history: list = []

        # Fault-injection switches (all False by default = healthy real-wire server)
        self.fault_omit_on_trade_initiate = False
        self.fault_omit_on_trade_initiate_count = 0
        self.fault_duplicate_trade1_item = False
        self.fault_skip_cancel_on_disconnect = False
        self.fault_keep_stale_trade_open_on_disconnect = False
        self.fault_stuck_escrow_on_disconnect = False
        self.fault_item_stuck_locked_after_disconnect = False
        self.fault_ignore_squad_commander_role = False
        self.fault_drop_fleet_broadcast = False
        self.fault_omit_broadcast_recipient_ids = False
        self.fault_staging_warp_noop = False  # Ships stay at station while seeing global static gates!
        self.fault_omit_partner_from_active_warps = False  # Reproduces #1175!
        self.fault_no_stop_action_on_force_stop = False  # Tests pure SetState #1175 detection without Stop action!
        self.fault_omit_partner_from_fleet_warp = False
        self.fault_omit_on_warp_finished = False
        self.fault_accept_invite_session_timer_rejects = 0
        self.fault_move_member_session_delay_once = False
        self.accept_invite_attempts = 0
        self.auto_land_after_mid_warp_probes = 0

        self.accounts = {
            ("demo", "demo-secret"): {"user_id": 1, "char_id": 90000001},
            ("other", "other-secret"): {"user_id": 2, "char_id": 90000002},
            ("alice_spec", "alice-pw"): {"user_id": 101, "char_id": 90000101},
            ("bob_spec", "bob-pw"): {"user_id": 102, "char_id": 90000102},
        }
        self.user_to_char = {v["user_id"]: v["char_id"] for v in self.accounts.values()}
        self.chars = {
            90000001: {
                "characterID": 90000001,
                "characterName": "Demo Pilot",
                "corporationID": 98000001,
                "stationID": 60003760,
                "structureID": None,
                "solarSystemID": 30000142,
                "shipID": 100000001,
                "shipTypeID": 587,
                "shipName": "Demo Rifter",
                "balance": 1_000_000.0,
            },
            90000002: {
                "characterID": 90000002,
                "characterName": "Rival Pilot",
                "corporationID": 1000045,
                "stationID": 60003760,
                "structureID": None,
                "solarSystemID": 30000142,
                "shipID": 100000002,
                "shipTypeID": 587,
                "shipName": "Rival Rifter",
                "balance": 500_000.0,
            },
            90000101: {
                "characterID": 90000101,
                "characterName": "Alice Spec",
                "corporationID": 98000001,
                "stationID": 60003760,
                "structureID": None,
                "solarSystemID": 30000142,
                "shipID": 100000101,
                "shipTypeID": 587,
                "shipName": "Alice Rifter",
                "balance": 750_000.0,
            },
            90000102: {
                "characterID": 90000102,
                "characterName": "Bob Spec",
                "corporationID": 1000045,
                "stationID": 60003760,
                "structureID": None,
                "solarSystemID": 30000142,
                "shipID": 100000102,
                "shipTypeID": 587,
                "shipName": "Bob Rifter",
                "balance": 400_000.0,
            },
        }
        self.items = {
            100000001: {"itemID": 100000001, "typeID": 587, "ownerID": 90000001, "locationID": 60003760, "flagID": 4, "quantity": -1, "singleton": 1},
            100000002: {"itemID": 100000002, "typeID": 587, "ownerID": 90000002, "locationID": 60003760, "flagID": 4, "quantity": -1, "singleton": 1},
            200000001: {"itemID": 200000001, "typeID": 34, "ownerID": 90000001, "locationID": 60003760, "flagID": 4, "quantity": 500, "singleton": 0},
            200000002: {"itemID": 200000002, "typeID": 34, "ownerID": 90000002, "locationID": 60003760, "flagID": 4, "quantity": 100, "singleton": 0},
            200000003: {"itemID": 200000003, "typeID": 35, "ownerID": 90000002, "locationID": 60003760, "flagID": 4, "quantity": 50, "singleton": 0},
            100000101: {"itemID": 100000101, "typeID": 587, "ownerID": 90000101, "locationID": 60003760, "flagID": 4, "quantity": -1, "singleton": 1},
            100000102: {"itemID": 100000102, "typeID": 587, "ownerID": 90000102, "locationID": 60003760, "flagID": 4, "quantity": -1, "singleton": 1},
            200000101: {"itemID": 200000101, "typeID": 34, "ownerID": 90000101, "locationID": 60003760, "flagID": 4, "quantity": 300, "singleton": 0},
            200000102: {"itemID": 200000102, "typeID": 34, "ownerID": 90000102, "locationID": 60003760, "flagID": 4, "quantity": 50, "singleton": 0},
        }
        self.locked_trade_items: set = set()
        self.bound_objects: dict = {}
        self.trades: dict = {}
        self.fleets: dict = {}
        self.fleet_invites: dict = {}
        self.ship_grid: dict = {}
        self.ship_pos: dict = {}
        self.ship_mode: dict = {}
        self.active_warps: dict = {}
        self.pending_warp_dest: dict = {}
        self.pending_warp_finished: set = set()
        self.mid_warp_probe_hits: int = 0
        self.destiny_tick: int = 1

    def _alloc_id(self) -> int:
        self.next_id += 1
        return self.next_id

    @staticmethod
    def _grid_pos(entity_id: int):
        if entity_id == 50001249:
            return PERIMETER_GATE_POS
        if entity_id == 50013876:
            return SOBASEKI_GATE_POS
        return STATION_POS

    def register_session(self, session_id: int, send_event_fn) -> None:
        with self.lock:
            self.sessions[session_id] = {
                "session_id": session_id,
                "user_id": None,
                "char_id": None,
                "send_event": send_event_fn,
            }

    def unregister_session(self, session_id: int) -> None:
        with self.lock:
            sess = self.sessions.pop(session_id, None)
            if sess and sess.get("char_id"):
                cid = sess["char_id"]
                if self.char_to_session.get(cid) == session_id:
                    self.char_to_session.pop(cid, None)
                if not self.fault_skip_cancel_on_disconnect:
                    for tr in list(self.trades.values()):
                        if not tr["completed"] and not tr["cancelled"] and cid in (tr["char_a"], tr["char_b"]):
                            if self.fault_stuck_escrow_on_disconnect:
                                for iid, _qty in tr["items_a"] + tr["items_b"]:
                                    if iid in self.items:
                                        self.items[iid]["locationID"] = tr["trade_id"]
                            if self.fault_item_stuck_locked_after_disconnect:
                                for iid, _qty in tr["items_a"] + tr["items_b"]:
                                    self.locked_trade_items.add(iid)
                            if not self.fault_keep_stale_trade_open_on_disconnect:
                                tr["cancelled"] = True
                                self._release_bound_objects_for_object("trademgr", tr["trade_id"])
                            other = tr["char_b"] if tr["char_a"] == cid else tr["char_a"]
                            self.emit_to_char(other, "OnTradeCancel", [{"$py": "Integer", "val": tr["trade_id"]}])
            for key in list(self.bound_objects.keys()):
                if key[0] == session_id:
                    self.bound_objects.pop(key, None)

    def emit_to_char(self, char_id: int, event_name: str, pyrep_args: list) -> None:
        sess_id = self.char_to_session.get(char_id)
        if sess_id and sess_id in self.sessions:
            fn = self.sessions[sess_id].get("send_event")
            if fn:
                fn(event_name, pyrep_args)

    def _bind(self, session_id: int, service: str, object_id: int) -> int:
        bid = self._alloc_id()
        self.bound_objects[(session_id, bid)] = (service, object_id)
        return bid

    def _release_bound_objects_for_object(self, service: str, object_id: int) -> None:
        for key in list(self.bound_objects.keys()):
            if self.bound_objects[key] == (service, object_id):
                self.bound_objects.pop(key, None)

    def complete_active_warps(self) -> None:
        """Simulates system-actor warp completion for all ships currently in MovementMode::Warp."""
        with self.lock:
            for sid in list(self.pending_warp_dest.keys()):
                if self.ship_mode.get(sid) != probes.DST_BALL_WARP:
                    continue
                dest_id, dest_pos = self.pending_warp_dest.pop(sid)
                self.ship_grid[sid] = dest_id
                self.ship_pos[sid] = dest_pos
                self.ship_mode[sid] = probes.DST_BALL_STOP
                self.active_warps.pop(sid, None)
                if not self.fault_omit_on_warp_finished:
                    self.pending_warp_finished.add(sid)

    def _emit_set_state(self, cid: int) -> None:
        ch = self.chars[cid]
        sid = ch["shipID"]
        grid = self.ship_grid.get(sid)
        self.destiny_tick += 1
        tick = self.destiny_tick
        dynamic_balls = []
        for other_cid, other_ch in sorted(self.chars.items()):
            other_sid = other_ch["shipID"]
            if other_sid not in self.ship_grid:
                continue
            if self.ship_grid.get(other_sid) == grid and grid is not None:
                mode = self.ship_mode.get(other_sid, probes.DST_BALL_STOP)
                pos = self.ship_pos.get(other_sid, STATION_POS)
                b_spec: dict = {
                    "id": other_sid,
                    "mode": mode,
                    "radius": 40.0,
                    "position": pos,
                    "owner_id": other_cid,
                    "char_id": other_cid,
                    "type_id": other_ch["shipTypeID"],
                    "name": other_ch["shipName"],
                }
                if mode == probes.DST_BALL_WARP and other_sid in self.pending_warp_dest:
                    b_spec["warp_destination"] = self.pending_warp_dest[other_sid][1]
                dynamic_balls.append(b_spec)
        kv = _build_real_set_state_kv(sid, dynamic_balls, stamp=tick)
        self.emit_to_char(
            cid,
            "DoDestinyUpdate",
            [evomu_bridge.to_pyrep_json([[tick, ("SetState", (kv,))]])],
        )

    def handle_rpc(self, session_id: int, service: str, method: str, args: list, kwargs: dict, bound_id=None):
        with self.lock:
            sess = self.sessions[session_id]
            cid = sess.get("char_id")

            if service == "authentication" and method == "Login":
                acc = self.accounts.get((args[0], args[1]))
                if not acc:
                    raise ValueError("InvalidCredentials: bad username/password")
                sess["user_id"] = acc["user_id"]
                self.login_history.append((str(args[0]), acc["char_id"]))
                return {"userID": acc["user_id"], "role": 2}

            if service == "charUnboundMgr" and method == "GetCharactersToSelect":
                uid = sess["user_id"]
                target_cid = self.user_to_char[uid]
                c = self.chars[target_cid]
                return [{"characterID": c["characterID"], "characterName": c["characterName"]}]

            if service == "charUnboundMgr" and method == "SelectCharacterID":
                req_cid = int(args[0])
                sess["char_id"] = req_cid
                self.char_to_session[req_cid] = session_id
                return {"characterID": req_cid, "shipID": self.chars[req_cid]["shipID"]}

            if cid is None:
                raise ValueError("NotAuthenticated: No character selected")
            ch = self.chars[cid]

            if service == "charMgr" and method == "GetCharacterInfo":
                return dict(ch)
            if service == "account" and method == "GetCashBalance":
                return float(ch["balance"])
            if service == "mailMgr" and method == "SyncMail":
                return {"oldMail": [], "newMail": [], "mailStatus": []}
            if service == "corpRegistry" and method == "GetMyApplications":
                return []

            if service == "invbroker" and method == "MachoBindObject":
                loc_id = int(args[0])
                bid = self._bind(session_id, "invbroker", loc_id)
                call_res = None
                if len(args) > 1 and args[1] and args[1][0] == "List":
                    call_res = [
                        dict(it)
                        for it in self.items.values()
                        if it["ownerID"] == cid and it["locationID"] == loc_id
                    ]
                return (("N=1:%d" % bid).encode("ascii"), call_res)

            if service in ("ship", "stationSvc") and method == "Undock":
                ch["stationID"] = None
                sid = ch["shipID"]
                self.ship_grid[sid] = 60003760
                self.ship_pos[sid] = STATION_POS
                self.ship_mode[sid] = probes.DST_BALL_STOP
                self._emit_set_state(cid)
                return {"undocked": True, "shipID": sid}

            if service == "beyonce" and method == "MachoBindObject":
                sys_id = int(args[0])
                bid = self._bind(session_id, "beyonce", sys_id)
                return (("N=1:%d" % bid).encode("ascii"), None)

            if service == "beyonce" and method == "CmdWarpToStuff":
                if self.fault_staging_warp_noop:
                    return True
                dest_id = int(args[1])
                sid = ch["shipID"]
                self.ship_grid[sid] = dest_id
                self.ship_pos[sid] = self._grid_pos(dest_id)
                self.ship_mode[sid] = probes.DST_BALL_STOP
                return True

            if service == "beyonce" and method == "UpdateStateRequest":
                sid = ch["shipID"]
                if self.ship_mode.get(sid) == probes.DST_BALL_WARP:
                    # Mirrors crates/eve-server/src/services/space_destiny.rs:1002-1046 (#1175)
                    if sid in self.active_warps:
                        self.mid_warp_probe_hits += 1
                        if (
                            self.auto_land_after_mid_warp_probes > 0
                            and self.mid_warp_probe_hits >= self.auto_land_after_mid_warp_probes
                        ):
                            self.complete_active_warps()
                        return None
                    # #1175 regression: untracked ship force-stopped mid-tunnel in deep space!
                    self.ship_mode[sid] = probes.DST_BALL_STOP
                    self.ship_grid[sid] = -1
                    self.ship_pos[sid] = DEEP_SPACE_MID_POS
                    self.pending_warp_dest.pop(sid, None)
                    if not self.fault_no_stop_action_on_force_stop:
                        self.emit_to_char(
                            cid,
                            "DoDestinyUpdate",
                            [evomu_bridge.to_pyrep_json([[self.destiny_tick + 1, ("Stop", (sid,))]])],
                        )
                    self._emit_set_state(cid)
                    return None
                if sid in self.pending_warp_finished:
                    self.pending_warp_finished.discard(sid)
                    self.emit_to_char(
                        cid,
                        "OnWarpFinished",
                        [{"$py": "Integer", "val": sid}, {"$py": "Integer", "val": ch["shipTypeID"]}],
                    )
                self._emit_set_state(cid)
                return None

            if service == "trademgr":
                return self._handle_trade(session_id, cid, method, args, bound_id=bound_id)
            if service in ("fleetMgr", "fleetObjectHandler"):
                return self._handle_fleet(cid, method, args)

            raise ValueError("UnimplementedRPC: %s.%s" % (service, method))

    def _handle_trade(self, session_id: int, cid: int, method: str, args: list, bound_id=None):
        if method == "InitiateTrade":
            partner_id = int(args[0])
            station_id = int(args[1]) if len(args) > 1 else 60003760
            tid = self._alloc_id()
            self.trades[tid] = {
                "trade_id": tid,
                "station_id": station_id,
                "char_a": cid,
                "char_b": partner_id,
                "items_a": [],
                "items_b": [],
                "money_a": 0.0,
                "money_b": 0.0,
                "accept_a": False,
                "accept_b": False,
                "completed": False,
                "cancelled": False,
            }
            bid_a = self._bind(session_id, "trademgr", tid)
            p_sess_id = self.char_to_session.get(partner_id)
            bid_b = self._bind(p_sess_id, "trademgr", tid) if p_sess_id else self._alloc_id()
            omit_init = self.fault_omit_on_trade_initiate
            if not omit_init and self.fault_omit_on_trade_initiate_count > 0:
                self.fault_omit_on_trade_initiate_count -= 1
                omit_init = True
            if not omit_init:
                self.emit_to_char(
                    partner_id,
                    "OnTradeInitiate",
                    [
                        {"$py": "Integer", "val": cid},
                        {
                            "$py": "SubStruct",
                            "val": {
                                "$py": "SubStream",
                                "val": {
                                    "$py": "Tuple",
                                    "val": [
                                        {"$py": "AsciiString", "val": "N=1001:%d" % bid_b},
                                        {"$py": "Integer", "val": 1},
                                    ],
                                },
                            },
                        },
                        {"$py": "List", "val": []},
                    ],
                )
            return ("N=1001:%d" % bid_a).encode("ascii")

        if bound_id is not None:
            entry = self.bound_objects.get((session_id, bound_id))
            if entry is None:
                raise ValueError("InvalidBoundObject: Bound object %d does not exist" % bound_id)
            _, tid = entry
            action_args = args
        elif args and isinstance(args[0], int) and args[0] in self.trades:
            tid = int(args[0])
            action_args = args[1:]
        else:
            raise ValueError("TradeNotFound: missing trade")

        tr = self.trades.get(tid)
        if not tr or tr["completed"] or tr["cancelled"]:
            raise ValueError("CustomInfo: Trade session is already closed")
        is_a = cid == tr["char_a"]
        if not is_a and cid != tr["char_b"]:
            raise ValueError("AccessDenied: not a trader")

        if method == "List":
            return {"tradeContainerID": tid, "stationID": tr["station_id"], "completed": tr["completed"], "cancelled": tr["cancelled"]}

        if method == "AddItem":
            iid = int(action_args[0])
            if iid in self.locked_trade_items:
                raise ValueError("ItemLocked: item %d is still locked by another trade" % iid)
            qty = int(action_args[1]) if len(action_args) > 1 else self.items[iid]["quantity"]
            it = self.items[iid]
            if it["ownerID"] != cid or it["locationID"] != tr["station_id"] or qty <= 0 or qty > it["quantity"]:
                raise ValueError("InvalidTradeItem: cannot stage %d x%d" % (iid, qty))
            (tr["items_a"] if is_a else tr["items_b"]).append((iid, qty))
            tr["accept_a"] = False
            tr["accept_b"] = False
            for p in (tr["char_a"], tr["char_b"]):
                self.emit_to_char(p, "OnTradeOfferReset", [{"$py": "Integer", "val": tid}, {"$py": "Bool", "val": False}])
            return {"tradeContainerID": tid, "completed": False}

        if method == "OfferMoney":
            amt = float(action_args[0])
            if amt < 0 or self.chars[cid]["balance"] < amt:
                raise ValueError("NotEnoughMoney: invalid money offer")
            if is_a:
                tr["money_a"] = amt
            else:
                tr["money_b"] = amt
            tr["accept_a"] = False
            tr["accept_b"] = False
            for p in (tr["char_a"], tr["char_b"]):
                self.emit_to_char(p, "OnTradeOfferReset", [{"$py": "Integer", "val": tid}, {"$py": "Bool", "val": False}])
                self.emit_to_char(
                    p,
                    "OnTradeMoneyOffer",
                    [
                        {"$py": "Integer", "val": tid},
                        {"$py": "List", "val": [{"$py": "Real", "val": tr["money_a"]}, {"$py": "Real", "val": tr["money_b"]}]},
                    ],
                )
            return {"tradeContainerID": tid, "completed": False}

        if method == "Abort":
            tr["cancelled"] = True
            self._release_bound_objects_for_object("trademgr", tid)
            for p in (tr["char_a"], tr["char_b"]):
                self.emit_to_char(p, "OnTradeCancel", [{"$py": "Integer", "val": tid}])
            return {"tradeContainerID": tid, "cancelled": True, "completed": False}

        if method == "MakeOffer":
            acc = bool(action_args[0]) if action_args else True
            if is_a:
                tr["accept_a"] = acc
            else:
                tr["accept_b"] = acc
            if tr["accept_a"] and tr["accept_b"]:
                net_to_b = tr["money_a"] - tr["money_b"]
                self.chars[tr["char_a"]]["balance"] -= net_to_b
                self.chars[tr["char_b"]]["balance"] += net_to_b
                for _src, dst, entries in (
                    (tr["char_a"], tr["char_b"], tr["items_a"]),
                    (tr["char_b"], tr["char_a"], tr["items_b"]),
                ):
                    for iid, qty in entries:
                        it = self.items[iid]
                        if qty < it["quantity"]:
                            if not self.fault_duplicate_trade1_item:
                                it["quantity"] -= qty
                            new_iid = self._alloc_id()
                            self.items[new_iid] = {
                                "itemID": new_iid,
                                "typeID": it["typeID"],
                                "ownerID": dst,
                                "locationID": tr["station_id"],
                                "flagID": 4,
                                "quantity": qty,
                                "singleton": 0,
                            }
                        else:
                            it["ownerID"] = dst
                tr["completed"] = True
                self._release_bound_objects_for_object("trademgr", tid)
                for p in (tr["char_a"], tr["char_b"]):
                    self.emit_to_char(p, "OnTradeComplete", [{"$py": "Integer", "val": tid}, {"$py": "List", "val": []}])
            return {"tradeContainerID": tid, "completed": tr["completed"], "cancelled": False}

        raise ValueError("Unimplemented trade method %s" % method)

    def _handle_fleet(self, cid: int, method: str, args: list):
        if method == "CreateFleet":
            fid = self._alloc_id()
            wid = self._alloc_id()
            sid = self._alloc_id()
            self.fleets[fid] = {
                "fleetID": fid,
                "bossID": cid,
                "members": {cid: {"charID": cid, "wingID": wid, "squadID": sid, "role": 1}},
                "wings": {wid: {"wingID": wid, "name": "Wing 1"}},
                "squads": {sid: {"squadID": sid, "wingID": wid, "name": "Squad 1"}},
                "invites": set(),
            }
            self.emit_to_char(cid, "OnFleetJoin", [{"$py": "Integer", "val": cid}])
            return {"fleetID": fid, "bossID": cid, "wingID": wid, "squadID": sid}

        if method == "Invite":
            target = int(args[0])
            fl = next((f for f in self.fleets.values() if cid in f["members"]), None)
            if not fl:
                raise ValueError("NotInFleet: caller not in fleet")
            fl["invites"].add(target)
            self.fleet_invites[target] = fl["fleetID"]
            self.emit_to_char(
                target,
                "OnFleetInvite",
                [
                    {"$py": "Integer", "val": fl["fleetID"]},
                    {"$py": "Integer", "val": cid},
                    {"$py": "String", "val": "AskJoinFleet"},
                    {"$py": "Dict", "val": []},
                ],
            )
            return {"fleetID": fl["fleetID"], "invitedCharacterID": target}

        if method == "AcceptInvite":
            self.accept_invite_attempts += 1
            fid = int(args[0])
            fl = self.fleets.get(fid)
            if not fl or cid not in fl["invites"]:
                raise ValueError("NoFleetInvite: no pending invite for %d" % fid)
            if self.fault_accept_invite_session_timer_rejects > 0:
                self.fault_accept_invite_session_timer_rejects -= 1
                # Matches fleets.rs:949-961: reject BEFORE removing cid from fl["invites"]
                raise ValueError("SessionChangeTimerActive: Session change timer is active")
            fl["invites"].discard(cid)
            self.fleet_invites.pop(cid, None)
            wid = next(iter(fl["wings"].keys()))
            sid = next(iter(fl["squads"].keys()))
            fl["members"][cid] = {"charID": cid, "wingID": wid, "squadID": sid, "role": 4}
            for mid in fl["members"]:
                self.emit_to_char(mid, "OnFleetJoin", [{"$py": "Integer", "val": cid}])
            return {"fleetID": fid, "characterID": cid, "wingID": wid, "squadID": sid, "role": 4}

        if method == "GetFleetID":
            fl = next((f for f in self.fleets.values() if cid in f["members"]), None)
            return fl["fleetID"] if fl else None

        if method == "GetInitState":
            fl = next((f for f in self.fleets.values() if cid in f["members"]), None)
            if not fl:
                raise ValueError("NotInFleet: not in fleet")
            wings_wire = {}
            squad_rows = []
            for wid, winfo in fl["wings"].items():
                w_squads = {}
                for sid, sinfo in fl["squads"].items():
                    if int(sinfo.get("wingID", 0)) == int(wid):
                        w_squads[sid] = {
                            "squadID": sid,
                            "wingID": int(wid),
                            "name": sinfo.get("name", "Squad"),
                            "commanderID": None,
                        }
                        squad_rows.append([sid, int(wid), sinfo.get("name", "Squad"), None])
                wings_wire[wid] = {
                    "wingID": int(wid),
                    "name": winfo.get("name", "Wing"),
                    "commanderID": None,
                    "squads": w_squads,
                }
            # Match real `eve-server` `handle_get_init_state` (`fleet_social.rs:1329-1336`):
            # `wings` is a dict with nested `squads`, and `squads` is a `PyRep::Rowset`.
            enc = evomu_bridge.to_pyrep_json
            return {
                "$py": "KeyVal",
                "val": {
                    "fleetID": enc(fl["fleetID"]),
                    "bossID": enc(fl["bossID"]),
                    "members": enc(copy.deepcopy(fl["members"])),
                    "wings": enc(wings_wire),
                    "squads": {
                        "$py": "Rowset",
                        "val": {
                            "columns": ["squadID", "wingID", "name", "commanderID"],
                            "rows": [[enc(cell) for cell in row] for row in squad_rows],
                        },
                    },
                },
            }

        if method == "CreateWing":
            fl = next((f for f in self.fleets.values() if cid in f["members"]), None)
            wid = self._alloc_id()
            fl["wings"][wid] = {"wingID": wid, "name": str(args[0]) if args else "Wing"}
            for mid in fl["members"]:
                self.emit_to_char(mid, "OnFleetWingAdded", [{"$py": "Integer", "val": wid}])
            return {"fleetID": fl["fleetID"], "wingID": wid}

        if method == "CreateSquad":
            fl = next((f for f in self.fleets.values() if cid in f["members"]), None)
            wid = int(args[0])
            sid = self._alloc_id()
            fl["squads"][sid] = {"squadID": sid, "wingID": wid, "name": str(args[1]) if len(args) > 1 else "Squad"}
            for mid in fl["members"]:
                self.emit_to_char(
                    mid,
                    "OnFleetSquadAdded",
                    [{"$py": "Integer", "val": wid}, {"$py": "Integer", "val": sid}],
                )
            return {"fleetID": fl["fleetID"], "wingID": wid, "squadID": sid}

        if method == "MoveMember":
            if self.fault_move_member_session_delay_once:
                self.fault_move_member_session_delay_once = False
                raise ValueError("SessionChangeDelay: session change in progress")
            fl = next((f for f in self.fleets.values() if cid in f["members"]), None)
            target, wid, sid, role = int(args[0]), int(args[1]), int(args[2]), int(args[3])
            eff_role = 4 if self.fault_ignore_squad_commander_role else role
            fl["members"][target] = {"charID": target, "wingID": wid, "squadID": sid, "role": eff_role}
            self.emit_to_char(target, "OnFleetMove", [])
            return {"fleetID": fl["fleetID"], "characterID": target}

        if method == "SendBroadcast":
            fl = next((f for f in self.fleets.values() if cid in f["members"]), None)
            if not fl:
                raise ValueError("NotInFleet: not in fleet")
            b_name = str(args[0])
            scope = int(args[1]) if len(args) > 1 and args[1] is not None else 0
            item_id = int(args[2]) if len(args) > 2 and args[2] is not None else None
            type_id = int(args[3]) if len(args) > 3 and args[3] is not None else None
            sys_id = self.chars[cid]["solarSystemID"]
            recipients = sorted(fl["members"].keys())
            if not self.fault_drop_fleet_broadcast:
                for mid in recipients:
                    self.emit_to_char(
                        mid,
                        "OnFleetBroadcast",
                        [
                            {"$py": "String", "val": b_name},
                            {"$py": "Integer", "val": scope},
                            {"$py": "Integer", "val": cid},
                            {"$py": "Integer", "val": sys_id},
                            {"$py": "Integer", "val": item_id} if item_id is not None else {"$py": "None"},
                            {"$py": "Integer", "val": type_id} if type_id is not None else {"$py": "None"},
                        ],
                    )
            rep = {
                "fleetID": fl["fleetID"],
                "broadcast": b_name,
                "broadcastType": b_name,
                "senderID": cid,
                "scope": scope,
                "itemID": item_id,
            }
            if not self.fault_omit_broadcast_recipient_ids:
                rep["recipientIDs"] = recipients
            return rep

        if method in ("FleetWarp", "WarpFleet"):
            fl = next((f for f in self.fleets.values() if cid in f["members"]), None)
            if not fl:
                raise ValueError("NotInFleet: not in fleet")
            dest_id = int(args[0])
            dest_pos = self._grid_pos(dest_id)
            warped_ids = []
            landings = []
            for idx, mid in enumerate(sorted(fl["members"].keys())):
                if self.fault_omit_partner_from_fleet_warp and mid != cid:
                    continue
                ship_id = self.chars[mid]["shipID"]
                offset = float(idx) * 2500.0
                landing = (dest_pos[0] + offset, dest_pos[1], dest_pos[2])
                self.ship_mode[ship_id] = probes.DST_BALL_WARP
                self.pending_warp_dest[ship_id] = (dest_id, landing)
                if not (self.fault_omit_partner_from_active_warps and mid != cid):
                    self.active_warps[ship_id] = mid
                warped_ids.append(mid)
                landings.append([mid, landing[0], landing[1], landing[2]])
            return {
                "status": "FleetWarpInitiated",
                "fleetID": fl["fleetID"],
                "destinationID": dest_id,
                "warpCount": len(warped_ids),
                "warpedMembers": len(warped_ids),
                "warpedMemberIDs": warped_ids,
                "skippedOptOutMemberIDs": [],
                "landingPositions": landings,
                "destinationX": dest_pos[0],
                "destinationY": dest_pos[1],
                "destinationZ": dest_pos[2],
            }

        if method == "LeaveFleet":
            fl = next((f for f in self.fleets.values() if cid in f["members"]), None)
            if not fl:
                raise ValueError("NotInFleet: not in fleet")
            fl["members"].pop(cid, None)
            return {"fleetID": fl["fleetID"], "left": True, "disbanded": len(fl["members"]) == 0}

        raise ValueError("Unimplemented fleet method %s" % method)


class _LoopbackBridgeServer(object):
    """Real TCP framing server speaking `evomu_bridge`'s 4-byte LE JSON protocol."""

    def __init__(self, router: _ProbeLoopbackRouter) -> None:
        self.router = router
        self.sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        self.sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        self.sock.bind(("127.0.0.1", 0))
        self.port = self.sock.getsockname()[1]
        self.sock.listen(16)
        self.sock.settimeout(0.2)
        self._stop = threading.Event()
        self._next_sid = 1
        self._client_socks: list = []
        self._threads: list = []
        self._accept_thread = threading.Thread(target=self._accept_loop, daemon=True)

    def start(self) -> None:
        self._accept_thread.start()

    def stop(self) -> None:
        self._stop.set()
        try:
            self.sock.close()
        except Exception:
            pass
        for cs in list(self._client_socks):
            try:
                cs.close()
            except Exception:
                pass
        self._accept_thread.join(timeout=2.0)
        for t in list(self._threads):
            t.join(timeout=1.0)

    def _accept_loop(self) -> None:
        while not self._stop.is_set():
            try:
                conn, _ = self.sock.accept()
            except socket.timeout:
                continue
            except OSError:
                break
            sid = self._next_sid
            self._next_sid += 1
            self._client_socks.append(conn)
            t = threading.Thread(target=self._serve_client, args=(sid, conn), daemon=True)
            self._threads.append(t)
            t.start()

    @staticmethod
    def _recv_exact(conn: socket.socket, n: int):
        buf = bytearray()
        while len(buf) < n:
            chunk = conn.recv(n - len(buf))
            if not chunk:
                return None
            buf.extend(chunk)
        return bytes(buf)

    def _serve_client(self, sid: int, conn: socket.socket) -> None:
        send_lock = threading.Lock()

        def _send_frame(obj: dict) -> None:
            raw = json.dumps(obj).encode("utf-8")
            pkt = struct.pack("<I", len(raw)) + raw
            with send_lock:
                try:
                    conn.sendall(pkt)
                except OSError:
                    pass

        def _send_event(event_name: str, pyrep_args: list) -> None:
            _send_frame({"kind": "ServerEvent", "tick": 1, "event": event_name, "args": pyrep_args})

        self.router.register_session(sid, _send_event)
        try:
            while not self._stop.is_set():
                hdr = self._recv_exact(conn, 4)
                if not hdr:
                    break
                length = struct.unpack("<I", hdr)[0]
                body = self._recv_exact(conn, length)
                if not body:
                    break
                msg = json.loads(body.decode("utf-8"))
                req_id = msg.get("req_id", 0)
                service = msg.get("service", "")
                method = msg.get("method", "")
                args = [evomu_bridge.from_pyrep_json(a) for a in (msg.get("args") or [])]
                kwargs = {k: evomu_bridge.from_pyrep_json(v) for k, v in (msg.get("kwargs") or {}).items()}
                bound_id = msg.get("bound_id")
                try:
                    result = self.router.handle_rpc(sid, service, method, args, kwargs, bound_id=bound_id)
                    encoded = (
                        result
                        if isinstance(result, dict) and "$py" in result
                        else evomu_bridge.to_pyrep_json(result)
                    )
                    reply = {"Ok": encoded}
                except Exception as exc:
                    err_str = str(exc)
                    code = err_str.split(":", 1)[0] if ":" in err_str else type(exc).__name__
                    reply = {"Err": {"code": code, "message": err_str}}
                _send_frame({"kind": "RpcResponse", "req_id": req_id, "result": reply})
        except Exception:
            pass
        finally:
            self.router.unregister_session(sid)
            try:
                conn.close()
            except Exception:
                pass


# ---------------------------------------------------------------------------
# 1. Binary Destiny `SetState['state']` Decoder Tests (REV-1241-P1-01)
# ---------------------------------------------------------------------------


class TestDestinyBinaryStateDecoder(unittest.TestCase):
    def test_decode_all_13_destiny_ball_modes_and_non_free_stop_roundtrip(self):
        ball_specs = [
            {"id": 1001, "mode": probes.DST_BALL_GOTO, "position": (10.0, 20.0, 30.0), "direction": (10.0 + 1e16, 20.0, 30.0)},
            {"id": 1002, "mode": probes.DST_BALL_FOLLOW, "position": (1.0, 2.0, 3.0), "target_id": 50001249, "follow_range": 2500.0},
            {"id": 1003, "mode": probes.DST_BALL_STOP, "position": PERIMETER_GATE_POS, "velocity": (1.5, -2.5, 0.5)},
            {"id": 1004, "mode": probes.DST_BALL_STOP, "position": (50.0, 60.0, 70.0), "flags": probes.BALL_FLAG_IS_MASSIVE | probes.BALL_FLAG_IS_INTERACTIVE},
            {"id": 1005, "mode": probes.DST_BALL_WARP, "position": DEEP_SPACE_MID_POS, "warp_destination": SOBASEKI_GATE_POS, "warp_speed_milli_au_s": 4500},
            {"id": 1006, "mode": probes.DST_BALL_ORBIT, "position": (5.0, 6.0, 7.0), "target_id": 60003760, "follow_range": 5000.0},
            {"id": 1007, "mode": probes.DST_BALL_MISSILE, "position": (8.0, 9.0, 10.0), "target_id": 1003, "owner_id": 90000001, "direction": (0.0, 1.0, 0.0)},
            {"id": 1008, "mode": probes.DST_BALL_MUSHROOM, "position": (11.0, 12.0, 13.0), "follow_range": 15000.0, "owner_id": 90000001},
            {"id": 1009, "mode": probes.DST_BALL_BOID, "position": (14.0, 15.0, 16.0)},
            {"id": 1010, "mode": probes.DST_BALL_TROLL, "position": (17.0, 18.0, 19.0), "effect_stamp": 77},
            {"id": 1011, "mode": probes.DST_BALL_MINIBALL, "position": (20.0, 21.0, 22.0)},
            {"id": 1012, "mode": probes.DST_BALL_FIELD, "position": (23.0, 24.0, 25.0)},
            {"id": 1013, "mode": probes.DST_BALL_RIGID, "position": SOBASEKI_GATE_POS, "radius": 5000.0},
            {"id": 1014, "mode": probes.DST_BALL_FORMATION, "position": (26.0, 27.0, 28.0), "target_id": 1003, "follow_range": 1000.0, "effect_stamp": 42},
        ]
        raw = probes.encode_destiny_state_buffer(ball_specs, packet_type=0, stamp=1234)
        ptype, stamp, decoded = probes.decode_destiny_state_buffer(raw)

        self.assertEqual(ptype, 0)
        self.assertEqual(stamp, 1234)
        self.assertEqual(len(decoded), len(ball_specs))
        self.assertAlmostEqual(decoded[1001]["direction"][0], 1.0, places=5)
        self.assertEqual(decoded[1002]["target_id"], 50001249)
        self.assertEqual(decoded[1003]["position"], PERIMETER_GATE_POS)
        self.assertEqual(decoded[1003]["velocity"], (1.5, -2.5, 0.5))
        self.assertIsNone(decoded[1004]["velocity"])  # non-free STOP omits DataSector
        self.assertEqual(decoded[1005]["mode"], probes.DST_BALL_WARP)
        self.assertEqual(decoded[1005]["warp_destination"], SOBASEKI_GATE_POS)
        self.assertEqual(decoded[1005]["warp_speed_milli_au_s"], 4500)
        self.assertEqual(decoded[1013]["mode"], probes.DST_BALL_RIGID)
        self.assertIsNone(decoded[1013]["mass"])  # RIGID omits MassSector & DataSector
        self.assertEqual(decoded[1013]["position"], SOBASEKI_GATE_POS)
        self.assertEqual(decoded[1014]["target_id"], 1003)

    def test_decode_rejects_corrupt_buffers_and_ignores_invented_dict_keys(self):
        with self.assertRaises(ValueError):
            probes.decode_destiny_state_buffer(b"\x00\x01")
        with self.assertRaises(ValueError):
            probes.decode_destiny_state_buffer(struct.pack("<BI", 0, 1) + b"\x01\x02\x03")
        # Unknown mode byte 99
        bad_mode = struct.pack("<BI", 0, 1) + struct.pack("<qBfdddB", 55, 99, 10.0, 0.0, 0.0, 0.0, 0) + struct.pack("<dBqiiB", 1.0, 0, -1, 0, -1, 0xFF)
        with self.assertRaises(ValueError):
            probes.decode_destiny_state_buffer(bad_mode)

        # Invented dict keys without binary `state` bytes MUST fail closed
        fake_kv = {
            "ego": 100000001,
            "ballModes": {100000001: 2},
            "ballPositions": {100000001: list(SOBASEKI_GATE_POS)},
            "balls": {100000001: {"mode": 2, "position": list(SOBASEKI_GATE_POS)}},
            "slims": [{"itemID": 100000001, "mode": 2, "position": list(SOBASEKI_GATE_POS)}],
        }
        balls, err = probes.decode_set_state_balls(fake_kv)
        self.assertIsNone(balls)
        self.assertIn("missing binary 'state'", err)


# ---------------------------------------------------------------------------
# 2. Declarative JSON Spec & CLI `--spec` Validation Tests (REV-1241-P1-02)
# ---------------------------------------------------------------------------


class TestProbeSpecsValidation(unittest.TestCase):
    def test_both_probe_json_specs_load_and_validate(self):
        spec10 = probes.load_probe_spec(probes.PROBE_10_ID, expected_probe_id=probes.PROBE_10_ID)
        spec11 = probes.load_probe_spec(probes.PROBE_11_ID, expected_probe_id=probes.PROBE_11_ID)

        self.assertEqual(spec10["probe_number"], 10)
        self.assertEqual(spec10["issue"], 1241)
        self.assertEqual(spec10["players"], 2)
        self.assertIn(1188, spec10["dependencies"])
        self.assertIn(1203, spec10["dependencies"])
        self.assertFalse(spec10["starting_state"]["primary"]["is_gm"])
        self.assertFalse(spec10["starting_state"]["partner"]["is_gm"])

        self.assertEqual(spec11["probe_number"], 11)
        self.assertEqual(spec11["issue"], 1241)
        self.assertEqual(spec11["players"], 2)
        self.assertIn(1175, spec11["dependencies"])
        self.assertIn(1203, spec11["dependencies"])
        self.assertEqual(spec11["parameters"]["partner_target_role"], 3)
        self.assertEqual(spec11["parameters"]["broadcast_name"], "AlignTo")
        self.assertTrue(spec11["oracles"]["fleet_warp_active_warps_contract"]["require_on_warp_finished"])
        self.assertTrue(spec11["oracles"]["align_to_broadcast"]["reply_includes_partner_recipient"])

        for spec in (spec10, spec11):
            for step in spec["steps"]:
                self.assertIsInstance(step.get("action"), dict)
                self.assertEqual(step["action"].get("type"), "wait")
                self.assertTrue(str(step.get("probe_op") or "").strip())
                self.assertIsInstance(step.get("probe_checks"), dict)
                self.assertTrue(step["probe_checks"])
                self.assertFalse(step.get("setup", False))
                self.assertFalse(step.get("time_control", False))

    def test_probe_10_and_11_json_pass_playtester_load_and_evaluate_checks(self):
        pt10 = playtester.load_scenario_file(probes.PROBE_10_SPEC_PATH)
        pt11 = playtester.load_scenario_file(probes.PROBE_11_SPEC_PATH)
        self.assertEqual(pt10["id"], probes.PROBE_10_ID)
        self.assertEqual(pt11["id"], probes.PROBE_11_ID)
        self.assertEqual(len(pt10["steps"]), 9)
        self.assertEqual(len(pt11["steps"]), 9)
        self.assertEqual(pt10["declared_setup_steps"], [])
        self.assertEqual(pt11["declared_setup_steps"], [])

        def _ok_exec(calls, scatters=()):
            return {
                "action_ok": True,
                "flight_recorder": {
                    "macho_calls": [
                        {"service": svc, "method": meth, "status": "OK"}
                        for svc, meth in calls
                    ],
                    "scatters_observed": list(scatters),
                    "log_exceptions": [],
                    "quasar_errors": [],
                    "macho_exceptions": [],
                },
            }

        by10 = {s["id"]: s for s in pt10["steps"]}
        ok10_inputs = {
            "connect_and_snapshot_t0": _ok_exec(
                [
                    ("charMgr", "GetCharacterInfo"),
                    ("charMgr", "GetCharacterInfo"),
                    ("account", "GetCashBalance"),
                    ("account", "GetCashBalance"),
                    ("invbroker", "MachoBindObject"),
                    ("invbroker", "MachoBindObject"),
                ]
            ),
            "trade1_initiate": _ok_exec(
                [("trademgr", "InitiateTrade"), ("trademgr", "List")],
                scatters=["OnTradeInitiate"],
            ),
            "trade1_primary_offer_stack_and_isk": _ok_exec(
                [("trademgr", "AddItem"), ("trademgr", "OfferMoney")],
                scatters=["OnTradeOfferReset", "OnTradeMoneyOffer"],
            ),
            "trade1_partner_offer_isk": _ok_exec(
                [("trademgr", "OfferMoney")],
                scatters=["OnTradeMoneyOffer"],
            ),
            "trade1_both_accept": _ok_exec(
                [("trademgr", "MakeOffer"), ("trademgr", "MakeOffer")],
                scatters=["OnTradeComplete"],
            ),
            "trade1_verify_conservation": _ok_exec(
                [
                    ("account", "GetCashBalance"),
                    ("account", "GetCashBalance"),
                    ("invbroker", "MachoBindObject"),
                    ("invbroker", "MachoBindObject"),
                ]
            ),
            "trade2_initiate_and_stage": _ok_exec(
                [
                    ("trademgr", "InitiateTrade"),
                    ("trademgr", "List"),
                    ("trademgr", "AddItem"),
                    ("trademgr", "OfferMoney"),
                ],
                scatters=["OnTradeInitiate"],
            ),
            "trade2_partner_disconnect_mid_trade": _ok_exec([], scatters=["OnTradeCancel"]),
            "trade2_verify_rollback_and_zero_escrow": {
                "action_ok": True,
                "flight_recorder": {
                    "macho_calls": [
                        {"service": "trademgr", "method": "MakeOffer", "status": "ERR", "error": "TradeClosed"},
                        {"service": "account", "method": "GetCashBalance", "status": "OK"},
                        {"service": "account", "method": "GetCashBalance", "status": "OK"},
                        {"service": "invbroker", "method": "MachoBindObject", "status": "OK"},
                        {"service": "invbroker", "method": "MachoBindObject", "status": "OK"},
                        {"service": "trademgr", "method": "InitiateTrade", "status": "OK"},
                        {"service": "trademgr", "method": "AddItem", "status": "OK"},
                        {"service": "trademgr", "method": "Abort", "status": "OK"},
                    ],
                    "scatters_observed": ["OnTradeCancel"],
                    "log_exceptions": [],
                    "quasar_errors": [],
                    "macho_exceptions": [
                        {"service": "trademgr", "method": "MakeOffer", "error": "TradeClosed"},
                    ],
                },
            },
        }
        self.assertEqual(set(ok10_inputs.keys()), set(by10.keys()))
        for sid, exec_res in ok10_inputs.items():
            passed, fail_key, reason = playtester.evaluate_scenario_checks(
                by10[sid]["checks"], {}, {}, exec_res
            )
            self.assertTrue(passed, "Probe 10 step %s failed (%s: %s)" % (sid, fail_key, reason))

        # Fail-closed negative checks on Probe 10 steps
        # 1) Single MakeOffer instead of 2 on trade1_both_accept fails rpc_sent
        bad_accept = copy.deepcopy(ok10_inputs["trade1_both_accept"])
        bad_accept["flight_recorder"]["macho_calls"] = [
            {"service": "trademgr", "method": "MakeOffer", "status": "OK"}
        ]
        ok_ba, fk_ba, _ = playtester.evaluate_scenario_checks(
            by10["trade1_both_accept"]["checks"], {}, {}, bad_accept
        )
        self.assertFalse(ok_ba)
        self.assertEqual(fk_ba, "rpc_sent")

        # 2) Missing OnTradeCancel fails notification_received on disconnect step
        bad_disc = copy.deepcopy(ok10_inputs["trade2_partner_disconnect_mid_trade"])
        bad_disc["flight_recorder"]["scatters_observed"] = []
        ok_bd, fk_bd, _ = playtester.evaluate_scenario_checks(
            by10["trade2_partner_disconnect_mid_trade"]["checks"], {}, {}, bad_disc
        )
        self.assertFalse(ok_bd)
        self.assertEqual(fk_bd, "notification_received")

        # 3) Stale MakeOffer unexpectedly succeeding (no ERR) fails expect_error_reply on step 9
        bad_stale_ok = copy.deepcopy(ok10_inputs["trade2_verify_rollback_and_zero_escrow"])
        bad_stale_ok["flight_recorder"]["macho_calls"][0]["status"] = "OK"
        bad_stale_ok["flight_recorder"]["macho_exceptions"] = []
        ok_so, fk_so, _ = playtester.evaluate_scenario_checks(
            by10["trade2_verify_rollback_and_zero_escrow"]["checks"], {}, {}, bad_stale_ok
        )
        self.assertFalse(ok_so)
        self.assertEqual(fk_so, "expect_error_reply")

        # 4) Unexpected ERR on Abort during step 9 still fails no_error_reply
        bad_abort_err = copy.deepcopy(ok10_inputs["trade2_verify_rollback_and_zero_escrow"])
        bad_abort_err["flight_recorder"]["macho_calls"][-1]["status"] = "ERR"
        bad_abort_err["flight_recorder"]["macho_exceptions"].append(
            {"service": "trademgr", "method": "Abort", "error": "TradeLocked"}
        )
        ok_ae, fk_ae, _ = playtester.evaluate_scenario_checks(
            by10["trade2_verify_rollback_and_zero_escrow"]["checks"], {}, {}, bad_abort_err
        )
        self.assertFalse(ok_ae)
        self.assertEqual(fk_ae, "no_error_reply")

        by11 = {s["id"]: s for s in pt11["steps"]}
        ok11_inputs = {
            "connect_and_form_fleet": _ok_exec(
                [
                    ("charMgr", "GetCharacterInfo"),
                    ("charMgr", "GetCharacterInfo"),
                    ("fleetMgr", "CreateFleet"),
                ],
                scatters=["OnFleetJoin"],
            ),
            "invite_and_accept_partner": _ok_exec(
                [("fleetMgr", "Invite"), ("fleetMgr", "AcceptInvite")],
                scatters=["OnFleetInvite", "OnFleetJoin"],
            ),
            "create_wing_and_squad": _ok_exec(
                [("fleetObjectHandler", "CreateWing"), ("fleetObjectHandler", "CreateSquad")],
                scatters=["OnFleetWingAdded", "OnFleetSquadAdded"],
            ),
            "promote_partner_to_squad_commander": _ok_exec(
                [
                    ("fleetObjectHandler", "MoveMember"),
                    ("fleetMgr", "GetInitState"),
                    ("fleetMgr", "GetInitState"),
                ],
                scatters=["OnFleetMove"],
            ),
            "undock_both_to_staging_gate": _ok_exec(
                [
                    ("stationSvc", "Undock"),
                    ("stationSvc", "Undock"),
                    ("beyonce", "MachoBindObject"),
                    ("beyonce", "MachoBindObject"),
                    ("beyonce", "CmdWarpToStuff"),
                    ("beyonce", "CmdWarpToStuff"),
                    ("beyonce", "UpdateStateRequest"),
                    ("beyonce", "UpdateStateRequest"),
                ],
                scatters=["DoDestinyUpdate"],
            ),
            "send_align_to_broadcast": _ok_exec(
                [("fleetMgr", "SendBroadcast")],
                scatters=["OnFleetBroadcast"],
            ),
            "execute_fleet_warp": _ok_exec(
                [("fleetMgr", "FleetWarp")],
                scatters=["DoDestinyUpdate"],
            ),
            "mid_warp_update_state_probe": _ok_exec(
                [("beyonce", "UpdateStateRequest"), ("beyonce", "UpdateStateRequest")]
            ),
            "verify_fleet_warp_arrival_together": _ok_exec(
                [("beyonce", "UpdateStateRequest"), ("beyonce", "UpdateStateRequest")],
                scatters=["OnWarpFinished", "DoDestinyUpdate"],
            ),
        }
        self.assertEqual(set(ok11_inputs.keys()), set(by11.keys()))
        for sid, exec_res in ok11_inputs.items():
            passed, fail_key, reason = playtester.evaluate_scenario_checks(
                by11[sid]["checks"], {}, {}, exec_res
            )
            self.assertTrue(passed, "Probe 11 step %s failed (%s: %s)" % (sid, fail_key, reason))

        # Fail-closed negative checks on Probe 11 steps
        bad_bc = copy.deepcopy(ok11_inputs["send_align_to_broadcast"])
        bad_bc["flight_recorder"]["scatters_observed"] = []
        ok_bc, fk_bc, _ = playtester.evaluate_scenario_checks(
            by11["send_align_to_broadcast"]["checks"], {}, {}, bad_bc
        )
        self.assertFalse(ok_bc)
        self.assertEqual(fk_bc, "notification_received")

        bad_wf = copy.deepcopy(ok11_inputs["verify_fleet_warp_arrival_together"])
        bad_wf["flight_recorder"]["scatters_observed"] = ["DoDestinyUpdate"]
        ok_wf, fk_wf, _ = playtester.evaluate_scenario_checks(
            by11["verify_fleet_warp_arrival_together"]["checks"], {}, {}, bad_wf
        )
        self.assertFalse(ok_wf)
        self.assertEqual(fk_wf, "notification_received")

        bad_mid_exc = copy.deepcopy(ok11_inputs["mid_warp_update_state_probe"])
        bad_mid_exc["flight_recorder"]["log_exceptions"] = ["Traceback (most recent call last): boom"]
        ok_me, fk_me, _ = playtester.evaluate_scenario_checks(
            by11["mid_warp_update_state_probe"]["checks"], {}, {}, bad_mid_exc
        )
        self.assertFalse(ok_me)
        self.assertEqual(fk_me, "no_client_exception")

    def test_invalid_spec_mutations_and_cross_probe_mismatch_fail_closed(self):
        base10 = probes.load_probe_spec(probes.PROBE_10_ID)
        base11 = probes.load_probe_spec(probes.PROBE_11_ID)

        # Cross-probe mismatch via expected_probe_id
        with self.assertRaises(probes.ProbeSpecValidationError):
            probes.validate_probe_spec(base11, expected_probe_id=probes.PROBE_10_ID)
        with self.assertRaises(probes.ProbeSpecValidationError):
            probes.validate_probe_spec(base10, expected_probe_id=probes.PROBE_11_ID)
        with self.assertRaises(probes.ProbeSpecValidationError):
            probes.load_probe_spec(probes.PROBE_11_SPEC_PATH, expected_probe_id=probes.PROBE_10_ID)

        mutations = []
        m_ver = copy.deepcopy(base10)
        m_ver["schema_version"] = 2
        mutations.append(("bad schema_version", m_ver))

        m_gm = copy.deepcopy(base10)
        m_gm["starting_state"]["partner"]["is_gm"] = True
        mutations.append(("partner is_gm=True", m_gm))

        m_same_cid = copy.deepcopy(base10)
        m_same_cid["starting_state"]["partner"]["character_id"] = 90000001
        mutations.append(("duplicate character_id", m_same_cid))

        m_missing_1188 = copy.deepcopy(base10)
        m_missing_1188["dependencies"] = [1202, 1203]
        mutations.append(("missing 1188 dependency", m_missing_1188))

        m_forbidden_step = copy.deepcopy(base10)
        m_forbidden_step["steps"][0]["action"] = {"type": "advance_server_time"}
        mutations.append(("forbidden time_control step", m_forbidden_step))

        m_string_action = copy.deepcopy(base10)
        m_string_action["steps"][0]["action"] = "advance_server_time"
        mutations.append(("non-object legacy string action", m_string_action))

        m_slash_setup = copy.deepcopy(base10)
        m_slash_setup["steps"][0]["setup"] = True
        m_slash_setup["steps"][0]["action"] = {"type": "slash_command", "command": "/giveisk 90000001 1000"}
        mutations.append(("forbidden setup GM slash_command step", m_slash_setup))

        m_bad_probe_op = copy.deepcopy(base10)
        m_bad_probe_op["steps"][0]["probe_op"] = "clear_timers"
        mutations.append(("forbidden time-control probe_op", m_bad_probe_op))

        m_missing_probe_checks = copy.deepcopy(base10)
        m_missing_probe_checks["steps"][0]["probe_checks"] = {}
        mutations.append(("empty probe_checks", m_missing_probe_checks))

        m_unsupported_check = copy.deepcopy(base10)
        m_unsupported_check["steps"][0]["checks"] = {"unsupported_playtester_check": True}
        mutations.append(("unsupported playtester check key", m_unsupported_check))

        m_wrong_role = copy.deepcopy(base11)
        m_wrong_role["parameters"]["partner_target_role"] = 4
        mutations.append(("partner_target_role != 3", m_wrong_role))

        m_role_drift = copy.deepcopy(base11)
        m_role_drift["oracles"]["fleet_hierarchy"]["partner_role_equals"] = 2
        mutations.append(("oracle partner_role_equals != param role", m_role_drift))

        m_same_gate = copy.deepcopy(base11)
        m_same_gate["parameters"]["warp_destination_id"] = m_same_gate["parameters"]["staging_gate_id"]
        mutations.append(("staging gate equals destination", m_same_gate))

        m_missing_1175 = copy.deepcopy(base11)
        m_missing_1175["dependencies"] = [1202, 1203]
        mutations.append(("missing 1175 dependency", m_missing_1175))

        m_wrong_bc = copy.deepcopy(base11)
        m_wrong_bc["parameters"]["broadcast_name"] = "Target"
        mutations.append(("wrong broadcast_name", m_wrong_bc))

        m_dup_step = copy.deepcopy(base11)
        m_dup_step["steps"][1]["id"] = m_dup_step["steps"][0]["id"]
        mutations.append(("duplicate step id", m_dup_step))

        m_sys_drift = copy.deepcopy(base11)
        m_sys_drift["oracles"]["staging_on_same_gate"]["same_solar_system_id"] = 30002187
        mutations.append(("oracle staging same_solar_system_id != starting_state.solar_system_id", m_sys_drift))

        m_bc_drift = copy.deepcopy(base11)
        m_bc_drift["oracles"]["align_to_broadcast"]["broadcast_name"] = "Target"
        mutations.append(("oracle align_to_broadcast.broadcast_name != parameters.broadcast_name", m_bc_drift))

        m_nonzero_fee = copy.deepcopy(base10)
        m_nonzero_fee["oracles"]["trade1_conservation"]["stated_fees_isk"] = 50.0
        mutations.append(("non-zero stated_fees_isk on P2P trade", m_nonzero_fee))

        for label, bad_spec in mutations:
            with self.assertRaises(probes.ProbeSpecValidationError, msg=label):
                probes.validate_probe_spec(bad_spec)

    def test_cli_validate_and_live_reject_cross_probe_spec_without_keyerror(self):
        with tempfile.TemporaryDirectory() as tmp:
            out_ok = os.path.join(tmp, "specs_ok.json")
            buf = io.StringIO()
            with mock.patch.object(sys, "stdout", buf):
                rc = probes.main(["--probe", "all", "--validate-specs-only", "--out", out_ok])
            self.assertEqual(rc, 0)
            data = json.loads(Path(out_ok).read_text(encoding="utf-8"))
            self.assertTrue(data["ok"])
            self.assertEqual(data["verdict"], "PASS")

            # Cross-probe --spec in --validate-specs-only MUST exit 1 and fail closed
            out_x1 = os.path.join(tmp, "cross_validate.json")
            buf_x1 = io.StringIO()
            with mock.patch.object(sys, "stdout", buf_x1):
                rc_x1 = probes.main(
                    ["--probe", "10", "--spec", str(probes.PROBE_11_SPEC_PATH), "--validate-specs-only", "--out", out_x1]
                )
            self.assertEqual(rc_x1, 1)
            d_x1 = json.loads(Path(out_x1).read_text(encoding="utf-8"))
            self.assertFalse(d_x1["ok"])
            self.assertEqual(d_x1["verdict"], "FAIL")
            self.assertFalse(d_x1["probes"][probes.PROBE_10_ID]["ok"])
            self.assertIn("does not match expected probe", d_x1["probes"][probes.PROBE_10_ID]["error"])

            # Cross-probe --spec in LIVE mode MUST exit 1 with verdict JSON (never KeyError!)
            out_x2 = os.path.join(tmp, "cross_live.json")
            buf_x2 = io.StringIO()
            with mock.patch.object(sys, "stdout", buf_x2):
                rc_x2 = probes.main(
                    ["--probe", "10", "--spec", str(probes.PROBE_11_SPEC_PATH), "--out", out_x2]
                )
            self.assertEqual(rc_x2, 1)
            d_x2 = json.loads(Path(out_x2).read_text(encoding="utf-8"))
            self.assertFalse(d_x2["ok"])
            self.assertEqual(d_x2["verdict"], "FAIL")
            self.assertIn("does not match expected probe", d_x2["error"])

            # --spec with --probe all must fail closed
            buf_all = io.StringIO()
            with mock.patch.object(sys, "stdout", buf_all):
                rc_bad = probes.main(["--probe", "all", "--spec", str(probes.PROBE_10_SPEC_PATH)])
            self.assertEqual(rc_bad, 1)


# ---------------------------------------------------------------------------
# 3. Pure Oracle Unit Tests (Probe 10 & Probe 11 Positive + Adversarial Mutations)
# ---------------------------------------------------------------------------


def _snap(isk: float, items_by_id: dict, location_id: int = 60003760) -> dict:
    by_type: dict = {}
    for meta in items_by_id.values():
        tid = meta["type_id"]
        by_type[tid] = by_type.get(tid, 0) + meta["qty"]
    return {
        "isk": isk,
        "location_id": location_id,
        "items_by_type": by_type,
        "items_by_id": copy.deepcopy(items_by_id),
        "raw_item_count": len(items_by_id),
    }


class TestProbe10Oracles(unittest.TestCase):
    def setUp(self):
        self.a_t0 = _snap(
            1_000_000.0,
            {
                100000001: {"type_id": 587, "qty": 1, "singleton": True},
                200000001: {"type_id": 34, "qty": 500, "singleton": False},
            },
        )
        self.b_t0 = _snap(
            500_000.0,
            {
                100000002: {"type_id": 587, "qty": 1, "singleton": True},
                200000002: {"type_id": 34, "qty": 100, "singleton": False},
                200000003: {"type_id": 35, "qty": 50, "singleton": False},
            },
        )
        self.a_t1 = _snap(
            1_015_000.0,
            {
                100000001: {"type_id": 587, "qty": 1, "singleton": True},
                200000001: {"type_id": 34, "qty": 475, "singleton": False},
            },
        )
        self.b_t1 = _snap(
            485_000.0,
            {
                100000002: {"type_id": 587, "qty": 1, "singleton": True},
                200000002: {"type_id": 34, "qty": 100, "singleton": False},
                200000003: {"type_id": 35, "qty": 50, "singleton": False},
                600099: {"type_id": 34, "qty": 25, "singleton": False},
            },
        )

    def test_trade1_partial_split_and_full_transfer_pass(self):
        res = probes.verify_trade_completion_conservation(
            self.a_t0,
            self.a_t1,
            self.b_t0,
            self.b_t1,
            primary_offer_isk=10_000.0,
            partner_offer_isk=25_000.0,
            expected_a_to_b_by_type={34: 25},
            partner_initiate_bound_id=12,
            require_initiate_bound_id=True,
            primary_completed_notif=True,
            partner_completed_notif=True,
            require_complete_notifications=True,
        )
        self.assertTrue(res["ok"], res)
        self.assertTrue(res["isk_conserved"])
        self.assertTrue(res["items_conserved"])
        self.assertTrue(res["item_ids_conserved"])
        self.assertTrue(res["expected_transfer_verified"])
        self.assertEqual(res["new_split_item_ids"], [600099])

        a_full_after = _snap(1_015_000.0, {100000001: {"type_id": 587, "qty": 1, "singleton": True}})
        b_full_after = _snap(
            485_000.0,
            {
                100000002: {"type_id": 587, "qty": 1, "singleton": True},
                200000001: {"type_id": 34, "qty": 500, "singleton": False},
                200000002: {"type_id": 34, "qty": 100, "singleton": False},
                200000003: {"type_id": 35, "qty": 50, "singleton": False},
            },
        )
        res_full = probes.verify_trade_completion_conservation(
            self.a_t0, a_full_after, self.b_t0, b_full_after,
            primary_offer_isk=10_000.0, partner_offer_isk=25_000.0, expected_a_to_b_by_type={34: 500},
        )
        self.assertTrue(res_full["ok"], res_full)
        self.assertEqual(res_full["new_split_item_ids"], [])

    def test_trade1_conservation_rejects_isk_and_item_duplication_and_noop(self):
        b_minted = copy.deepcopy(self.b_t1)
        b_minted["isk"] += 100.0
        r1 = probes.verify_trade_completion_conservation(
            self.a_t0, self.a_t1, self.b_t0, b_minted,
            primary_offer_isk=10_000.0, partner_offer_isk=25_000.0, expected_a_to_b_by_type={34: 25},
        )
        self.assertFalse(r1["ok"])
        self.assertFalse(r1["isk_conserved"])

        a_dupe = _snap(
            1_015_000.0,
            {
                100000001: {"type_id": 587, "qty": 1, "singleton": True},
                200000001: {"type_id": 34, "qty": 500, "singleton": False},
            },
        )
        r2 = probes.verify_trade_completion_conservation(
            self.a_t0, a_dupe, self.b_t0, self.b_t1,
            primary_offer_isk=10_000.0, partner_offer_isk=25_000.0, expected_a_to_b_by_type={34: 25},
        )
        self.assertFalse(r2["ok"])
        self.assertFalse(r2["items_conserved"])

        b_overlap = copy.deepcopy(self.b_t1)
        b_overlap["items_by_id"][200000001] = {"type_id": 34, "qty": 25, "singleton": False}
        del b_overlap["items_by_id"][600099]
        r3 = probes.verify_trade_completion_conservation(
            self.a_t0, self.a_t1, self.b_t0, b_overlap,
            primary_offer_isk=10_000.0, partner_offer_isk=25_000.0, expected_a_to_b_by_type={34: 25},
        )
        self.assertFalse(r3["ok"])
        self.assertFalse(r3["item_ids_conserved"])
        self.assertEqual(r3["overlap_item_ids"], [200000001])

        a_bad_ship = copy.deepcopy(self.a_t1)
        del a_bad_ship["items_by_id"][100000001]
        a_bad_ship["items_by_id"][999999999] = {"type_id": 587, "qty": 1, "singleton": True}
        r4 = probes.verify_trade_completion_conservation(
            self.a_t0, a_bad_ship, self.b_t0, self.b_t1,
            primary_offer_isk=10_000.0, partner_offer_isk=25_000.0, expected_a_to_b_by_type={34: 25},
        )
        self.assertFalse(r4["ok"])
        self.assertFalse(r4["item_ids_conserved"])

        r5 = probes.verify_trade_completion_conservation(
            self.a_t0, self.a_t0, self.b_t0, self.b_t0,
            primary_offer_isk=10_000.0, partner_offer_isk=25_000.0, expected_a_to_b_by_type={34: 25},
        )
        self.assertFalse(r5["ok"])
        self.assertFalse(r5["expected_transfer_verified"])

        # bound_id == 0 or None must fail require_initiate_bound_id
        r6 = probes.verify_trade_completion_conservation(
            self.a_t0, self.a_t1, self.b_t0, self.b_t1,
            primary_offer_isk=10_000.0, partner_offer_isk=25_000.0, expected_a_to_b_by_type={34: 25},
            partner_initiate_bound_id=0, require_initiate_bound_id=True,
            primary_completed_notif=False, partner_completed_notif=True, require_complete_notifications=True,
        )
        self.assertFalse(r6["ok"])
        self.assertGreaterEqual(len(r6["errors"]), 2)

        # Non-zero stated_fees_isk must fail consistently with zero-sum exp_a_isk_delta/exp_b_isk_delta
        a_fee = copy.deepcopy(self.a_t1)
        a_fee["isk"] -= 100.0
        r7 = probes.verify_trade_completion_conservation(
            self.a_t0, a_fee, self.b_t0, self.b_t1,
            primary_offer_isk=10_000.0, partner_offer_isk=25_000.0,
            stated_fees_isk=100.0, expected_a_to_b_by_type={34: 25},
        )
        self.assertFalse(r7["ok"])
        self.assertFalse(r7["isk_conserved"])
        self.assertTrue(any("stated_fees_isk" in e for e in r7["errors"]))

    def test_trade2_disconnect_rollback_pass_and_mutations(self):
        ok_res = probes.verify_trade_disconnect_rollback(
            self.a_t1, copy.deepcopy(self.a_t1),
            self.b_t1, copy.deepcopy(self.b_t1),
            trade_id=600010, station_id=60003760, staged_item_id=200000001,
            survivor_received_cancel_notif=True, stale_trade_rejected=True,
            lock_free_verified=True, require_lock_free=True,
        )
        self.assertTrue(ok_res["ok"], ok_res)

        a_escrow = _snap(1_015_000.0, {100000001: {"type_id": 587, "qty": 1, "singleton": True}})
        r_esc = probes.verify_trade_disconnect_rollback(
            self.a_t1, a_escrow, self.b_t1, copy.deepcopy(self.b_t1),
            trade_id=600010, station_id=60003760, staged_item_id=200000001,
            survivor_received_cancel_notif=True, stale_trade_rejected=True,
        )
        self.assertFalse(r_esc["ok"])
        self.assertFalse(r_esc["zero_stuck_escrow"])

        r_raw_esc = probes.verify_trade_disconnect_rollback(
            self.a_t1, copy.deepcopy(self.a_t1), self.b_t1, copy.deepcopy(self.b_t1),
            trade_id=600010, station_id=60003760, staged_item_id=200000001,
            survivor_received_cancel_notif=True, stale_trade_rejected=True,
            raw_items_after_a=[{"itemID": 200000001, "locationID": 600010}],
        )
        self.assertFalse(r_raw_esc["ok"])
        self.assertFalse(r_raw_esc["zero_stuck_escrow"])

        b_dupe = copy.deepcopy(self.b_t1)
        b_dupe["items_by_id"][600888] = {"type_id": 34, "qty": 10, "singleton": False}
        b_dupe["items_by_type"][34] += 10
        r_dupe = probes.verify_trade_disconnect_rollback(
            self.a_t1, copy.deepcopy(self.a_t1), self.b_t1, b_dupe,
            trade_id=600010, station_id=60003760, staged_item_id=200000001,
            survivor_received_cancel_notif=True, stale_trade_rejected=True,
        )
        self.assertFalse(r_dupe["ok"])
        self.assertFalse(r_dupe["zero_duplication"])

        r_stale = probes.verify_trade_disconnect_rollback(
            self.a_t1, copy.deepcopy(self.a_t1), self.b_t1, copy.deepcopy(self.b_t1),
            trade_id=600010, station_id=60003760, staged_item_id=200000001,
            survivor_received_cancel_notif=False, stale_trade_rejected=False,
        )
        self.assertFalse(r_stale["ok"])
        self.assertFalse(r_stale["zero_stuck_escrow"])


class TestProbe11Oracles(unittest.TestCase):
    def test_fleet_hierarchy_and_align_to_broadcast_oracles(self):
        members = {
            "90000001": {"charID": 90000001, "wingID": 10, "squadID": 20, "role": 1},
            "90000002": {"charID": 90000002, "wingID": 11, "squadID": 21, "role": 3},
        }
        reply = {
            "fleetID": 500,
            "members": members,
            "wings": {
                "10": {"wingID": 10, "squads": {"20": {"squadID": 20, "wingID": 10}}},
                "11": {"wingID": 11, "squads": {"21": {"squadID": 21, "wingID": 11}}},
            },
            "squads": [
                {"squadID": 20, "wingID": 10, "name": "Squad 1", "commanderID": None},
                {"squadID": 21, "wingID": 11, "name": "Squad 2", "commanderID": 90000002},
            ],
        }
        st = {"ok": True, "fleet_id": 500, "members": members, "server_reply": reply}
        ok_h = probes.verify_fleet_hierarchy(
            st, st,
            expected_fleet_id=500, primary_char_id=90000001, partner_char_id=90000002,
            expected_wing_id=11, expected_squad_id=21, expected_partner_role=3,
        )
        self.assertTrue(ok_h["ok"], ok_h)

        # Wrong squad parent wing in GetInitState Rowset (list) fails closed
        bad_sq_reply = copy.deepcopy(reply)
        bad_sq_reply["squads"][1]["wingID"] = 10
        bad_sq = probes.verify_fleet_hierarchy(
            {"ok": True, "fleet_id": 500, "members": members, "server_reply": bad_sq_reply},
            st,
            expected_fleet_id=500, primary_char_id=90000001, partner_char_id=90000002,
            expected_wing_id=11, expected_squad_id=21, expected_partner_role=3,
        )
        self.assertFalse(bad_sq["ok"])

        # Missing squad inside wing nested squads dict also fails closed
        bad_wing_nested = copy.deepcopy(reply)
        del bad_wing_nested["wings"]["11"]["squads"]["21"]
        bad_wing_nested["wings"]["11"]["squads"]["99"] = {"squadID": 99, "wingID": 11}
        bad_wn = probes.verify_fleet_hierarchy(
            {"ok": True, "fleet_id": 500, "members": members, "server_reply": bad_wing_nested},
            st,
            expected_fleet_id=500, primary_char_id=90000001, partner_char_id=90000002,
            expected_wing_id=11, expected_squad_id=21, expected_partner_role=3,
        )
        self.assertFalse(bad_wn["ok"])

        # AlignTo broadcast pass, wrong name fail, AND missing recipientIDs fail closed (REV-1241-P1-02)
        bc_rep = {"broadcast": "AlignTo", "recipientIDs": [90000001, 90000002]}
        bc_ev = [("OnFleetBroadcast", ("AlignTo", 0, 90000001, 30000142, 50013876, 29629))]
        ok_bc = probes.verify_align_to_broadcast(
            bc_rep, bc_ev,
            sender_char_id=90000001, partner_char_id=90000002,
            solar_system_id=30000142, expected_item_id=50013876, expected_type_id=29629,
            require_reply_recipient=True,
        )
        self.assertTrue(ok_bc["ok"], ok_bc)

        missing_rec = probes.verify_align_to_broadcast(
            {"broadcast": "AlignTo"},
            bc_ev,
            sender_char_id=90000001, partner_char_id=90000002,
            solar_system_id=30000142, expected_item_id=50013876, expected_type_id=29629,
            require_reply_recipient=True,
        )
        self.assertFalse(missing_rec["ok"])
        self.assertTrue(any("recipientIDs" in e for e in missing_rec["errors"]))

        bad_bc = probes.verify_align_to_broadcast(
            bc_rep,
            [("OnFleetBroadcast", ("Target", 0, 90000001, 30000142, 50013876, 29629))],
            sender_char_id=90000001, partner_char_id=90000002,
            solar_system_id=30000142, expected_item_id=50013876, expected_type_id=29629,
        )
        self.assertFalse(bad_bc["ok"])

    def test_real_binary_set_state_staging_and_fleet_warp_oracles_catch_global_gate_traps(self):
        # Staging trap: both ships parked together at Jita 4-4 while global static gate 50001249 is in slims & state!
        station_ships = [
            {"id": 100000001, "mode": probes.DST_BALL_STOP, "position": STATION_POS},
            {"id": 100000002, "mode": probes.DST_BALL_STOP, "position": (STATION_POS[0] + 500.0, 0.0, 0.0)},
        ]
        p_st_ev = [("DoDestinyUpdate", ([[1, ("SetState", (_build_real_set_state_kv(100000001, station_ships, stamp=1),))]],))]
        b_st_ev = [("DoDestinyUpdate", ([[1, ("SetState", (_build_real_set_state_kv(100000002, station_ships, stamp=1),))]],))]
        bad_stage = probes.verify_staging_on_gate(
            p_st_ev, b_st_ev,
            primary_ship_id=100000001, partner_ship_id=100000002, staging_gate_id=50001249,
        )
        self.assertFalse(bad_stage["ok"])
        self.assertTrue(any("did not reach gate" in e for e in bad_stage["errors"]))

        # NaN coordinates in binary SetState must fail staging check safely without ValueError
        nan_ships = [
            {"id": 100000001, "mode": probes.DST_BALL_STOP, "position": (123456789.0, 0.0, 0.0)},
            {"id": 100000002, "mode": probes.DST_BALL_STOP, "position": PERIMETER_GATE_POS},
        ]
        p_nan_kv = _build_real_set_state_kv(100000001, nan_ships, stamp=1)
        p_nan_kv["state"] = p_nan_kv["state"].replace(
            struct.pack("<d", 123456789.0), struct.pack("<d", float("nan")), 1
        )
        p_nan_ev = [("DoDestinyUpdate", ([[1, ("SetState", (p_nan_kv,))]],))]
        b_nan_ev = [("DoDestinyUpdate", ([[1, ("SetState", (_build_real_set_state_kv(100000002, nan_ships, stamp=1),))]],))]
        nan_stage = probes.verify_staging_on_gate(
            p_nan_ev, b_nan_ev,
            primary_ship_id=100000001, partner_ship_id=100000002, staging_gate_id=50001249,
        )
        self.assertFalse(nan_stage["ok"])
        self.assertTrue(any("did not reach gate" in e for e in nan_stage["errors"]))

        # Genuine FleetWarp arrival with real binary SetState["state"] at SOBASEKI_GATE_POS
        fw_reply = {
            "status": "FleetWarpInitiated",
            "fleetID": 500,
            "destinationID": 50013876,
            "warpCount": 2,
            "warpedMemberIDs": [90000001, 90000002],
            "skippedOptOutMemberIDs": [],
            "destinationX": SOBASEKI_GATE_POS[0],
            "destinationY": SOBASEKI_GATE_POS[1],
            "destinationZ": SOBASEKI_GATE_POS[2],
            "landingPositions": [
                [90000001, SOBASEKI_GATE_POS[0], SOBASEKI_GATE_POS[1], SOBASEKI_GATE_POS[2]],
                [90000002, SOBASEKI_GATE_POS[0] + 2500.0, SOBASEKI_GATE_POS[1], SOBASEKI_GATE_POS[2]],
            ],
        }
        landed_ships = [
            {"id": 100000001, "mode": probes.DST_BALL_STOP, "position": SOBASEKI_GATE_POS},
            {"id": 100000002, "mode": probes.DST_BALL_STOP, "position": (SOBASEKI_GATE_POS[0] + 2500.0, SOBASEKI_GATE_POS[1], SOBASEKI_GATE_POS[2])},
        ]
        p_arr = [
            ("OnWarpFinished", (100000001, 587)),
            ("DoDestinyUpdate", ([[5, ("SetState", (_build_real_set_state_kv(100000001, landed_ships, stamp=5),))]],)),
        ]
        b_arr = [
            ("OnWarpFinished", (100000002, 587)),
            ("DoDestinyUpdate", ([[5, ("SetState", (_build_real_set_state_kv(100000002, landed_ships, stamp=5),))]],)),
        ]
        ok_fw = probes.verify_fleet_warp_and_arrival(
            fw_reply, [], [], p_arr, b_arr,
            fleet_id=500, primary_char_id=90000001, partner_char_id=90000002,
            primary_ship_id=100000001, partner_ship_id=100000002,
            warp_destination_id=50013876,
        )
        self.assertTrue(ok_fw["ok"], ok_fw)
        self.assertTrue(ok_fw["arrived_together"])

        # Trap 1 (#1175 pure SetState with global static gate 50013876 and NO Stop action!)
        deep_space_ship = [{"id": 100000002, "mode": probes.DST_BALL_STOP, "position": DEEP_SPACE_MID_POS}]
        b_mid_ss = [
            ("DoDestinyUpdate", ([[2, ("SetState", (_build_real_set_state_kv(100000002, deep_space_ship, stamp=2),))]],)),
        ]
        bad_ss = probes.verify_fleet_warp_and_arrival(
            fw_reply, [], b_mid_ss, p_arr, b_arr,
            fleet_id=500, primary_char_id=90000001, partner_char_id=90000002,
            primary_ship_id=100000001, partner_ship_id=100000002,
            warp_destination_id=50013876,
        )
        self.assertFalse(bad_ss["ok"])
        self.assertTrue(bad_ss["partner_mid_warp"]["force_stopped"])
        self.assertTrue(bad_ss["partner_mid_warp"]["saw_premature_set_state"])

        # Trap 2 (zero fallback to planned_landings): ships parked at PERIMETER_GATE_POS with global 50013876 in state!
        perim_ships = [
            {"id": 100000001, "mode": probes.DST_BALL_STOP, "position": PERIMETER_GATE_POS},
            {"id": 100000002, "mode": probes.DST_BALL_STOP, "position": (PERIMETER_GATE_POS[0] + 1000.0, PERIMETER_GATE_POS[1], PERIMETER_GATE_POS[2])},
        ]
        p_wrong_grid = [
            ("OnWarpFinished", (100000001, 587)),
            ("DoDestinyUpdate", ([[5, ("SetState", (_build_real_set_state_kv(100000001, perim_ships, stamp=5),))]],)),
        ]
        b_wrong_grid = [
            ("OnWarpFinished", (100000002, 587)),
            ("DoDestinyUpdate", ([[5, ("SetState", (_build_real_set_state_kv(100000002, perim_ships, stamp=5),))]],)),
        ]
        bad_wrong_grid = probes.verify_fleet_warp_and_arrival(
            fw_reply, [], [], p_wrong_grid, b_wrong_grid,
            fleet_id=500, primary_char_id=90000001, partner_char_id=90000002,
            primary_ship_id=100000001, partner_ship_id=100000002,
            warp_destination_id=50013876,
        )
        self.assertFalse(bad_wrong_grid["ok"])
        self.assertFalse(bad_wrong_grid["arrived_together"])

        # Trap 3 (missing binary `state` bytes): must NOT silently fall back to planned_landings!
        p_no_bin = [
            ("OnWarpFinished", (100000001, 587)),
            ("DoDestinyUpdate", ([[5, ("SetState", (_build_real_set_state_kv(100000001, landed_ships, stamp=5, include_binary_state=False),))]],)),
        ]
        b_no_bin = [
            ("OnWarpFinished", (100000002, 587)),
            ("DoDestinyUpdate", ([[5, ("SetState", (_build_real_set_state_kv(100000002, landed_ships, stamp=5, include_binary_state=False),))]],)),
        ]
        bad_no_bin = probes.verify_fleet_warp_and_arrival(
            fw_reply, [], [], p_no_bin, b_no_bin,
            fleet_id=500, primary_char_id=90000001, partner_char_id=90000002,
            primary_ship_id=100000001, partner_ship_id=100000002,
            warp_destination_id=50013876,
        )
        self.assertFalse(bad_no_bin["ok"])

        # Trap 4 (missing OnWarpFinished): enforced by default!
        p_no_wf = [p_arr[1]]
        b_no_wf = [b_arr[1]]
        bad_wf = probes.verify_fleet_warp_and_arrival(
            fw_reply, [], [], p_no_wf, b_no_wf,
            fleet_id=500, primary_char_id=90000001, partner_char_id=90000002,
            primary_ship_id=100000001, partner_ship_id=100000002,
            warp_destination_id=50013876,
        )
        self.assertFalse(bad_wf["ok"])
        self.assertTrue(any("OnWarpFinished" in e for e in bad_wf["errors"]))


# ---------------------------------------------------------------------------
# 4. Full 2-Session Loopback Bridge End-to-End Tests (Probes 10 & 11 + CLI)
# ---------------------------------------------------------------------------


class TestProbesLoopbackEndToEnd(unittest.TestCase):
    def setUp(self):
        self.router = _ProbeLoopbackRouter()
        self.server = _LoopbackBridgeServer(self.router)
        self.server.start()
        self.primary = probes.create_player_driver(
            pd.PartnerConfig(
                host="127.0.0.1",
                bridge_port=self.server.port,
                username="demo",
                password="demo-secret",
                character_id=90000001,
                event_wait_timeout=1.0,
                poll_interval=0.02,
            ),
            sleep_fn=lambda _s: None,
        )
        self.partner = probes.create_player_driver(
            pd.PartnerConfig(
                host="127.0.0.1",
                bridge_port=self.server.port,
                username="other",
                password="other-secret",
                character_id=90000002,
                event_wait_timeout=1.0,
                poll_interval=0.02,
            ),
            sleep_fn=lambda _s: None,
        )

    def tearDown(self):
        self.primary.close()
        self.partner.close()
        self.server.stop()

    def test_direct_runner_rejects_cross_probe_spec_with_validation_error(self):
        spec10 = probes.load_probe_spec(probes.PROBE_10_ID)
        spec11 = probes.load_probe_spec(probes.PROBE_11_ID)
        with self.assertRaises(probes.ProbeSpecValidationError):
            probes.run_probe_10_trade_and_disconnect_rollback(self.primary, self.partner, spec=spec11)
        with self.assertRaises(probes.ProbeSpecValidationError):
            probes.run_probe_11_fleet_hierarchy_and_warp(self.primary, self.partner, spec=spec10)

    def test_probe10_end_to_end_trade_conservation_and_disconnect_rollback_passes(self):
        rep = probes.run_probe_10_trade_and_disconnect_rollback(
            self.primary, self.partner, event_wait_timeout=1.5,
        )
        self.assertTrue(rep["ok"], rep)
        self.assertEqual(rep["verdict"], "PASS")
        self.assertTrue(rep["oracles"]["trade1_conservation"]["ok"])
        self.assertTrue(rep["oracles"]["trade2_disconnect_rollback"]["ok"])
        self.assertEqual(rep["snapshots"]["t1"]["primary"]["isk"], 1_015_000.0)
        self.assertEqual(rep["snapshots"]["t1"]["partner"]["isk"], 485_000.0)
        self.assertEqual(rep["snapshots"]["t1"]["primary"]["items_by_type"]["34"], 475)
        self.assertEqual(rep["snapshots"]["t1"]["partner"]["items_by_type"]["34"], 125)
        self.assertEqual(rep["snapshots"]["t2"]["primary"], rep["snapshots"]["t1"]["primary"])
        self.assertEqual(rep["snapshots"]["t2"]["partner"], rep["snapshots"]["t1"]["partner"])
        self.assertTrue(rep["oracles"]["trade2_disconnect_rollback"]["stale_trade_rejected"])
        self.assertTrue(rep["oracles"]["trade2_disconnect_rollback"]["lock_free_verified"])

    def test_probe10_preconditions_and_stack_selector_fail_closed(self):
        snap = _snap(
            100_000.0,
            {
                100000001: {"type_id": 34, "qty": 1, "singleton": True},
                200000001: {"type_id": 34, "qty": 10, "singleton": False},
            },
        )
        picked = probes.select_trade_stack(snap, preferred_type_id=34, required_qty=10)
        self.assertEqual(picked["item_id"], 200000001)
        with self.assertRaises(ValueError):
            probes.select_trade_stack(snap, preferred_type_id=34, required_qty=11)

        self.router.chars[90000002]["stationID"] = None
        rep_undocked = probes.run_probe_10_trade_and_disconnect_rollback(
            self.primary, self.partner, event_wait_timeout=0.5,
        )
        self.assertFalse(rep_undocked["ok"])
        self.assertIn("must be docked", rep_undocked["error"])
        self.router.chars[90000002]["stationID"] = 60003760

        self.router.chars[90000002]["balance"] = 100.0
        rep_isk = probes.run_probe_10_trade_and_disconnect_rollback(
            self.primary, self.partner, event_wait_timeout=0.5,
        )
        self.assertFalse(rep_isk["ok"])
        self.assertIn("Partner ISK", rep_isk["error"])

    def test_probe10_fails_closed_when_on_trade_initiate_missing(self):
        self.router.fault_omit_on_trade_initiate = True
        rep = probes.run_probe_10_trade_and_disconnect_rollback(
            self.primary, self.partner, event_wait_timeout=0.15,
        )
        self.assertFalse(rep["ok"])
        self.assertIn("OnTradeInitiate", rep["error"])

    def test_probe10_respects_require_on_trade_initiate_bound_session_false(self):
        spec10_relaxed = probes.load_probe_spec(probes.PROBE_10_ID)
        spec10_relaxed["oracles"]["trade1_conservation"]["require_on_trade_initiate_bound_session"] = False
        self.router.fault_omit_on_trade_initiate_count = 1
        rep = probes.run_probe_10_trade_and_disconnect_rollback(
            self.primary, self.partner, spec=spec10_relaxed, event_wait_timeout=0.25,
        )
        self.assertTrue(rep["ok"], rep)
        init1_step = rep["steps"][1]
        self.assertEqual(init1_step["step_id"], "trade1_initiate")
        self.assertTrue(init1_step["ok"])
        self.assertIsNone(init1_step["detail"]["partner_bound_id"])
        self.assertFalse(init1_step["detail"]["on_trade_initiate_received"])

    def test_probe10_fails_closed_on_trade1_item_duplication(self):
        self.router.fault_duplicate_trade1_item = True
        rep = probes.run_probe_10_trade_and_disconnect_rollback(
            self.primary, self.partner, event_wait_timeout=1.0,
        )
        self.assertFalse(rep["ok"])
        self.assertFalse(rep["oracles"]["trade1_conservation"]["items_conserved"])

    def test_probe10_fails_closed_on_stuck_escrow_stale_trade_and_item_lock(self):
        self.router.fault_stuck_escrow_on_disconnect = True
        rep = probes.run_probe_10_trade_and_disconnect_rollback(
            self.primary, self.partner, event_wait_timeout=1.0,
        )
        self.assertFalse(rep["ok"])
        self.assertFalse(rep["oracles"]["trade2_disconnect_rollback"]["zero_stuck_escrow"])

        self.router.fault_stuck_escrow_on_disconnect = False
        self.router.items[200000001]["locationID"] = 60003760
        self.router.fault_keep_stale_trade_open_on_disconnect = True
        rep2 = probes.run_probe_10_trade_and_disconnect_rollback(
            self.primary, self.partner, event_wait_timeout=1.0,
        )
        self.assertFalse(rep2["ok"])
        self.assertFalse(rep2["oracles"]["trade2_disconnect_rollback"]["stale_trade_rejected"])

        # Per-item unlock check: item left locked after disconnect fails Trade 3 re-stage!
        self.router.fault_keep_stale_trade_open_on_disconnect = False
        self.router.fault_item_stuck_locked_after_disconnect = True
        rep3 = probes.run_probe_10_trade_and_disconnect_rollback(
            self.primary, self.partner, event_wait_timeout=1.0,
        )
        self.assertFalse(rep3["ok"])
        self.assertFalse(rep3["oracles"]["trade2_disconnect_rollback"]["lock_free_verified"])

    def test_probe11_end_to_end_fleet_hierarchy_broadcast_and_fleet_warp_passes(self):
        rep = probes.run_probe_11_fleet_hierarchy_and_warp(
            self.primary,
            self.partner,
            mid_warp_probes=2,
            mid_warp_probe_delay_sec=0.0,
            warp_completion_timeout_sec=2.0,
            event_wait_timeout=1.5,
            advance_fleet_warp_fn=self.router.complete_active_warps,
        )
        self.assertTrue(rep["ok"], rep)
        self.assertEqual(rep["verdict"], "PASS")
        self.assertTrue(rep["oracles"]["fleet_hierarchy"]["ok"])
        self.assertTrue(rep["oracles"]["staging_on_same_gate"]["ok"])
        self.assertEqual(rep["oracles"]["staging_on_same_gate"]["expected_solar_system_id"], 30000142)
        self.assertLessEqual(rep["oracles"]["staging_on_same_gate"]["distances_m"]["primary_to_staging_gate_m"], 250_000.0)
        self.assertTrue(rep["oracles"]["align_to_broadcast"]["ok"])
        fw_o = rep["oracles"]["fleet_warp_active_warps_contract"]
        self.assertTrue(fw_o["ok"])
        self.assertTrue(fw_o["arrived_together"])
        self.assertTrue(fw_o["primary_on_warp_finished"])
        self.assertTrue(fw_o["partner_on_warp_finished"])
        self.assertLessEqual(fw_o["distances_m"]["primary_to_dest_m"], 250_000.0)
        self.assertLessEqual(fw_o["distances_m"]["partner_to_dest_m"], 250_000.0)
        self.assertTrue(rep["cleanup"].get("partner_leave_ok"))
        self.assertTrue(rep["cleanup"].get("primary_leave_ok"))

    def test_probe11_retries_transient_session_change_delay_on_move_member(self):
        self.router.fault_move_member_session_delay_once = True
        rep = probes.run_probe_11_fleet_hierarchy_and_warp(
            self.primary,
            self.partner,
            mid_warp_probes=1,
            mid_warp_probe_delay_sec=0.0,
            warp_completion_timeout_sec=2.0,
            event_wait_timeout=1.0,
            session_change_retry_sec=2.0,
            advance_fleet_warp_fn=self.router.complete_active_warps,
        )
        self.assertTrue(rep["ok"], rep)

    def test_probe11_retries_session_change_timer_on_accept_invite_and_exhausts_budget(self):
        # 1. Default session_change_retry_sec (15.0s) covers live 10s SelectCharacterID login timer out of the box
        self.assertEqual(probes.parse_args([]).session_change_retry_sec, 15.0)
        self.router.fault_accept_invite_session_timer_rejects = 3
        self.router.accept_invite_attempts = 0
        rep_ok = probes.run_probe_11_fleet_hierarchy_and_warp(
            self.primary,
            self.partner,
            mid_warp_probes=1,
            mid_warp_probe_delay_sec=0.0,
            warp_completion_timeout_sec=2.0,
            event_wait_timeout=1.0,
            advance_fleet_warp_fn=self.router.complete_active_warps,
        )
        self.assertTrue(rep_ok["ok"], rep_ok)
        self.assertEqual(self.router.accept_invite_attempts, 4)
        self.assertEqual(rep_ok["steps"][1]["step_id"], "invite_and_accept_partner")
        self.assertEqual(rep_ok["steps"][1]["detail"]["accept_attempts"], 4)

        # 2. Exhausted retry budget fails cleanly at Step 2 with SessionChangeTimerActive
        self.router.fault_accept_invite_session_timer_rejects = 10
        self.router.accept_invite_attempts = 0
        rep_exhausted = probes.run_probe_11_fleet_hierarchy_and_warp(
            self.primary,
            self.partner,
            mid_warp_probes=1,
            mid_warp_probe_delay_sec=0.0,
            warp_completion_timeout_sec=1.0,
            event_wait_timeout=0.5,
            session_change_retry_sec=2.0,
            advance_fleet_warp_fn=self.router.complete_active_warps,
        )
        self.assertFalse(rep_exhausted["ok"])
        self.assertEqual(rep_exhausted["steps"][-1]["step_id"], "invite_and_accept_partner")
        self.assertIn("SessionChangeTimerActive", rep_exhausted["error"])
        self.assertEqual(self.router.accept_invite_attempts, 3)

        # 3. Zero retry budget fails immediately without retrying
        self.router.fault_accept_invite_session_timer_rejects = 5
        self.router.accept_invite_attempts = 0
        rep_zero = probes.run_probe_11_fleet_hierarchy_and_warp(
            self.primary,
            self.partner,
            mid_warp_probes=1,
            mid_warp_probe_delay_sec=0.0,
            warp_completion_timeout_sec=1.0,
            event_wait_timeout=0.5,
            session_change_retry_sec=0.0,
            advance_fleet_warp_fn=self.router.complete_active_warps,
        )
        self.assertFalse(rep_zero["ok"])
        self.assertEqual(rep_zero["steps"][-1]["step_id"], "invite_and_accept_partner")
        self.assertIn("SessionChangeTimerActive", rep_zero["error"])
        self.assertEqual(self.router.accept_invite_attempts, 1)

    def test_probe11_catches_1175_mid_warp_force_stop_even_without_stop_action(self):
        # Pure binary SetState #1175 check with global static gates and NO Stop(sid) action!
        self.router.fault_omit_partner_from_active_warps = True
        self.router.fault_no_stop_action_on_force_stop = True
        rep = probes.run_probe_11_fleet_hierarchy_and_warp(
            self.primary,
            self.partner,
            mid_warp_probes=2,
            mid_warp_probe_delay_sec=0.0,
            warp_completion_timeout_sec=1.0,
            event_wait_timeout=1.0,
            advance_fleet_warp_fn=self.router.complete_active_warps,
        )
        self.assertFalse(rep["ok"])
        self.assertIn("#1175", rep["error"])
        self.assertTrue(rep["oracles"]["fleet_warp_active_warps_contract"]["partner_mid_warp"]["force_stopped"])
        self.assertTrue(rep["oracles"]["fleet_warp_active_warps_contract"]["partner_mid_warp"]["saw_premature_set_state"])

    def test_probe11_fails_closed_on_staging_noop_role_broadcast_and_split_warp_faults(self):
        # 1. Staging warp no-op: ships stay at Jita 4-4 while seeing global static gate 50001249!
        self.router.fault_staging_warp_noop = True
        r_stage = probes.run_probe_11_fleet_hierarchy_and_warp(
            self.primary, self.partner,
            mid_warp_probe_delay_sec=0.0, warp_completion_timeout_sec=0.15, event_wait_timeout=0.5,
            advance_fleet_warp_fn=self.router.complete_active_warps,
        )
        self.assertFalse(r_stage["ok"])
        self.assertFalse(r_stage["oracles"]["staging_on_same_gate"]["ok"])
        self.router.fault_staging_warp_noop = False

        # 2. Partner not promoted to Squad Commander
        self.router.fault_ignore_squad_commander_role = True
        r_role = probes.run_probe_11_fleet_hierarchy_and_warp(
            self.primary, self.partner,
            mid_warp_probe_delay_sec=0.0, warp_completion_timeout_sec=1.0, event_wait_timeout=1.0,
            advance_fleet_warp_fn=self.router.complete_active_warps,
        )
        self.assertFalse(r_role["ok"])
        self.assertFalse(r_role["oracles"]["fleet_hierarchy"]["ok"])
        self.router.fault_ignore_squad_commander_role = False

        # 3. AlignTo broadcast missing recipientIDs (enforces spec oracle flag)
        self.router.fault_omit_broadcast_recipient_ids = True
        r_rec = probes.run_probe_11_fleet_hierarchy_and_warp(
            self.primary, self.partner,
            mid_warp_probe_delay_sec=0.0, warp_completion_timeout_sec=1.0, event_wait_timeout=0.5,
            advance_fleet_warp_fn=self.router.complete_active_warps,
        )
        self.assertFalse(r_rec["ok"])
        self.assertFalse(r_rec["oracles"]["align_to_broadcast"]["ok"])
        self.router.fault_omit_broadcast_recipient_ids = False

        # 4. FleetWarp omits partner -> fails fast at Step 7 (NOT misattributed to Step 8 #1175!)
        self.router.fault_omit_partner_from_fleet_warp = True
        r_solo = probes.run_probe_11_fleet_hierarchy_and_warp(
            self.primary, self.partner,
            mid_warp_probe_delay_sec=0.0, warp_completion_timeout_sec=0.25, event_wait_timeout=0.5,
            advance_fleet_warp_fn=self.router.complete_active_warps,
        )
        self.assertFalse(r_solo["ok"])
        self.assertEqual(r_solo["steps"][-1]["step_id"], "execute_fleet_warp")
        self.router.fault_omit_partner_from_fleet_warp = False

        # 5. Missing OnWarpFinished fails closed by default!
        self.router.fault_omit_on_warp_finished = True
        r_wf = probes.run_probe_11_fleet_hierarchy_and_warp(
            self.primary, self.partner,
            mid_warp_probe_delay_sec=0.0, warp_completion_timeout_sec=0.2, event_wait_timeout=0.5,
            advance_fleet_warp_fn=self.router.complete_active_warps,
        )
        self.assertFalse(r_wf["ok"])
        self.assertIn("OnWarpFinished", r_wf["error"])

    def test_cli_main_honors_custom_spec_accounts_and_timeouts_and_runs_all_probes(self):
        # Custom Probe 10 spec with distinct accounts & custom event_wait_timeout_sec (REV-1241-P1-02)
        custom_spec = probes.load_probe_spec(probes.PROBE_10_ID)
        custom_spec["starting_state"]["primary"] = {
            "username": "alice_spec",
            "password": "alice-pw",
            "character_id": 90000101,
            "is_gm": False,
        }
        custom_spec["starting_state"]["partner"] = {
            "username": "bob_spec",
            "password": "bob-pw",
            "character_id": 90000102,
            "is_gm": False,
        }
        custom_spec["parameters"]["event_wait_timeout_sec"] = 1.25

        with tempfile.TemporaryDirectory() as tmp:
            custom_spec_path = os.path.join(tmp, "custom_probe10.json")
            Path(custom_spec_path).write_text(json.dumps(custom_spec), encoding="utf-8")
            out_custom = os.path.join(tmp, "custom_verdict.json")

            buf_c = io.StringIO()
            with mock.patch.object(sys, "stdout", buf_c):
                rc_c = probes.main(
                    [
                        "--probe", "10",
                        "--spec", custom_spec_path,
                        "--host", "127.0.0.1",
                        "--bridge-port", str(self.server.port),
                        "--out", out_custom,
                    ],
                    sleep_fn=lambda _s: None,
                )
            self.assertEqual(rc_c, 0, buf_c.getvalue())
            # Verify CLI honored custom spec credentials instead of overriding with demo/other!
            self.assertIn(("alice_spec", 90000101), self.router.login_history)
            self.assertIn(("bob_spec", 90000102), self.router.login_history)
            v_c = json.loads(Path(out_custom).read_text(encoding="utf-8"))
            self.assertTrue(v_c["ok"])
            self.assertEqual(v_c["probes"][probes.PROBE_10_ID]["steps"][0]["detail"]["primary_char_id"], 90000101)
            self.assertEqual(v_c["probes"][probes.PROBE_10_ID]["steps"][0]["detail"]["partner_char_id"], 90000102)

            # Now run --probe all with default specs and auto-land after 4 mid-warp probes
            self.router.auto_land_after_mid_warp_probes = 4
            out_all = os.path.join(tmp, "all_verdict.json")
            buf_a = io.StringIO()
            with mock.patch.object(sys, "stdout", buf_a):
                rc_a = probes.main(
                    [
                        "--probe", "all",
                        "--host", "127.0.0.1",
                        "--bridge-port", str(self.server.port),
                        "--event-timeout", "1.5",
                        "--warp-timeout", "2.0",
                        "--out", out_all,
                    ],
                    sleep_fn=lambda _s: None,
                )
            self.assertEqual(rc_a, 0, buf_a.getvalue())
            verdict = json.loads(Path(out_all).read_text(encoding="utf-8"))
            self.assertTrue(verdict["ok"])
            self.assertEqual(verdict["summary"], {"passed": 2, "failed": 0, "total": 2})
            self.assertEqual(verdict["probes"][probes.PROBE_10_ID]["verdict"], "PASS")
            self.assertEqual(verdict["probes"][probes.PROBE_11_ID]["verdict"], "PASS")


if __name__ == "__main__":
    unittest.main()
