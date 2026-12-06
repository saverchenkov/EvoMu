#!/usr/bin/python3
# -*- coding: utf-8 -*-
"""Comprehensive unit and two-session loopback bridge tests for Probes 10 & 11 (GH #1241).

Covers:
  - Declarative JSON spec static validation (positive + fail-closed mutations)
  - Probe 10 Trade 1 strict ISK + item + itemID conservation oracle & mutations
  - Probe 10 Trade 2 mid-trade disconnect rollback, zero duplication & zero stuck escrow oracle & mutations
  - Probe 11 fleet hierarchy, AlignTo broadcast, and #1175 ctx.active_warps non-force-stop oracles & mutations
  - Full 2-session loopback `evomu_bridge` TCP end-to-end runs (happy paths + injected faults + CLI verdict JSON)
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


# ---------------------------------------------------------------------------
# Stateful Two-Player Loopback Server Modeling Direct Trade & Fleet Warp (#1175)
# ---------------------------------------------------------------------------


class _ProbeLoopbackRouter(object):
    """Stateful multi-player router backing a real loopback `evomu_bridge` TCP server."""

    STATION_POS = (0.0, 0.0, 0.0)
    PERIMETER_GATE_POS = (-4.067676e12, -7.105770e11, -3.956622e12)
    SOBASEKI_GATE_POS = (-3.487431e12, 4.569656e12, 2.555351e12)
    DEEP_SPACE_MID_POS = (-3.777553e12, 1.929539e12, -7.006355e11)

    def __init__(self) -> None:
        self.lock = threading.RLock()
        self.sessions: dict = {}
        self.char_to_session: dict = {}
        self.next_id = 600000

        # Fault-injection switches (all False by default = healthy server)
        self.fault_omit_on_trade_initiate = False
        self.fault_duplicate_trade1_item = False
        self.fault_skip_cancel_on_disconnect = False
        self.fault_keep_stale_trade_open_on_disconnect = False
        self.fault_stuck_escrow_on_disconnect = False
        self.fault_ignore_squad_commander_role = False
        self.fault_drop_fleet_broadcast = False
        self.fault_omit_partner_from_active_warps = False  # Reproduces #1175!
        self.fault_omit_partner_from_fleet_warp = False
        self.fault_move_member_session_delay_once = False
        self.auto_land_after_mid_warp_probes = 0  # >0 lands fleet warp automatically after N mid-warp probes

        self.accounts = {
            ("demo", "demo-secret"): {"user_id": 1, "char_id": 90000001},
            ("other", "other-secret"): {"user_id": 2, "char_id": 90000002},
        }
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
        }
        self.items = {
            100000001: {
                "itemID": 100000001,
                "typeID": 587,
                "ownerID": 90000001,
                "locationID": 60003760,
                "flagID": 4,
                "quantity": -1,
                "singleton": 1,
            },
            100000002: {
                "itemID": 100000002,
                "typeID": 587,
                "ownerID": 90000002,
                "locationID": 60003760,
                "flagID": 4,
                "quantity": -1,
                "singleton": 1,
            },
            200000001: {
                "itemID": 200000001,
                "typeID": 34,
                "ownerID": 90000001,
                "locationID": 60003760,
                "flagID": 4,
                "quantity": 500,
                "singleton": 0,
            },
            200000002: {
                "itemID": 200000002,
                "typeID": 34,
                "ownerID": 90000002,
                "locationID": 60003760,
                "flagID": 4,
                "quantity": 100,
                "singleton": 0,
            },
            200000003: {
                "itemID": 200000003,
                "typeID": 35,
                "ownerID": 90000002,
                "locationID": 60003760,
                "flagID": 4,
                "quantity": 50,
                "singleton": 0,
            },
        }
        self.bound_objects: dict = {}
        self.trades: dict = {}
        self.fleets: dict = {}
        self.fleet_invites: dict = {}
        self.ship_grid: dict = {}  # ship_id -> grid_entity_id (60003760 / 50001249 / 50013876 / -1 deep space)
        self.ship_pos: dict = {}  # ship_id -> (x, y, z)
        self.ship_mode: dict = {}  # ship_id -> 2 (Stop) | 3 (Warp)
        self.active_warps: dict = {}  # ship_id -> char_id (mirrors #1175 ctx.active_warps)
        self.pending_warp_dest: dict = {}  # ship_id -> (dest_id, dest_pos)
        self.pending_warp_finished: set = set()
        self.mid_warp_probe_hits: int = 0

    def _alloc_id(self) -> int:
        self.next_id += 1
        return self.next_id

    def _grid_pos(self, entity_id: int):
        if entity_id == 50001249:
            return self.PERIMETER_GATE_POS
        if entity_id == 50013876:
            return self.SOBASEKI_GATE_POS
        return self.STATION_POS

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
                if self.ship_mode.get(sid) != 3:
                    continue
                dest_id, dest_pos = self.pending_warp_dest.pop(sid)
                self.ship_grid[sid] = dest_id
                self.ship_pos[sid] = dest_pos
                self.ship_mode[sid] = 2
                self.active_warps.pop(sid, None)
                self.pending_warp_finished.add(sid)

    def _emit_set_state(self, cid: int) -> None:
        ch = self.chars[cid]
        sid = ch["shipID"]
        grid = self.ship_grid.get(sid)
        slims = []
        if grid is not None and grid > 0:
            slims.append({"itemID": grid})
        for other_sid, other_grid in sorted(self.ship_grid.items()):
            if other_grid == grid and grid is not None:
                slims.append(
                    {
                        "itemID": other_sid,
                        "mode": self.ship_mode.get(other_sid, 2),
                        "position": list(self.ship_pos.get(other_sid, self.STATION_POS)),
                    }
                )
        kv = {
            "ego": sid,
            "slims": slims,
            "ballModes": {
                other_sid: self.ship_mode.get(other_sid, 2)
                for other_sid, g in self.ship_grid.items()
                if g == grid
            },
            "ballPositions": {
                other_sid: list(self.ship_pos.get(other_sid, self.STATION_POS))
                for other_sid, g in self.ship_grid.items()
                if g == grid
            },
        }
        self.emit_to_char(
            cid,
            "DoDestinyUpdate",
            [evomu_bridge.to_pyrep_json([[1, ("SetState", (kv,))]])],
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
                return {"userID": acc["user_id"], "role": 2}

            if service == "charUnboundMgr" and method == "GetCharactersToSelect":
                uid = sess["user_id"]
                target_cid = 90000001 if uid == 1 else 90000002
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
                self.ship_pos[sid] = self.STATION_POS
                self.ship_mode[sid] = 2
                self._emit_set_state(cid)
                return {"undocked": True, "shipID": sid}

            if service == "beyonce" and method == "MachoBindObject":
                sys_id = int(args[0])
                bid = self._bind(session_id, "beyonce", sys_id)
                return (("N=1:%d" % bid).encode("ascii"), None)

            if service == "beyonce" and method == "CmdWarpToStuff":
                dest_id = int(args[1])
                sid = ch["shipID"]
                self.ship_grid[sid] = dest_id
                self.ship_pos[sid] = self._grid_pos(dest_id)
                self.ship_mode[sid] = 2
                return True

            if service == "beyonce" and method == "UpdateStateRequest":
                sid = ch["shipID"]
                if self.ship_mode.get(sid) == 3:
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
                    self.ship_mode[sid] = 2
                    self.ship_grid[sid] = -1
                    self.ship_pos[sid] = self.DEEP_SPACE_MID_POS
                    self.pending_warp_dest.pop(sid, None)
                    self.emit_to_char(
                        cid,
                        "DoDestinyUpdate",
                        [evomu_bridge.to_pyrep_json([[2, ("Stop", (sid,))]])],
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
            if not self.fault_omit_on_trade_initiate:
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
            qty = int(action_args[1]) if len(action_args) > 1 else self.items[iid]["quantity"]
            it = self.items[iid]
            if it["ownerID"] != cid or qty <= 0 or qty > it["quantity"]:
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
            fid = int(args[0])
            fl = self.fleets.get(fid)
            if not fl or cid not in fl["invites"]:
                raise ValueError("NoFleetInvite: no pending invite for %d" % fid)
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
            return {"fleetID": fl["fleetID"], "bossID": fl["bossID"], "members": copy.deepcopy(fl["members"])}

        if method == "CreateWing":
            fl = next((f for f in self.fleets.values() if cid in f["members"]), None)
            wid = self._alloc_id()
            fl["wings"][wid] = {"wingID": wid, "name": str(args[0]) if args else "Wing"}
            return {"fleetID": fl["fleetID"], "wingID": wid}

        if method == "CreateSquad":
            fl = next((f for f in self.fleets.values() if cid in f["members"]), None)
            wid = int(args[0])
            sid = self._alloc_id()
            fl["squads"][sid] = {"squadID": sid, "wingID": wid, "name": str(args[1]) if len(args) > 1 else "Squad"}
            return {"fleetID": fl["fleetID"], "wingID": wid, "squadID": sid}

        if method == "MoveMember":
            if self.fault_move_member_session_delay_once:
                self.fault_move_member_session_delay_once = False
                raise ValueError("SessionChangeDelay: session change in progress")
            fl = next((f for f in self.fleets.values() if cid in f["members"]), None)
            target, wid, sid, role = int(args[0]), int(args[1]), int(args[2]), int(args[3])
            eff_role = 4 if self.fault_ignore_squad_commander_role else role
            fl["members"][target] = {"charID": target, "wingID": wid, "squadID": sid, "role": eff_role}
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
            return {
                "fleetID": fl["fleetID"],
                "broadcast": b_name,
                "broadcastType": b_name,
                "senderID": cid,
                "scope": scope,
                "itemID": item_id,
                "recipientIDs": recipients,
            }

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
                self.ship_mode[ship_id] = 3  # MovementMode::Warp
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
    """Minimal real TCP framing server compatible with `evomu_bridge.EvomuBridgeClient`."""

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
                    reply = {"Ok": evomu_bridge.to_pyrep_json(result)}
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
# 1. Declarative JSON Spec Validation Tests
# ---------------------------------------------------------------------------


class TestProbeSpecsValidation(unittest.TestCase):
    def test_both_probe_json_specs_load_and_validate(self):
        spec10 = probes.load_probe_spec(probes.PROBE_10_ID)
        spec11 = probes.load_probe_spec(probes.PROBE_11_ID)

        self.assertEqual(spec10["probe_number"], 10)
        self.assertEqual(spec10["issue"], 1241)
        self.assertEqual(spec10["players"], 2)
        self.assertIn(1188, spec10["dependencies"])
        self.assertIn(1203, spec10["dependencies"])
        self.assertFalse(spec10["starting_state"]["primary"]["is_gm"])
        self.assertFalse(spec10["starting_state"]["partner"]["is_gm"])
        self.assertGreaterEqual(len(spec10["steps"]), 7)

        self.assertEqual(spec11["probe_number"], 11)
        self.assertEqual(spec11["issue"], 1241)
        self.assertEqual(spec11["players"], 2)
        self.assertIn(1175, spec11["dependencies"])
        self.assertIn(1203, spec11["dependencies"])
        self.assertEqual(spec11["parameters"]["partner_target_role"], 3)
        self.assertEqual(spec11["parameters"]["broadcast_name"], "AlignTo")
        self.assertNotEqual(
            spec11["parameters"]["staging_gate_id"],
            spec11["parameters"]["warp_destination_id"],
        )

    def test_invalid_spec_mutations_fail_closed(self):
        base10 = probes.load_probe_spec(probes.PROBE_10_ID)
        base11 = probes.load_probe_spec(probes.PROBE_11_ID)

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
        m_forbidden_step["steps"][0]["action"] = "advance_server_time"
        mutations.append(("forbidden time_control step", m_forbidden_step))

        m_wrong_role = copy.deepcopy(base11)
        m_wrong_role["parameters"]["partner_target_role"] = 4
        mutations.append(("partner_target_role != 3", m_wrong_role))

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

        for label, bad_spec in mutations:
            with self.assertRaises(probes.ProbeSpecValidationError, msg=label):
                probes.validate_probe_spec(bad_spec)

    def test_cli_validate_specs_only_writes_verdict_json(self):
        with tempfile.TemporaryDirectory() as tmp:
            out_file = os.path.join(tmp, "specs_verdict.json")
            buf = io.StringIO()
            with mock.patch.object(sys, "stdout", buf):
                rc = probes.main(["--probe", "all", "--validate-specs-only", "--out", out_file])
            self.assertEqual(rc, 0)
            data = json.loads(Path(out_file).read_text(encoding="utf-8"))
            self.assertTrue(data["ok"])
            self.assertEqual(data["verdict"], "PASS")
            self.assertIn(probes.PROBE_10_ID, data["probes"])
            self.assertIn(probes.PROBE_11_ID, data["probes"])

            # --spec with --probe all must fail closed
            buf2 = io.StringIO()
            with mock.patch.object(sys, "stdout", buf2):
                rc_bad = probes.main(["--probe", "all", "--spec", str(probes.PROBE_10_SPEC_PATH)])
            self.assertEqual(rc_bad, 1)


# ---------------------------------------------------------------------------
# 2. Pure Oracle Unit Tests (Probe 10 & Probe 11 Positive + Adversarial Mutations)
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

        # Full stack transfer (same itemID changes owner without creating any new ID)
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
            self.a_t0,
            a_full_after,
            self.b_t0,
            b_full_after,
            primary_offer_isk=10_000.0,
            partner_offer_isk=25_000.0,
            expected_a_to_b_by_type={34: 500},
        )
        self.assertTrue(res_full["ok"], res_full)
        self.assertEqual(res_full["new_split_item_ids"], [])

    def test_trade1_conservation_rejects_isk_and_item_duplication_and_noop(self):
        # 1. ISK created out of thin air
        b_minted = copy.deepcopy(self.b_t1)
        b_minted["isk"] += 100.0
        r1 = probes.verify_trade_completion_conservation(
            self.a_t0, self.a_t1, self.b_t0, b_minted,
            primary_offer_isk=10_000.0, partner_offer_isk=25_000.0, expected_a_to_b_by_type={34: 25},
        )
        self.assertFalse(r1["ok"])
        self.assertFalse(r1["isk_conserved"])

        # 2. Item duplicated (source stack not decremented)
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

        # 3. Same itemID owned by both parties after trade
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

        # 4. Singleton ship itemID mutated
        a_bad_ship = copy.deepcopy(self.a_t1)
        del a_bad_ship["items_by_id"][100000001]
        a_bad_ship["items_by_id"][999999999] = {"type_id": 587, "qty": 1, "singleton": True}
        r4 = probes.verify_trade_completion_conservation(
            self.a_t0, a_bad_ship, self.b_t0, self.b_t1,
            primary_offer_isk=10_000.0, partner_offer_isk=25_000.0, expected_a_to_b_by_type={34: 25},
        )
        self.assertFalse(r4["ok"])
        self.assertFalse(r4["item_ids_conserved"])

        # 5. Hollow no-op trade (ISK + items conserved, but nothing moved)
        r5 = probes.verify_trade_completion_conservation(
            self.a_t0, self.a_t0, self.b_t0, self.b_t0,
            primary_offer_isk=10_000.0, partner_offer_isk=25_000.0, expected_a_to_b_by_type={34: 25},
        )
        self.assertFalse(r5["ok"])
        self.assertFalse(r5["expected_transfer_verified"])

        # 6. Missing #1188 bound trade session / OnTradeComplete
        r6 = probes.verify_trade_completion_conservation(
            self.a_t0, self.a_t1, self.b_t0, self.b_t1,
            primary_offer_isk=10_000.0, partner_offer_isk=25_000.0, expected_a_to_b_by_type={34: 25},
            partner_initiate_bound_id=None, require_initiate_bound_id=True,
            primary_completed_notif=False, partner_completed_notif=True, require_complete_notifications=True,
        )
        self.assertFalse(r6["ok"])
        self.assertGreaterEqual(len(r6["errors"]), 2)

    def test_trade2_disconnect_rollback_pass_and_mutations(self):
        ok_res = probes.verify_trade_disconnect_rollback(
            self.a_t1, copy.deepcopy(self.a_t1),
            self.b_t1, copy.deepcopy(self.b_t1),
            trade_id=600010,
            station_id=60003760,
            staged_item_id=200000001,
            survivor_received_cancel_notif=True,
            stale_trade_rejected=True,
            lock_free_verified=True,
            require_lock_free=True,
        )
        self.assertTrue(ok_res["ok"], ok_res)
        self.assertTrue(ok_res["zero_duplication"])
        self.assertTrue(ok_res["zero_stuck_escrow"])

        # Mutation 1: Staged item stuck in trade escrow (missing from primary hangar)
        a_escrow = _snap(1_015_000.0, {100000001: {"type_id": 587, "qty": 1, "singleton": True}})
        r_esc = probes.verify_trade_disconnect_rollback(
            self.a_t1, a_escrow,
            self.b_t1, copy.deepcopy(self.b_t1),
            trade_id=600010, station_id=60003760, staged_item_id=200000001,
            survivor_received_cancel_notif=True, stale_trade_rejected=True,
        )
        self.assertFalse(r_esc["ok"])
        self.assertFalse(r_esc["zero_stuck_escrow"])

        # Mutation 2: Raw inventory row still sitting in trade container location
        r_raw_esc = probes.verify_trade_disconnect_rollback(
            self.a_t1, copy.deepcopy(self.a_t1),
            self.b_t1, copy.deepcopy(self.b_t1),
            trade_id=600010, station_id=60003760, staged_item_id=200000001,
            survivor_received_cancel_notif=True, stale_trade_rejected=True,
            raw_items_after_a=[{"itemID": 200000001, "locationID": 600010}],
        )
        self.assertFalse(r_raw_esc["ok"])
        self.assertFalse(r_raw_esc["zero_stuck_escrow"])

        # Mutation 3: Item duplicated onto partner on disconnect
        b_dupe = copy.deepcopy(self.b_t1)
        b_dupe["items_by_id"][600888] = {"type_id": 34, "qty": 10, "singleton": False}
        b_dupe["items_by_type"][34] += 10
        r_dupe = probes.verify_trade_disconnect_rollback(
            self.a_t1, copy.deepcopy(self.a_t1),
            self.b_t1, b_dupe,
            trade_id=600010, station_id=60003760, staged_item_id=200000001,
            survivor_received_cancel_notif=True, stale_trade_rejected=True,
        )
        self.assertFalse(r_dupe["ok"])
        self.assertFalse(r_dupe["zero_duplication"])

        # Mutation 4: Stale trade NOT rejected / missing OnTradeCancel
        r_stale = probes.verify_trade_disconnect_rollback(
            self.a_t1, copy.deepcopy(self.a_t1),
            self.b_t1, copy.deepcopy(self.b_t1),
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
        st = {"ok": True, "fleet_id": 500, "members": members}
        ok_h = probes.verify_fleet_hierarchy(
            st, st,
            expected_fleet_id=500, primary_char_id=90000001, partner_char_id=90000002,
            expected_wing_id=11, expected_squad_id=21, expected_partner_role=3,
        )
        self.assertTrue(ok_h["ok"], ok_h)

        # Wrong partner role (4 instead of 3)
        bad_members = copy.deepcopy(members)
        bad_members["90000002"]["role"] = 4
        bad_h = probes.verify_fleet_hierarchy(
            {"ok": True, "fleet_id": 500, "members": bad_members},
            {"ok": True, "fleet_id": 500, "members": bad_members},
            expected_fleet_id=500, primary_char_id=90000001, partner_char_id=90000002,
            expected_wing_id=11, expected_squad_id=21, expected_partner_role=3,
        )
        self.assertFalse(bad_h["ok"])

        # AlignTo broadcast pass & fail
        bc_rep = {"broadcast": "AlignTo", "recipientIDs": [90000001, 90000002]}
        bc_ev = [("OnFleetBroadcast", ("AlignTo", 0, 90000001, 30000142, 50013876, 29629))]
        ok_bc = probes.verify_align_to_broadcast(
            bc_rep, bc_ev,
            sender_char_id=90000001, partner_char_id=90000002,
            solar_system_id=30000142, expected_item_id=50013876, expected_type_id=29629,
        )
        self.assertTrue(ok_bc["ok"], ok_bc)

        bad_bc = probes.verify_align_to_broadcast(
            bc_rep,
            [("OnFleetBroadcast", ("Target", 0, 90000001, 30000142, 50013876, 29629))],
            sender_char_id=90000001, partner_char_id=90000002,
            solar_system_id=30000142, expected_item_id=50013876, expected_type_id=29629,
        )
        self.assertFalse(bad_bc["ok"])

    def test_fleet_warp_active_warps_contract_and_force_stop_mutations(self):
        dest_pos = (1.0e12, 0.0, 0.0)
        fw_reply = {
            "status": "FleetWarpInitiated",
            "fleetID": 500,
            "destinationID": 50013876,
            "warpCount": 2,
            "warpedMemberIDs": [90000001, 90000002],
            "skippedOptOutMemberIDs": [],
            "destinationX": dest_pos[0],
            "destinationY": dest_pos[1],
            "destinationZ": dest_pos[2],
            "landingPositions": [
                [90000001, dest_pos[0], 0.0, 0.0],
                [90000002, dest_pos[0] + 2500.0, 0.0, 0.0],
            ],
        }
        p_arr = [
            ("OnWarpFinished", (100000001, 587)),
            ("DoDestinyUpdate", ([[5, ("SetState", ({"ego": 100000001, "slims": [{"itemID": 50013876}, {"itemID": 100000001, "position": [dest_pos[0], 0.0, 0.0]}, {"itemID": 100000002}]},))]],)),
        ]
        b_arr = [
            ("OnWarpFinished", (100000002, 587)),
            ("DoDestinyUpdate", ([[5, ("SetState", ({"ego": 100000002, "slims": [{"itemID": 50013876}, {"itemID": 100000001}, {"itemID": 100000002, "position": [dest_pos[0] + 2500.0, 0.0, 0.0]}]},))]],)),
        ]
        ok_fw = probes.verify_fleet_warp_and_arrival(
            fw_reply, [], [], p_arr, b_arr,
            fleet_id=500, primary_char_id=90000001, partner_char_id=90000002,
            primary_ship_id=100000001, partner_ship_id=100000002,
            warp_destination_id=50013876, require_on_warp_finished=True,
        )
        self.assertTrue(ok_fw["ok"], ok_fw)
        self.assertTrue(ok_fw["arrived_together"])

        # Mutation A (#1175): Mid-warp Stop(partner_ship_id) without OnWarpFinished
        b_mid_stop = [("DoDestinyUpdate", ([[2, ("Stop", (100000002,))]],))]
        bad_stop = probes.verify_fleet_warp_and_arrival(
            fw_reply, [], b_mid_stop, p_arr, b_arr,
            fleet_id=500, primary_char_id=90000001, partner_char_id=90000002,
            primary_ship_id=100000001, partner_ship_id=100000002,
            warp_destination_id=50013876,
        )
        self.assertFalse(bad_stop["ok"])
        self.assertTrue(bad_stop["partner_mid_warp"]["force_stopped"])

        # Mutation B (#1175): Mid-warp SetState pushed in deep space without destination on grid
        b_mid_ss = [
            ("DoDestinyUpdate", ([[2, ("SetState", ({"ego": 100000002, "slims": [{"itemID": 100000002}]},))]],)),
        ]
        bad_ss = probes.verify_fleet_warp_and_arrival(
            fw_reply, [], b_mid_ss, p_arr, b_arr,
            fleet_id=500, primary_char_id=90000001, partner_char_id=90000002,
            primary_ship_id=100000001, partner_ship_id=100000002,
            warp_destination_id=50013876,
        )
        self.assertFalse(bad_ss["ok"])
        self.assertTrue(bad_ss["partner_mid_warp"]["saw_premature_set_state"])

        # Mutation C (non-colocated split-batch guard): partner & dest never in same DoDestinyUpdate batch
        p_split = [
            ("OnWarpFinished", (100000001, 587)),
            ("DoDestinyUpdate", ([[4, ("SetState", ({"ego": 100000001, "slims": [{"itemID": 100000002}]},))]],)),
            ("DoDestinyUpdate", ([[5, ("SetState", ({"ego": 100000001, "slims": [{"itemID": 50013876}]},))]],)),
        ]
        bad_split = probes.verify_fleet_warp_and_arrival(
            fw_reply, [], [], p_split, b_arr,
            fleet_id=500, primary_char_id=90000001, partner_char_id=90000002,
            primary_ship_id=100000001, partner_ship_id=100000002,
            warp_destination_id=50013876,
        )
        self.assertFalse(bad_split["ok"])
        self.assertFalse(bad_split["arrived_together"])


# ---------------------------------------------------------------------------
# 3. Full 2-Session Loopback Bridge End-to-End Tests (Probes 10 & 11 + CLI)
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

    def test_probe10_end_to_end_trade_conservation_and_disconnect_rollback_passes(self):
        rep = probes.run_probe_10_trade_and_disconnect_rollback(
            self.primary,
            self.partner,
            event_wait_timeout=1.5,
        )
        self.assertTrue(rep["ok"], rep)
        self.assertEqual(rep["verdict"], "PASS")
        self.assertTrue(rep["oracles"]["trade1_conservation"]["ok"])
        self.assertTrue(rep["oracles"]["trade2_disconnect_rollback"]["ok"])
        self.assertEqual(rep["snapshots"]["t1"]["primary"]["isk"], 1_015_000.0)
        self.assertEqual(rep["snapshots"]["t1"]["partner"]["isk"], 485_000.0)
        self.assertEqual(rep["snapshots"]["t1"]["primary"]["items_by_type"]["34"], 475)
        self.assertEqual(rep["snapshots"]["t1"]["partner"]["items_by_type"]["34"], 125)
        # Exact rollback after Trade 2 disconnect
        self.assertEqual(rep["snapshots"]["t2"]["primary"], rep["snapshots"]["t1"]["primary"])
        self.assertEqual(rep["snapshots"]["t2"]["partner"], rep["snapshots"]["t1"]["partner"])
        self.assertTrue(rep["oracles"]["trade2_disconnect_rollback"]["stale_trade_rejected"])
        self.assertTrue(rep["oracles"]["trade2_disconnect_rollback"]["lock_free_verified"])

    def test_probe10_preconditions_and_stack_selector_fail_closed(self):
        # select_trade_stack ignores singletons and rejects insufficient qty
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

        # Undocked partner fails closed at connect_and_snapshot_t0
        self.router.chars[90000002]["stationID"] = None
        rep_undocked = probes.run_probe_10_trade_and_disconnect_rollback(
            self.primary, self.partner, event_wait_timeout=0.5,
        )
        self.assertFalse(rep_undocked["ok"])
        self.assertIn("must be docked", rep_undocked["error"])
        self.router.chars[90000002]["stationID"] = 60003760

        # Insufficient partner ISK fails closed before initiating trade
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
        self.assertEqual(rep["verdict"], "FAIL")
        self.assertIn("OnTradeInitiate", rep["error"])

    def test_probe10_fails_closed_on_trade1_item_duplication(self):
        self.router.fault_duplicate_trade1_item = True
        rep = probes.run_probe_10_trade_and_disconnect_rollback(
            self.primary, self.partner, event_wait_timeout=1.0,
        )
        self.assertFalse(rep["ok"])
        self.assertEqual(rep["verdict"], "FAIL")
        self.assertFalse(rep["oracles"]["trade1_conservation"]["ok"])
        self.assertFalse(rep["oracles"]["trade1_conservation"]["items_conserved"])

    def test_probe10_fails_closed_on_stuck_escrow_and_stale_trade_on_disconnect(self):
        self.router.fault_stuck_escrow_on_disconnect = True
        rep = probes.run_probe_10_trade_and_disconnect_rollback(
            self.primary, self.partner, event_wait_timeout=1.0,
        )
        self.assertFalse(rep["ok"])
        self.assertFalse(rep["oracles"]["trade2_disconnect_rollback"]["zero_stuck_escrow"])

        # Reset and test stale trade left open on disconnect
        self.router.fault_stuck_escrow_on_disconnect = False
        self.router.items[200000001]["locationID"] = 60003760
        self.router.fault_keep_stale_trade_open_on_disconnect = True
        rep2 = probes.run_probe_10_trade_and_disconnect_rollback(
            self.primary, self.partner, event_wait_timeout=1.0,
        )
        self.assertFalse(rep2["ok"])
        self.assertFalse(rep2["oracles"]["trade2_disconnect_rollback"]["stale_trade_rejected"])

    def test_probe11_end_to_end_fleet_hierarchy_broadcast_and_fleet_warp_passes(self):
        rep = probes.run_probe_11_fleet_hierarchy_and_warp(
            self.primary,
            self.partner,
            mid_warp_probes=2,
            mid_warp_probe_delay_sec=0.0,
            warp_completion_timeout_sec=2.0,
            event_wait_timeout=1.5,
            require_on_warp_finished=True,
            advance_fleet_warp_fn=self.router.complete_active_warps,
        )
        self.assertTrue(rep["ok"], rep)
        self.assertEqual(rep["verdict"], "PASS")
        self.assertTrue(rep["oracles"]["fleet_hierarchy"]["ok"])
        self.assertTrue(rep["oracles"]["staging_on_same_gate"]["ok"])
        self.assertTrue(rep["oracles"]["align_to_broadcast"]["ok"])
        fw_o = rep["oracles"]["fleet_warp_active_warps_contract"]
        self.assertTrue(fw_o["ok"])
        self.assertTrue(fw_o["arrived_together"])
        self.assertTrue(fw_o["primary_on_warp_finished"])
        self.assertTrue(fw_o["partner_on_warp_finished"])
        self.assertFalse(fw_o["primary_mid_warp"]["force_stopped"])
        self.assertFalse(fw_o["partner_mid_warp"]["force_stopped"])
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
        self.assertTrue(rep["oracles"]["fleet_hierarchy"]["ok"])

    def test_probe11_catches_1175_mid_warp_force_stop_regression(self):
        self.router.fault_omit_partner_from_active_warps = True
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
        self.assertEqual(rep["verdict"], "FAIL")
        self.assertIn("#1175", rep["error"])
        self.assertTrue(rep["oracles"]["fleet_warp_active_warps_contract"]["partner_mid_warp"]["force_stopped"])

    def test_probe11_fails_closed_on_role_broadcast_and_split_warp_faults(self):
        # 1. Partner not promoted to Squad Commander
        self.router.fault_ignore_squad_commander_role = True
        r_role = probes.run_probe_11_fleet_hierarchy_and_warp(
            self.primary, self.partner,
            mid_warp_probe_delay_sec=0.0, warp_completion_timeout_sec=1.0, event_wait_timeout=1.0,
            advance_fleet_warp_fn=self.router.complete_active_warps,
        )
        self.assertFalse(r_role["ok"])
        self.assertFalse(r_role["oracles"]["fleet_hierarchy"]["ok"])
        self.router.fault_ignore_squad_commander_role = False

        # 2. AlignTo broadcast dropped
        self.router.fault_drop_fleet_broadcast = True
        r_bc = probes.run_probe_11_fleet_hierarchy_and_warp(
            self.primary, self.partner,
            mid_warp_probe_delay_sec=0.0, warp_completion_timeout_sec=1.0, event_wait_timeout=0.15,
            advance_fleet_warp_fn=self.router.complete_active_warps,
        )
        self.assertFalse(r_bc["ok"])
        self.assertFalse(r_bc["oracles"]["align_to_broadcast"]["ok"])
        self.router.fault_drop_fleet_broadcast = False

        # 3. FleetWarp omits partner ship (ships do not arrive together)
        self.router.fault_omit_partner_from_fleet_warp = True
        r_solo = probes.run_probe_11_fleet_hierarchy_and_warp(
            self.primary, self.partner,
            mid_warp_probe_delay_sec=0.0, warp_completion_timeout_sec=0.25, event_wait_timeout=0.5,
            advance_fleet_warp_fn=self.router.complete_active_warps,
        )
        self.assertFalse(r_solo["ok"])
        self.assertFalse(r_solo["oracles"]["fleet_warp_active_warps_contract"]["ok"])

    def test_cli_main_runs_both_probes_and_emits_verdict_json(self):
        # 2 mid-warp probes x 2 sessions = 4 UpdateStateRequest calls during warp -> auto-land on 4th
        self.router.auto_land_after_mid_warp_probes = 4
        with tempfile.TemporaryDirectory() as tmp:
            out_file = os.path.join(tmp, "probes_10_11_verdict.json")
            buf = io.StringIO()
            with mock.patch.object(sys, "stdout", buf):
                rc = probes.main(
                    [
                        "--probe", "all",
                        "--host", "127.0.0.1",
                        "--bridge-port", str(self.server.port),
                        "--event-timeout", "1.5",
                        "--warp-timeout", "2.0",
                        "--out", out_file,
                    ],
                    sleep_fn=lambda _s: None,
                )
            self.assertEqual(rc, 0, buf.getvalue())
            verdict = json.loads(Path(out_file).read_text(encoding="utf-8"))
            self.assertTrue(verdict["ok"])
            self.assertEqual(verdict["verdict"], "PASS")
            self.assertEqual(verdict["summary"], {"passed": 2, "failed": 0, "total": 2})
            self.assertEqual(verdict["probes"][probes.PROBE_10_ID]["verdict"], "PASS")
            self.assertEqual(verdict["probes"][probes.PROBE_11_ID]["verdict"], "PASS")


if __name__ == "__main__":
    unittest.main()
