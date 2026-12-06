#!/usr/bin/python3
# -*- coding: utf-8 -*-
"""Comprehensive unit and two-session loopback bridge tests for `partner_driver.py` and `run_journeys`."""

from __future__ import annotations

from decimal import Decimal
import importlib.machinery
import importlib.util
import json
import os
import shutil
import socket
import struct
import sys
import tempfile
import threading
import types
import unittest
from unittest import mock
import zlib

HERE = os.path.dirname(os.path.abspath(__file__))
REPO_ROOT = os.path.abspath(os.path.join(HERE, "..", ".."))
BRIDGE_DIR = os.path.join(REPO_ROOT, "client-bridge")
for _p in (HERE, BRIDGE_DIR):
    if _p not in sys.path:
        sys.path.insert(0, _p)

import evomu_bridge  # noqa: E402
import partner_driver as pd  # noqa: E402


def _load_run_journeys():
    rj_path = os.path.join(HERE, "run_journeys")
    loader = importlib.machinery.SourceFileLoader("run_journeys_mod", rj_path)
    spec = importlib.util.spec_from_loader(loader.name, loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


class _FakeWorldRouter(object):
    """Stateful multi-player EVE server router backing a real loopback `evomu_bridge` TCP server."""

    def __init__(self) -> None:
        self.lock = threading.RLock()
        self.sessions: dict = {}  # session_id -> session dict
        self.char_to_session: dict = {}
        self.next_id = 500000
        self.accounts = {
            ("demo", "demo-secret"): {"user_id": 1, "char_id": 90000001, "is_gm": False},
            ("other", "other-secret"): {"user_id": 2, "char_id": 90000002, "is_gm": False},
            ("admin", "evomu-scenario-gm-secret"): {"user_id": 3, "char_id": 90000003, "is_gm": True},
        }
        self.chars = {
            90000001: {
                "characterID": 90000001,
                "characterName": "Demo Pilot",
                "corporationID": 98000001,
                "allianceID": None,
                "stationID": 60003760,
                "structureID": None,
                "solarSystemID": 30000142,
                "constellationID": 20000020,
                "regionID": 10000002,
                "shipID": 100000001,
                "shipTypeID": 587,
                "shipName": "Demo Rifter",
                "balance": 1000000.0,
            },
            90000002: {
                "characterID": 90000002,
                "characterName": "Rival Pilot",
                "corporationID": 1000045,
                "allianceID": None,
                "stationID": 60003760,
                "structureID": None,
                "solarSystemID": 30000142,
                "constellationID": 20000020,
                "regionID": 10000002,
                "shipID": 100000002,
                "shipTypeID": 587,
                "shipName": "Rival Rifter",
                "balance": 500000.0,
            },
            90000003: {
                "characterID": 90000003,
                "characterName": "ISD Polaris",
                "corporationID": 1000045,
                "allianceID": None,
                "stationID": 60003760,
                "structureID": None,
                "solarSystemID": 30000142,
                "constellationID": 20000020,
                "regionID": 10000002,
                "shipID": 100000003,
                "shipTypeID": 587,
                "shipName": "GM Polaris",
                "balance": 0.0,
            },
        }
        self.items = {
            100000001: {"itemID": 100000001, "typeID": 587, "ownerID": 90000001, "locationID": 60003760, "flagID": 4, "quantity": -1, "singleton": 1},
            100000002: {"itemID": 100000002, "typeID": 587, "ownerID": 90000002, "locationID": 60003760, "flagID": 4, "quantity": -1, "singleton": 1},
            200000001: {"itemID": 200000001, "typeID": 34, "ownerID": 90000001, "locationID": 60003760, "flagID": 4, "quantity": 500, "singleton": 0},
            200000002: {"itemID": 200000002, "typeID": 34, "ownerID": 90000002, "locationID": 60003760, "flagID": 4, "quantity": 100, "singleton": 0},
            200000003: {"itemID": 200000003, "typeID": 35, "ownerID": 90000002, "locationID": 60003760, "flagID": 4, "quantity": 50, "singleton": 0},
        }
        self.bound_objects = {}  # (session_id, bound_id) -> (service, object_id)
        self.trades = {}  # trade_id -> dict
        self.fleets = {}
        self.fleet_invites = {}  # char_id -> fleet_id
        self.channels = {
            "solarsystemid2:30000142": {"channelID": "solarsystemid2:30000142", "name": "Jita", "members": set(), "ownerID": None}
        }
        self.mails = {}
        self.read_mails = set()
        self.contracts = {}
        self.duel_challenges = {}  # (from_id, to_id) -> expiry
        self.corps = {
            98000001: {"corpID": 98000001, "ceoID": 90000001, "members": {90000001}, "applications": {}},
        }
        self.market_orders = {}
        self.bounties = {}
        self.space_balls = set()

    def _alloc_id(self) -> int:
        self.next_id += 1
        return self.next_id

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
                # Keep trade sessions clean/uncommitted on disconnect (do not transfer partial offers)
                for tr in list(self.trades.values()):
                    if not tr["completed"] and not tr["cancelled"] and cid in (tr["char_a"], tr["char_b"]):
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

    def handle_rpc(self, session_id: int, service: str, method: str, args: list, kwargs: dict, bound_id=None):
        with self.lock:
            sess = self.sessions[session_id]
            cid = sess.get("char_id")

            if service == "authentication" and method == "Login":
                u, p = args[0], args[1]
                acc = self.accounts.get((u, p))
                if not acc:
                    raise ValueError("InvalidCredentials: Bad username/password")
                sess["user_id"] = acc["user_id"]
                return {"userID": acc["user_id"], "role": 2}

            if service == "charUnboundMgr" and method == "GetCharactersToSelect":
                uid = sess["user_id"]
                by_uid = {1: 90000001, 2: 90000002, 3: 90000003}
                target_cid = by_uid.get(uid)
                matched = [c for c in self.chars.values() if c["characterID"] == target_cid]
                return [{"characterID": c["characterID"], "characterName": c["characterName"]} for c in matched]

            if service == "charUnboundMgr" and method == "SelectCharacterID":
                req_cid = int(args[0])
                sess["char_id"] = req_cid
                self.char_to_session[req_cid] = session_id
                return {"characterID": req_cid, "shipID": self.chars[req_cid]["shipID"]}

            if cid is None:
                raise ValueError("NotAuthenticated: No character selected")
            ch = self.chars[cid]

            if service == "timeControl" and method in ("ClearSessionTimer", "AdvanceClock"):
                return True

            if service == "slash" and method == "SlashCmd":
                return {"ok": True}

            if service == "charMgr" and method == "GetCharacterInfo":
                target = int(args[0]) if args else cid
                if target != cid:
                    raise ValueError("AccessDenied: Character mismatch")
                return dict(ch)

            if service == "account" and method == "GetCashBalance":
                return float(ch["balance"])

            if service == "account" and method == "GiveCash":
                to_id = int(args[0])
                amt = float(args[1])
                if to_id == cid or to_id not in self.chars:
                    raise ValueError("InvalidRecipient: unknown target")
                if amt <= 0 or ch["balance"] < amt:
                    raise ValueError("NotEnoughMoney: insufficient ISK")
                ch["balance"] -= amt
                self.chars[to_id]["balance"] += amt
                return float(ch["balance"])

            if service == "bountyProxy" and method == "AddToBounty":
                target_id = int(args[0])
                amt = float(args[1])
                if target_id not in self.chars or amt < 100000.0:
                    raise ValueError("BountyAmountTooLow: minimum 100000 ISK")
                if ch["balance"] < amt:
                    raise ValueError("InsufficientFunds: not enough ISK")
                ch["balance"] -= amt
                self.bounties[target_id] = self.bounties.get(target_id, 0.0) + amt
                self.emit_to_char(target_id, "OnBountyPlaced", [{"$py": "Integer", "val": target_id}])
                return {"targetID": target_id, "bounty": self.bounties[target_id]}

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
                self.space_balls.add(ch["shipID"])
                self.emit_to_char(
                    cid,
                    "DoDestinyUpdate",
                    [[[1, ["SetState", [{"ego": ch["shipID"], "slims": [{"itemID": b} for b in sorted(self.space_balls)]}]]]]],
                )
                return {"undocked": True, "shipID": ch["shipID"]}

            if service == "stationSvc" and method == "Dock":
                st_id = int(args[0])
                if ch["stationID"] is not None:
                    raise ValueError("AlreadyDocked: already in station")
                self.space_balls.discard(ch["shipID"])
                ch["stationID"] = st_id
                return {"stationID": st_id}

            if service == "beyonce" and method == "MachoBindObject":
                sys_id = int(args[0])
                bid = self._bind(session_id, "beyonce", sys_id)
                return (("N=1:%d" % bid).encode("ascii"), None)

            if service == "beyonce" and method == "CmdWarpToStuff":
                return True

            if service == "beyonce" and method == "UpdateStateRequest":
                slims = [{"itemID": b} for b in sorted(self.space_balls)]
                self.emit_to_char(
                    cid,
                    "DoDestinyUpdate",
                    [[[1, ["SetState", [{"ego": ch["shipID"], "slims": slims}]]]]],
                )
                return {"tick": 1}

            if service == "XmppChatMgr" and method == "CreatePlayerOwnedChannel":
                name = str(args[0]).strip()
                chan_id = "channel:%s" % name.lower().replace(" ", "_")
                self.channels[chan_id] = {"channelID": chan_id, "name": name, "members": {cid}, "ownerID": cid}
                return "%s@chat.evomu.local" % chan_id

            if service == "XmppChatMgr" and method == "AddCharacterToChannel":
                chan_raw = str(args[0]).split("@")[0]
                target_cid = int(args[1]) if len(args) > 1 else cid
                if chan_raw not in self.channels:
                    raise ValueError("ChannelNotFound: %s" % chan_raw)
                self.channels[chan_raw]["members"].add(target_cid)
                return {"channelID": chan_raw, "characterID": target_cid, "joined": True}

            if service in ("LSC", "XmppChatMgr") and method == "JoinChannel":
                chan_raw = str(args[0]).split("@")[0]
                chan = self.channels.setdefault(chan_raw, {"channelID": chan_raw, "name": chan_raw, "members": set(), "ownerID": None})
                chan["members"].add(cid)
                self.emit_to_char(cid, "OnChannelJoined", [{"$py": "String", "val": chan_raw}])
                return {"channelID": chan_raw, "joined": True}

            if service in ("LSC", "XmppChatMgr") and method == "GetMembers":
                chan_raw = str(args[0]).split("@")[0]
                if chan_raw not in self.channels or cid not in self.channels[chan_raw]["members"]:
                    raise ValueError("ChannelAccessDenied: not a member")
                rows = [{"characterID": m, "channelID": chan_raw} for m in sorted(self.channels[chan_raw]["members"])]
                return {"channelID": chan_raw, "members": rows}

            if service in ("LSC", "XmppChatMgr") and method == "SendMessage":
                chan_raw = str(args[0]).split("@")[0]
                text = str(args[1])
                if chan_raw not in self.channels or cid not in self.channels[chan_raw]["members"]:
                    raise ValueError("ChannelAccessDenied: must join channel")
                for m in self.channels[chan_raw]["members"]:
                    self.emit_to_char(m, "OnClientEvent_ChatMessageSent", [])
                return {"channelID": chan_raw, "sent": True, "text": text}

            if service == "mailMgr" and method == "SendMail":
                recs = list(args[0]) if isinstance(args[0], (list, tuple)) else [int(args[0])]
                title = str(args[3]) if len(args) >= 5 else str(args[1])
                body = str(args[4]) if len(args) >= 5 else str(args[2])
                mid = self._alloc_id()
                self.mails[mid] = {
                    "messageID": mid,
                    "senderID": cid,
                    "toCharacterIDs": [int(x) for x in recs],
                    "title": title,
                    "body": body,
                }
                for rc in recs:
                    if int(rc) != cid:
                        self.emit_to_char(
                            int(rc),
                            "OnMailSent",
                            [
                                {"$py": "Integer", "val": mid},
                                {"$py": "Integer", "val": cid},
                                {"$py": "Integer", "val": 0},
                                {"$py": "List", "val": [{"$py": "Integer", "val": int(x)} for x in recs]},
                                {"$py": "None"},
                                {"$py": "None"},
                                {"$py": "String", "val": title},
                                {"$py": "Integer", "val": 0},
                            ],
                        )
                return mid

            if service == "mailMgr" and method in ("SyncMail", "GetMailHeaders"):
                rows = []
                filter_ids = set(int(x) for x in args[0]) if (method == "GetMailHeaders" and args) else None
                for mid, m in self.mails.items():
                    if filter_ids is not None and mid not in filter_ids:
                        continue
                    if cid != m["senderID"] and cid not in m["toCharacterIDs"]:
                        continue
                    rows.append({
                        "messageID": mid,
                        "senderID": m["senderID"],
                        "title": m["title"],
                        "read": (cid, mid) in self.read_mails,
                    })
                if method == "SyncMail":
                    return {"oldMail": [], "newMail": rows, "mailStatus": []}
                return rows

            if service == "mailMgr" and method == "GetBody":
                mid = int(args[0])
                m = self.mails.get(mid)
                if not m:
                    raise ValueError("MailNotFound: %d" % mid)
                if cid != m["senderID"] and cid not in m["toCharacterIDs"]:
                    raise ValueError("AccessDenied: not your mail")
                self.read_mails.add((cid, mid))
                return zlib.compress(m["body"].encode("utf-8"))

            if service in ("fleetMgr", "fleetObjectHandler"):
                return self._handle_fleet(session_id, cid, method, args)

            if service == "trademgr":
                return self._handle_trade(session_id, cid, method, args, bound_id=bound_id)

            if service == "contractProxy":
                return self._handle_contract(cid, method, args)

            if service == "crimewatch":
                return self._handle_duel(cid, method, args)

            if service == "corpRegistry":
                return self._handle_corp(cid, method, args)

            if service == "marketProxy":
                return self._handle_market(cid, method, args)

            raise ValueError("UnimplementedRPC: %s.%s" % (service, method))

    def _handle_fleet(self, session_id: int, cid: int, method: str, args: list):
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

        if method == "RejectInvite":
            hint = args[0] if args else None
            fid = hint if (isinstance(hint, int) and not isinstance(hint, bool)) else self.fleet_invites.get(cid, 0)
            fl = self.fleets.get(fid)
            if not fl or cid not in fl["invites"]:
                return {"fleetID": 0, "rejected": False}
            fl["invites"].discard(cid)
            self.fleet_invites.pop(cid, None)
            self.emit_to_char(fl["bossID"], "OnFleetJoinReject", [{"$py": "Integer", "val": cid}, {"$py": "None"}])
            return {"fleetID": fid, "rejected": True}

        if method == "GetFleetID":
            fl = next((f for f in self.fleets.values() if cid in f["members"]), None)
            return fl["fleetID"] if fl else None

        if method == "GetInitState":
            fl = next((f for f in self.fleets.values() if cid in f["members"]), None)
            if not fl:
                raise ValueError("NotInFleet: not in fleet")
            return {"fleetID": fl["fleetID"], "bossID": fl["bossID"], "members": dict(fl["members"])}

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
            fl = next((f for f in self.fleets.values() if cid in f["members"]), None)
            target, wid, sid, role = int(args[0]), int(args[1]), int(args[2]), int(args[3])
            fl["members"][target] = {"charID": target, "wingID": wid, "squadID": sid, "role": role}
            return {"fleetID": fl["fleetID"], "characterID": target}

        if method == "FleetWarp":
            fl = next((f for f in self.fleets.values() if cid in f["members"]), None)
            return {"fleetID": fl["fleetID"], "status": "FleetWarpInitiated", "destinationID": int(args[0])}

        if method == "KickMember":
            fl = next((f for f in self.fleets.values() if cid in f["members"]), None)
            target = int(args[0])
            fl["members"].pop(target, None)
            self.emit_to_char(target, "OnFleetLeave", [{"$py": "Integer", "val": target}])
            return {"kickedCharacterID": target, "fleetID": fl["fleetID"]}

        if method == "LeaveFleet":
            fl = next((f for f in self.fleets.values() if cid in f["members"]), None)
            if not fl:
                raise ValueError("NotInFleet: not in fleet")
            fl["members"].pop(cid, None)
            self.emit_to_char(cid, "OnFleetLeave", [{"$py": "Integer", "val": cid}])
            return {"fleetID": fl["fleetID"], "left": True, "disbanded": False}

        raise ValueError("Unimplemented fleet method %s" % method)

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
            self.emit_to_char(
                partner_id,
                "OnTradeInitiate",
                [
                    {"$py": "Integer", "val": cid},
                    {"$py": "String", "val": "N=1:%d" % bid_b},
                    {"$py": "List", "val": []},
                ],
            )
            return ("N=1:%d" % bid_a).encode("ascii")

        if bound_id is not None:
            entry = self.bound_objects.get((session_id, bound_id))
            if entry is None:
                raise ValueError("InvalidBoundObject: Bound object %d does not exist" % bound_id)
            if entry[0] != "trademgr":
                raise ValueError(
                    "BoundObjectOwnershipViolation: Bound object %d is no longer valid in current session context"
                    % bound_id
                )
            _, tid = entry
            action_args = args
        elif args and isinstance(args[0], int) and args[0] in self.trades:
            tid = int(args[0])
            action_args = args[1:]
        else:
            raise ValueError("TradeNotFound: missing or closed trade session")

        tr = self.trades.get(tid)
        if not tr or tr["completed"] or tr["cancelled"]:
            raise ValueError("CustomInfo: Trade session is already closed")
        is_a = (cid == tr["char_a"])
        if not is_a and cid != tr["char_b"]:
            raise ValueError("AccessDenied: not a trader")

        if method == "List":
            return {"tradeContainerID": tid, "stationID": tr["station_id"], "completed": tr["completed"]}

        if method == "AddItem":
            iid = int(action_args[0])
            qty = int(action_args[1]) if len(action_args) > 1 else self.items[iid]["quantity"]
            it = self.items[iid]
            if it["ownerID"] != cid or qty <= 0 or qty > it["quantity"]:
                raise ValueError("InvalidTradeItem: cannot stage %d x%d" % (iid, qty))
            lst = tr["items_a"] if is_a else tr["items_b"]
            lst.append((iid, qty))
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
                # Commit atomic ISK & item swap
                net_to_b = tr["money_a"] - tr["money_b"]
                self.chars[tr["char_a"]]["balance"] -= net_to_b
                self.chars[tr["char_b"]]["balance"] += net_to_b
                for src, dst, entries in (
                    (tr["char_a"], tr["char_b"], tr["items_a"]),
                    (tr["char_b"], tr["char_a"], tr["items_b"]),
                ):
                    for iid, qty in entries:
                        it = self.items[iid]
                        if qty < it["quantity"]:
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

    def _handle_contract(self, cid: int, method: str, args: list):
        if method == "CreateContract":
            spec = args[0] if isinstance(args[0], dict) else {}
            contract_id = self._alloc_id()
            ctype = str(spec.get("type", "ItemExchange"))
            price = float(spec.get("price", 0.0))
            reward = float(spec.get("reward", 0.0))
            collateral = float(spec.get("collateral", 0.0))
            item_id = int(spec.get("itemID", 0) or 0)
            qty = int(spec.get("quantity", 0) or 0)
            if reward > 0:
                self.chars[cid]["balance"] -= reward
            if item_id > 0 and qty > 0:
                it = self.items[item_id]
                if qty < it["quantity"]:
                    it["quantity"] -= qty
                    esc_id = self._alloc_id()
                    self.items[esc_id] = {
                        "itemID": esc_id, "typeID": it["typeID"], "ownerID": cid,
                        "locationID": -contract_id, "flagID": 4, "quantity": qty, "singleton": 0,
                    }
                    esc_item_id = esc_id
                else:
                    it["locationID"] = -contract_id
                    esc_item_id = item_id
            else:
                esc_item_id = 0
            self.contracts[contract_id] = {
                "contractID": contract_id,
                "type": ctype,
                "issuerID": cid,
                "assigneeID": int(spec.get("assigneeID", 0) or 0),
                "acceptorID": None,
                "status": "Outstanding",
                "price": price,
                "reward": reward,
                "collateral": collateral,
                "itemID": esc_item_id,
                "stationID": 60003760,
                "highestBid": 0.0,
                "highestBidder": None,
            }
            return contract_id

        contract_id = int(args[0])
        c = self.contracts.get(contract_id)
        if not c:
            raise ValueError("ContractNotFound: %d" % contract_id)
        if method == "GetContract":
            return dict(c)
        if method == "AcceptContract":
            c["acceptorID"] = cid
            if c["type"] == "ItemExchange":
                self.chars[cid]["balance"] -= c["price"]
                self.chars[c["issuerID"]]["balance"] += c["price"]
                if c["itemID"]:
                    self.items[c["itemID"]]["ownerID"] = cid
                    self.items[c["itemID"]]["locationID"] = c["stationID"]
                c["status"] = "Completed"
            elif c["type"] == "Courier":
                self.chars[cid]["balance"] -= c["collateral"]
                c["status"] = "InProgress"
            return {"contractID": contract_id, "status": c["status"]}
        if method == "PlaceBid":
            bid = float(args[1])
            if bid <= c["highestBid"]:
                raise ValueError("BidTooLow: bid must exceed current")
            if c["highestBidder"] is not None:
                self.chars[c["highestBidder"]]["balance"] += c["highestBid"]
            self.chars[cid]["balance"] -= bid
            c["highestBid"] = bid
            c["highestBidder"] = cid
            return {"contractID": contract_id, "highestBid": bid}
        if method == "CompleteContract":
            if c["acceptorID"] != cid or c["status"] != "InProgress":
                raise ValueError("InvalidContractState")
            payout = c["collateral"] + c["reward"]
            self.chars[cid]["balance"] += payout
            if c["itemID"]:
                self.items[c["itemID"]]["ownerID"] = c["issuerID"]
                self.items[c["itemID"]]["locationID"] = c["stationID"]
            c["status"] = "Completed"
            return {"contractID": contract_id, "status": "Completed", "totalPayoutISK": payout}
        if method == "RejectContract":
            if c["assigneeID"] != cid or c["status"] != "Outstanding":
                raise ValueError("ContractOwnershipViolation")
            if c["reward"] > 0:
                self.chars[c["issuerID"]]["balance"] += c["reward"]
            if c["itemID"]:
                self.items[c["itemID"]]["ownerID"] = c["issuerID"]
                self.items[c["itemID"]]["locationID"] = c["stationID"]
            c["status"] = "Rejected"
            return {"contractID": contract_id, "status": "Rejected"}
        raise ValueError("Unimplemented contract method %s" % method)

    def _handle_duel(self, cid: int, method: str, args: list):
        if method == "StartDuelChallenge":
            target = int(args[0])
            if target == cid:
                raise ValueError("InvalidDuelTarget")
            self.duel_challenges[(cid, target)] = 134000000000000000
            self.emit_to_char(
                target,
                "OnDuelChallenge",
                [
                    {"$py": "Integer", "val": cid},
                    {"$py": "Integer", "val": self.chars[cid]["corporationID"]},
                    {"$py": "None"},
                    {"$py": "Integer", "val": 134000000000000000},
                ],
            )
            return {"challengerID": cid, "targetID": target, "challengeIssued": True}
        if method == "RespondToDuelChallenge":
            challenger = int(args[0])
            accept = bool(args[2]) if len(args) >= 3 else bool(args[1])
            if (challenger, cid) not in self.duel_challenges:
                raise ValueError("NoPendingDuelChallenge")
            self.duel_challenges.pop((challenger, cid), None)
            if accept:
                self.emit_to_char(cid, "OnCrimewatchEngagementCreated", [{"$py": "Integer", "val": challenger}, {"$py": "Integer", "val": 999}])
                self.emit_to_char(challenger, "OnCrimewatchEngagementCreated", [{"$py": "Integer", "val": cid}, {"$py": "Integer", "val": 999}])
            return {"challengerID": challenger, "accepted": accept}
        raise ValueError("Unimplemented duel method %s" % method)

    def _handle_corp(self, cid: int, method: str, args: list):
        if method == "InsertApplication":
            corp_id = int(args[0])
            corp = self.corps.get(corp_id)
            if not corp:
                raise ValueError("CorporationNotFound")
            app_id = self._alloc_id()
            corp["applications"][app_id] = {"applicationID": app_id, "corporationID": corp_id, "characterID": cid, "status": "Applied"}
            self.emit_to_char(cid, "OnCorporationApplicationChanged", [{"$py": "Integer", "val": corp_id}, {"$py": "Integer", "val": cid}, {"$py": "Integer", "val": app_id}, {"$py": "Dict", "val": []}])
            return {"applicationID": app_id, "status": "Applied"}
        if method == "InsertInvitation":
            target = int(args[0])
            corp_id = self.chars[cid]["corporationID"]
            corp = self.corps.get(corp_id)
            if not corp or corp["ceoID"] != cid:
                raise ValueError("CorpRoleDenied")
            app_id = self._alloc_id()
            corp["applications"][app_id] = {"applicationID": app_id, "corporationID": corp_id, "characterID": target, "status": "Invited"}
            self.emit_to_char(target, "OnCorporationApplicationChanged", [{"$py": "Integer", "val": corp_id}, {"$py": "Integer", "val": target}, {"$py": "Integer", "val": app_id}, {"$py": "Dict", "val": []}])
            return {"applicationID": app_id, "characterID": target, "corporationID": corp_id, "joined": False}
        if method == "UpdateApplicationOffer":
            app_id = int(args[0])
            action = str(args[1])
            for corp in self.corps.values():
                if app_id in corp["applications"]:
                    app = corp["applications"][app_id]
                    app["status"] = action
                    if action.lower() == "accepted":
                        corp["members"].add(app["characterID"])
                        self.chars[app["characterID"]]["corporationID"] = corp["corpID"]
                    return {"applicationID": app_id, "status": action}
            raise ValueError("ApplicationNotFound")
        if method == "GetMyApplications":
            apps = []
            for corp in self.corps.values():
                for app in corp["applications"].values():
                    if app["characterID"] == cid:
                        apps.append(dict(app))
            return apps
        if method in ("ResignFromCorp", "KickOutMember"):
            target = int(args[0]) if (method == "KickOutMember" and args) else cid
            corp_id = self.chars[target]["corporationID"]
            corp = self.corps.get(corp_id)
            if corp:
                corp["members"].discard(target)
            self.chars[target]["corporationID"] = 1000045
            return {"characterID": target, "corporationID": 1000045}
        raise ValueError("Unimplemented corp method %s" % method)

    def _handle_market(self, cid: int, method: str, args: list):
        if method == "PlaceBuyOrder":
            st_id, tid, price, qty = int(args[0]), int(args[1]), float(args[2]), int(args[3])
            escrow = price * qty
            if self.chars[cid]["balance"] < escrow:
                raise ValueError("NotEnoughMoney")
            self.chars[cid]["balance"] -= escrow
            oid = self._alloc_id()
            self.market_orders[oid] = {"orderID": oid, "ownerID": cid, "bid": True, "typeID": tid, "price": price, "volRemaining": qty, "escrow": escrow, "stationID": st_id}
            return {"orderID": oid}
        if method == "PlaceMultiSellOrder":
            entries = args[0]
            oids = []
            for ent in entries:
                iid = int(ent["itemID"])
                qty = int(ent["quantity"])
                price = float(ent["price"])
                it = self.items[iid]
                if it["ownerID"] != cid or it["quantity"] < qty:
                    raise ValueError("InvalidSellItem")
                it["quantity"] -= qty
                if it["quantity"] == 0:
                    del self.items[iid]
                oid = self._alloc_id()
                self.market_orders[oid] = {"orderID": oid, "ownerID": cid, "bid": False, "typeID": it["typeID"], "price": price, "volRemaining": qty, "stationID": int(ent["stationID"])}
                oids.append(oid)
            return {"orderIDs": oids}
        if method == "CancelCharOrder":
            oid = int(args[0])
            ord_rec = self.market_orders.pop(oid, None)
            if not ord_rec or ord_rec["ownerID"] != cid:
                raise ValueError("OrderNotFound")
            if ord_rec["bid"]:
                self.chars[cid]["balance"] += ord_rec["escrow"]
            else:
                new_iid = self._alloc_id()
                self.items[new_iid] = {"itemID": new_iid, "typeID": ord_rec["typeID"], "ownerID": cid, "locationID": ord_rec["stationID"], "flagID": 4, "quantity": ord_rec["volRemaining"], "singleton": 0}
            return True
        raise ValueError("Unimplemented market method %s" % method)


class _LoopbackBridgeServer(object):
    """Real TCP bridge server speaking `evomu_bridge`'s 4-byte LE JSON wire framing."""

    def __init__(self, router: _FakeWorldRouter) -> None:
        self.router = router
        self._sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        self._sock.bind(("127.0.0.1", 0))
        self._sock.listen(8)
        self._sock.settimeout(0.2)
        self.port = self._sock.getsockname()[1]
        self._stop = False
        self._next_sess = 0
        self._thread = threading.Thread(target=self._accept_loop, daemon=True)
        self._thread.start()

    def _accept_loop(self) -> None:
        while not self._stop:
            try:
                conn, _ = self._sock.accept()
            except socket.timeout:
                continue
            except Exception:
                break
            self._next_sess += 1
            sid = self._next_sess
            t = threading.Thread(target=self._serve_conn, args=(sid, conn), daemon=True)
            t.start()

    def _serve_conn(self, sid: int, conn: socket.socket) -> None:
        write_lock = threading.Lock()

        def send_frame(obj: dict) -> None:
            payload = json.dumps(obj).encode("utf-8")
            with write_lock:
                conn.sendall(struct.pack("<I", len(payload)) + payload)

        def send_event(event_name: str, pyrep_args: list) -> None:
            try:
                send_frame({"kind": "ServerEvent", "tick": 1, "event": event_name, "args": pyrep_args})
            except Exception:
                pass

        self.router.register_session(sid, send_event)
        try:
            while not self._stop:
                hdr = b""
                while len(hdr) < 4:
                    chunk = conn.recv(4 - len(hdr))
                    if not chunk:
                        return
                    hdr += chunk
                ln = struct.unpack("<I", hdr)[0]
                body = b""
                while len(body) < ln:
                    chunk = conn.recv(ln - len(body))
                    if not chunk:
                        return
                    body += chunk
                req = json.loads(body.decode("utf-8"))
                req_id = req.get("req_id")
                try:
                    args = [evomu_bridge.from_pyrep_json(a) for a in req.get("args", [])]
                    kwargs = {k: evomu_bridge.from_pyrep_json(v) for k, v in req.get("kwargs", {}).items()}
                    res = self.router.handle_rpc(
                        sid, req["service"], req["method"], args, kwargs, bound_id=req.get("bound_id")
                    )
                    reply = {"Ok": evomu_bridge.to_pyrep_json(res)}
                except Exception as exc:
                    msg = str(exc)
                    code = msg.split(":", 1)[0] if ":" in msg else type(exc).__name__
                    reply = {"Err": {"code": code, "message": msg}}
                send_frame({"kind": "RpcResponse", "req_id": req_id, "result": reply})
        except Exception:
            pass
        finally:
            self.router.unregister_session(sid)
            try:
                conn.close()
            except Exception:
                pass

    def close(self) -> None:
        self._stop = True
        try:
            self._sock.close()
        except Exception:
            pass


class PartnerDriverUnitAndWireTests(unittest.TestCase):
    """Tests `partner_driver.py` and `run_journeys` fail-closed guarantees and full 2-party protocols."""

    def setUp(self) -> None:
        self.router = _FakeWorldRouter()
        self.srv = _LoopbackBridgeServer(self.router)
        self.addCleanup(self.srv.close)

    def _connect_client1(self):
        sm1 = pd.PartnerServiceManager()
        b1 = evomu_bridge.install_service_manager_hook(sm1, host="127.0.0.1", port=self.srv.port)
        self.addCleanup(b1.close)
        sm1.RemoteSvc("authentication").Login("demo", "demo-secret")
        sm1.RemoteSvc("charUnboundMgr").SelectCharacterID(90000001)
        return sm1, b1

    def _make_partner(self, **cfg_overrides):
        cfg = pd.PartnerConfig(
            host="127.0.0.1",
            bridge_port=self.srv.port,
            event_wait_timeout=0.5,
            **cfg_overrides,
        )
        p = pd.PartnerDriver(config=cfg)
        self.addCleanup(p.close)
        return p

    def test_server_config_defaults_to_normal_player_account_and_gm_is_explicit(self):
        player_spec = pd.default_partner_account_spec(gm_partner=False)
        self.assertFalse(player_spec.is_gm)
        player_toml = pd.format_partner_server_config_toml(player_spec)
        self.assertIn("[[player_accounts]]", player_toml)
        self.assertIn('username = "other"', player_toml)
        self.assertNotIn("[[admin_accounts]]", player_toml)

        gm_spec = pd.default_partner_account_spec(gm_partner=True)
        self.assertTrue(gm_spec.is_gm)
        gm_toml = pd.format_partner_server_config_toml(gm_spec)
        self.assertIn("[[admin_accounts]]", gm_toml)
        self.assertIn("character_id = 90000004", gm_toml)
        self.assertNotIn("[[player_accounts]]", gm_toml)

        # Verify run_journeys embeds partner account in evomu_harness.toml (normal player by default).
        rj = _load_run_journeys()
        tmp = tempfile.mkdtemp(prefix="evomu_1203_cfg_")
        self.addCleanup(lambda: shutil.rmtree(tmp, ignore_errors=True))
        journeys_file = os.path.join(tmp, "j.json")
        with open(journeys_file, "w") as jf:
            json.dump({"journeys": [{"id": "launch_login", "title": "Launch"}]}, jf)
        with mock.patch.object(rj, "find_server_binary", return_value="/fake/eve-server"), \
             mock.patch.object(rj, "spawn_eve_server", side_effect=RuntimeError("stop-after-cfg")):
            with self.assertRaises(RuntimeError):
                rj.main(["--out", tmp, "--journeys", journeys_file, "--skip-real-client"])
        with open(os.path.join(tmp, "evomu_harness.toml"), "r") as cf:
            cfg_txt = cf.read()
        self.assertEqual(cfg_txt.count("[[player_accounts]]"), 2)
        self.assertIn('username = "demo"', cfg_txt)
        self.assertIn('username = "other"', cfg_txt)
        self.assertNotIn("[[admin_accounts]]", cfg_txt)

        # Explicit --gm-partner must first seed fresh SQLite WITHOUT [[admin_accounts]] so
        # `seed_demo` is NEVER suppressed, stop cleanly, then rewrite TOML with [[admin_accounts]].
        tmp_gm = tempfile.mkdtemp(prefix="evomu_1203_gm_")
        self.addCleanup(lambda: shutil.rmtree(tmp_gm, ignore_errors=True))
        observed_tomls = []

        class _SeedProc(object):
            pid = 424242

            def poll(self):
                return None

        def _capture_spawn(**kwargs):
            with open(kwargs["cfg_path"], "r") as f:
                observed_tomls.append(f.read())
            if len(observed_tomls) == 1:
                return _SeedProc()
            raise RuntimeError("stop-after-live-cfg")

        with mock.patch.object(rj, "find_server_binary", return_value="/fake/eve-server"), \
             mock.patch.object(rj, "spawn_eve_server", side_effect=_capture_spawn), \
             mock.patch.object(rj, "stop_eve_server", return_value=0) as stop_mock:
            with self.assertRaises(RuntimeError):
                rj.main(["--out", tmp_gm, "--journeys", journeys_file, "--skip-real-client", "--gm-partner"])
        self.assertEqual(len(observed_tomls), 2)
        self.assertEqual(stop_mock.call_count, 1)
        # Pass 1 (fresh DB seed): seed_demo=true and zero [[admin_accounts]]
        self.assertIn("seed_demo = true", observed_tomls[0])
        self.assertNotIn("[[admin_accounts]]", observed_tomls[0])
        self.assertIn('username = "demo"', observed_tomls[0])
        # Pass 2 (live run): retains seed_demo=true and appends [[admin_accounts]] for partner_gm
        self.assertIn("seed_demo = true", observed_tomls[1])
        self.assertEqual(observed_tomls[1].count("[[player_accounts]]"), 1)
        self.assertEqual(observed_tomls[1].count("[[admin_accounts]]"), 1)
        self.assertIn('username = "partner_gm"', observed_tomls[1])
        self.assertIn("character_id = 90000004", observed_tomls[1])

        # Seed-init non-zero exit must fail closed before live spawn.
        tmp_gm_fail = tempfile.mkdtemp(prefix="evomu_1203_gm_fail_")
        self.addCleanup(lambda: shutil.rmtree(tmp_gm_fail, ignore_errors=True))
        with mock.patch.object(rj, "find_server_binary", return_value="/fake/eve-server"), \
             mock.patch.object(rj, "spawn_eve_server", return_value=_SeedProc()) as sp_fail, \
             mock.patch.object(rj, "stop_eve_server", return_value=2):
            with self.assertRaises(RuntimeError) as seed_err:
                rj.main(["--out", tmp_gm_fail, "--journeys", journeys_file, "--skip-real-client", "--gm-partner"])
        self.assertIn("Seed-init eve-server exited", str(seed_err.exception))
        self.assertEqual(sp_fail.call_count, 1)

        # Parallel worker spawning forwards --gm-partner only when enabled.
        worker_spec = {
            "worker_id": "worker_1",
            "out_dir": os.path.join(tmp_gm, "w1"),
            "stage_root": os.path.join(tmp_gm, "stage"),
            "settings_profile": "evomu_w1",
            "ports": {k: 27000 + i for i, k in enumerate(rj.WORKER_PORT_KEYS)},
            "journey_ids": ["launch_login"],
        }
        base_args = types.SimpleNamespace(
            journeys=journeys_file,
            host="127.0.0.1",
            client_app=rj.DEFAULT_CLIENT_APP,
            client_login="demo:demo-secret",
            auto_select_character=90000001,
            client_wait=60.0,
            server_bin="",
            gm_partner=False,
            launch_real_client=False,
            skip_real_client=True,
            bridge_harness_test=False,
            silent=False,
        )
        cmd_no_gm, _ = rj.build_worker_command_and_env(base_args, worker_spec)
        self.assertNotIn("--gm-partner", cmd_no_gm)
        base_args.gm_partner = True
        cmd_gm, _ = rj.build_worker_command_and_env(base_args, worker_spec)
        self.assertIn("--gm-partner", cmd_gm)

    def test_hollow_checks_eliminated_and_fail_closed_in_partner_and_ipc(self):
        sm1, _ = self._connect_client1()
        partner = self._make_partner()
        ready = partner.ensure_ready()
        self.assertTrue(ready["ok"], ready)
        self.assertEqual(ready["char2_id"], 90000002)

        # 1. test_chat_with_c2: fails when channel doesn't exist, partner not a member, or msg missing.
        self.assertFalse(partner.test_chat_with_partner("", "hi")["ok"])
        self.assertFalse(partner.test_chat_with_partner("channel:nonexistent", "")["ok"])
        chan = sm1.RemoteSvc("XmppChatMgr").CreatePlayerOwnedChannel("Squad", None, "MOTD")
        res_not_member = partner.test_chat_with_partner(chan, "hello")
        self.assertFalse(res_not_member["ok"])
        self.assertIn("not a member", res_not_member["error"])

        sm1.RemoteSvc("XmppChatMgr").AddCharacterToChannel(chan, 90000002, 1)
        res_chat_ok = partner.test_chat_with_partner(chan, "Hello from client 1")
        self.assertTrue(res_chat_ok["ok"], res_chat_ok)
        self.assertTrue(res_chat_ok["server_reply"]["sent"])
        self.assertEqual(res_chat_ok["server_reply"]["text"], "Hello from client 1")
        self.assertTrue(any(n["event"] == "OnClientEvent_ChatMessageSent" for n in res_chat_ok["notifications"]))

        # 2. c2_check_ball_and_dock: fails closed when target ball is missing EVEN IF DoDestinyUpdate > 0!
        partner.undock()
        res_missing_ball = partner.check_ball_and_dock(target_ball_id=999999999, wait_timeout=0.1)
        self.assertFalse(res_missing_ball["ok"])
        self.assertFalse(res_missing_ball["saw_ship"])
        self.assertGreater(res_missing_ball["updates"], 0)
        self.assertIn("not found in", res_missing_ball["error"])

        # Fails closed on invalid ball_id <= 0
        self.assertFalse(partner.check_ball_and_dock(target_ball_id=0)["ok"])

        # Succeeds ONLY when Client 1 ship ball actually exists in space!
        sm1.RemoteSvc("ship").Undock()
        partner.undock()
        res_ball_ok = partner.check_ball_and_dock(target_ball_id=100000001)
        self.assertTrue(res_ball_ok["ok"], res_ball_ok)
        self.assertTrue(res_ball_ok["saw_ship"])
        self.assertTrue(any(n["event"] == "DoDestinyUpdate" for n in res_ball_ok["notifications"]))
        sm1.RemoteSvc("stationSvc").Dock(60003760)

        # 3. c2_read_mail: NEVER swallows exceptions; fails on missing/unauthorized mail, passes on real mail.
        self.assertFalse(partner.mail_read(0)["ok"])
        missing_mail = partner.mail_read(77777777)
        self.assertFalse(missing_mail["ok"])
        self.assertIn("not found", missing_mail["error"].lower())

        mail_id = sm1.RemoteSvc("mailMgr").SendMail([90000002], None, None, "Test Subj", "Secret Body", False, False)
        read_ok = partner.mail_read(mail_id, expected_substring="Secret Body", expected_sender_id=90000001)
        self.assertTrue(read_ok["ok"], read_ok)
        self.assertEqual(read_ok["body"], "Secret Body")
        self.assertEqual(read_ok["body_text"], "Secret Body")
        # server_reply must preserve raw mailMgr.GetBody payload (hex-encoded zlib bytes), not decompressed text
        self.assertIsInstance(read_ok["server_reply"], dict)
        self.assertIn("__bytes_hex__", read_ok["server_reply"])
        self.assertEqual(read_ok["header"]["senderID"], 90000001)

        # Verify run_journeys IpcCoordinator delegates to PartnerDriver & fails closed on hollow cases
        rj = _load_run_journeys()
        tmp = tempfile.mkdtemp(prefix="evomu_1203_ipc_")
        self.addCleanup(lambda: shutil.rmtree(tmp, ignore_errors=True))
        ipc = rj.IpcCoordinator("127.0.0.1", self.srv.port, os.path.join(tmp, "c2.log"), {})
        self.addCleanup(ipc.close)
        ipc._ensure_c2()
        ipc_mail_fail = ipc._run_c2_cmd("c2_read_mail", {"mail_id": 88888888})
        self.assertFalse(ipc_mail_fail["ok"])
        self.assertIn("not found", ipc_mail_fail["error"].lower())
        with self.assertRaises(RuntimeError) as mail_err:
            ipc._run_c2_cmd("c2_read_mail", {"mail_id": 88888888, "require_header": False})
        self.assertIn("MailNotFound", str(mail_err.exception))
        self.assertTrue(ipc._run_c2_cmd("c2_undock_jita", {})["ok"])
        ipc_ball_fail = ipc._run_c2_cmd("c2_check_ball_and_dock", {"target_ball_id": 88888888, "wait_timeout": 0.05})
        self.assertFalse(ipc_ball_fail["ok"])
        self.assertFalse(ipc_ball_fail["saw_ship"])

    def test_all_partner_commands_report_reply_notifications_and_never_return_ok_on_exception(self):
        class _BoomService(object):
            def __init__(self, exc):
                self._exc = exc

            def __getattr__(self, _name):
                def _raise(*_a, **_kw):
                    raise self._exc

                return _raise

        class _BoomSM(object):
            def __init__(self):
                self.events = []

            def RemoteSvc(self, _name):
                return _BoomService(RuntimeError("simulated bridge fault"))

        partner = pd.PartnerDriver(
            config=pd.PartnerConfig(bridge_port=1, event_wait_timeout=0.05),
            sm=_BoomSM(),
            bridge=types.SimpleNamespace(connected=True, close=lambda: None),
            allow_injected_sm=True,
        )
        partner.authenticated = True

        failing_commands = [
            ("partner_get_state", {}),
            ("partner_move_to_station", {"station_id": 60003760}),
            ("partner_move_to_grid", {"target_ball_id": 100000001}),
            ("c2_undock_jita", {}),
            ("c2_check_ball_and_dock", {"target_ball_id": 100000001}),
            ("test_chat_with_c2", {"channel_id": "ch:1", "msg": "hi"}),
            ("partner_chat_create_channel", {"name": "Squad"}),
            ("partner_chat_add_character", {"channel_id": "ch:1", "target_char_id": 90000001}),
            ("partner_chat_join", {"channel_id": "ch:1"}),
            ("partner_chat_send", {"channel_id": "ch:1", "msg": "hi"}),
            ("partner_chat_get_members", {"channel_id": "ch:1"}),
            ("partner_send_mail", {"recipient_ids": [90000001], "subject": "s", "body": "b"}),
            ("c2_read_mail", {"mail_id": 10}),
            ("partner_list_unread_mail", {}),
            ("partner_fleet_create", {}),
            ("partner_fleet_invite", {"target_char_id": 90000001}),
            ("c2_accept_fleet", {"fleet_id": 50}),
            ("partner_fleet_reject", {"fleet_id": 50}),
            ("partner_fleet_leave", {}),
            ("partner_fleet_kick", {"target_char_id": 90000001}),
            ("partner_fleet_move_member", {"target_char_id": 90000001, "wing_id": 1, "squad_id": 1}),
            ("partner_fleet_create_wing", {}),
            ("partner_fleet_create_squad", {"wing_id": 1}),
            ("partner_fleet_warp", {"destination_id": 60003760}),
            ("partner_fleet_state", {}),
            ("partner_trade_initiate", {"target_char_id": 90000001}),
            ("partner_trade_add_item", {"trade_id": 1, "item_id": 2}),
            ("partner_trade_offer_money", {"trade_id": 1, "amount_isk": 10.0}),
            ("c2_complete_trade", {"trade_id": 1}),
            ("partner_trade_cancel", {"trade_id": 1}),
            ("partner_contract_get_info", {"contract_id": 1}),
            ("partner_contract_accept", {"contract_id": 1}),
            ("partner_contract_bid", {"contract_id": 1, "bid_amount": 5000.0}),
            ("partner_contract_complete", {"contract_id": 1}),
            ("partner_contract_reject", {"contract_id": 1}),
            ("c2_process_contracts", {"c_ex": 1}),
            ("partner_duel_challenge", {"target_char_id": 90000001}),
            ("partner_duel_respond", {"challenger_id": 90000001, "accept": True}),
            ("partner_corp_apply", {"corp_id": 98000001}),
            ("partner_corp_invite", {"target_char_id": 90000001}),
            ("partner_corp_respond_application", {"application_id": 1}),
            ("partner_corp_leave", {}),
            ("partner_corp_kick", {"target_char_id": 90000001}),
            ("c2_buy_tritanium", {"type_id": 34, "price": 10.0, "qty": 5}),
            ("partner_place_sell_order", {"station_id": 60003760, "type_id": 34, "item_id": 200000002, "price": 10.0, "quantity": 5}),
            ("partner_cancel_order", {"order_id": 1}),
            ("partner_give_cash", {"target_id": 90000001, "amount_isk": 100.0}),
            ("partner_add_to_bounty", {"target_id": 90000001, "amount_isk": 100000.0}),
            ("nonexistent_cmd", {}),
        ]
        for cmd, payload in failing_commands:
            res = partner.execute_command(cmd, payload)
            self.assertFalse(res["ok"], msg="Command %s unexpectedly returned ok=True: %r" % (cmd, res))
            self.assertIn("notifications", res)
            self.assertIn("server_reply", res)
            self.assertTrue(res.get("error"), msg="Command %s missing error message" % cmd)

    def test_two_session_trade_conservation_and_mid_trade_disconnect_and_cancel(self):
        sm1, _ = self._connect_client1()
        partner = self._make_partner()
        self.assertTrue(partner.ensure_ready()["ok"])

        # --- Happy path: Client 1 offers 100 Tritanium + 50,000 ISK; Partner offers 50 Pyerite (type 35) ---
        a_before = pd.capture_party_inventory_and_wallet(sm1, station_id=60003760)
        b_before = pd.capture_party_inventory_and_wallet(partner.sm, station_id=60003760)

        moniker_a = sm1.RemoteSvc("trademgr").InitiateTrade(90000002, 60003760)
        bid_a = pd.extract_bound_id(moniker_a)
        bound_a = evomu_bridge.RemoteServiceShim(sm1.RemoteSvc("trademgr")._bridge, "trademgr", bound_id=bid_a)
        t_info = bound_a.List()
        trade_id = pd.extract_int_id(t_info, ("tradeContainerID",))
        bound_a.AddItem(200000001, 100)
        bound_a.OfferMoney(50000.0)
        bound_a.MakeOffer(True)

        # Wait until partner receives OnTradeInitiate notification
        ev = partner.sm.wait_for_event(0, "OnTradeInitiate", timeout=1.0)
        self.assertIsNotNone(ev)
        bid_b = pd.extract_bound_id(ev[1][1])
        self.assertIsNotNone(bid_b)

        # Partner checks get_state shows pending trade session
        st_res = partner.get_state(station_id=60003760)
        self.assertTrue(st_res["ok"], st_res)
        self.assertEqual(len(st_res["state"]["pending_trade_sessions"]), 1)

        # Partner stages 50 Pyerite (resets Client 1's accept flag per EVE rules), Client 1 accepts, then Partner accepts!
        add_b = partner.trade_add_item(trade_id=trade_id, item_id=200000003, qty=50, bound_id=bid_b)
        self.assertTrue(add_b["ok"], add_b)
        self.assertTrue(any(n["event"] == "OnTradeOfferReset" for n in add_b["notifications"]))
        bound_a.MakeOffer(True)
        res_trade = partner.trade_accept(
            trade_id=trade_id,
            bound_id=bid_b,
            station_id=60003760,
            expect_complete=True,
        )
        self.assertTrue(res_trade["ok"], res_trade)
        self.assertTrue(res_trade["completed"])
        self.assertTrue(any(n["event"] == "OnTradeComplete" for n in res_trade["notifications"]))

        a_after = pd.capture_party_inventory_and_wallet(sm1, station_id=60003760)
        b_after = pd.capture_party_inventory_and_wallet(partner.sm, station_id=60003760)
        cons = pd.verify_two_party_conservation(
            a_before, a_after, b_before, b_after,
            stated_fees_isk=0.0,
            expected_a_isk_delta=-50000.0,
            expected_b_isk_delta=50000.0,
        )
        self.assertTrue(cons["ok"], cons)
        self.assertEqual(cons["item_deltas_by_type"][34]["a_delta"], -100)
        self.assertEqual(cons["item_deltas_by_type"][34]["b_delta"], 100)
        self.assertEqual(cons["item_deltas_by_type"][35]["a_delta"], 50)
        self.assertEqual(cons["item_deltas_by_type"][35]["b_delta"], -50)

        # --- Mid-trade disconnect after Client 1 accepted: nothing duplicated, nothing lost ---
        a_disc_before = pd.capture_party_inventory_and_wallet(sm1, station_id=60003760)
        b_disc_before = pd.capture_party_inventory_and_wallet(partner.sm, station_id=60003760)
        moniker_a2 = sm1.RemoteSvc("trademgr").InitiateTrade(90000002, 60003760)
        bound_a2 = evomu_bridge.RemoteServiceShim(sm1.RemoteSvc("trademgr")._bridge, "trademgr", bound_id=pd.extract_bound_id(moniker_a2))
        trade_id2 = pd.extract_int_id(bound_a2.List(), ("tradeContainerID",))
        bound_a2.AddItem(200000001, 100)
        bound_a2.OfferMoney(50000.0)
        bound_a2.MakeOffer(True)
        disc_res = partner.trade_disconnect(trade_id=trade_id2, station_id=60003760)
        self.assertTrue(disc_res["ok"], disc_res)
        self.assertTrue(partner.reconnect()["ok"])
        a_disc_after = pd.capture_party_inventory_and_wallet(sm1, station_id=60003760)
        b_disc_after = pd.capture_party_inventory_and_wallet(partner.sm, station_id=60003760)
        cons_disc = pd.verify_two_party_conservation(
            a_disc_before, a_disc_after, b_disc_before, b_disc_after,
            stated_fees_isk=0.0, expected_a_isk_delta=0.0, expected_b_isk_delta=0.0,
        )
        self.assertTrue(cons_disc["ok"], cons_disc)
        self.assertEqual(cons_disc["item_deltas_by_type"][34]["a_delta"], 0)
        self.assertEqual(cons_disc["item_deltas_by_type"][34]["b_delta"], 0)

        # --- Mid-trade explicit cancel (`Abort`) ---
        cur3 = partner.sm.mark_cursor()
        moniker_a3 = sm1.RemoteSvc("trademgr").InitiateTrade(90000002, 60003760)
        bound_a3 = evomu_bridge.RemoteServiceShim(sm1.RemoteSvc("trademgr")._bridge, "trademgr", bound_id=pd.extract_bound_id(moniker_a3))
        trade_id3 = pd.extract_int_id(bound_a3.List(), ("tradeContainerID",))
        ev3 = partner.sm.wait_for_event(cur3, "OnTradeInitiate", timeout=1.0)
        self.assertIsNotNone(ev3)
        bid_b3 = pd.extract_bound_id(ev3[1][1])
        cancel_res = partner.trade_cancel(
            trade_id=trade_id3, bound_id=bid_b3, station_id=60003760,
            party_a_before=a_disc_after, party_a_after=pd.capture_party_inventory_and_wallet(sm1, station_id=60003760),
        )
        self.assertTrue(cancel_res["ok"], cancel_res)
        self.assertTrue(any(n["event"] == "OnTradeCancel" for n in cancel_res["notifications"]))

    def test_two_session_fleet_contracts_duels_corp_market_cash_bounty_and_state(self):
        sm1, _ = self._connect_client1()
        partner = self._make_partner()
        self.assertTrue(partner.ensure_ready()["ok"])

        # 1. Fleet: invite -> reject -> re-invite -> accept -> wing/squad/move/warp/kick
        fl = sm1.RemoteSvc("fleetMgr").CreateFleet("Alpha", "Ready")
        fid = fl["fleetID"]
        sm1.RemoteSvc("fleetMgr").Invite(90000002, None, None, 4)
        self.assertIsNotNone(partner.sm.wait_for_event(0, "OnFleetInvite", timeout=1.0))
        rej = partner.fleet_reject_invite()
        self.assertTrue(rej["ok"], rej)
        self.assertTrue(rej["rejected"])
        sm1.RemoteSvc("fleetMgr").Invite(90000002, None, None, 4)
        acc = partner.fleet_accept_invite(fleet_id=fid)
        self.assertTrue(acc["ok"], acc)
        self.assertTrue(any(n["event"] == "OnFleetJoin" for n in acc["notifications"]))
        fstate = partner.fleet_get_state()
        self.assertTrue(fstate["ok"], fstate)
        self.assertEqual(len(fstate["members"]), 2)
        self.assertTrue(partner.fleet_leave()["ok"])

        # Partner-led fleet actions (create wing/squad, invite C1, move, warp, kick)
        pf = partner.fleet_create("Partner Wing", "Ops")
        self.assertTrue(pf["ok"], pf)
        w = partner.fleet_create_wing("Wing Bravo")
        self.assertTrue(w["ok"], w)
        sq = partner.fleet_create_squad(w["wing_id"], "Squad One")
        self.assertTrue(sq["ok"], sq)
        self.assertTrue(partner.fleet_invite(90000001)["ok"])
        sm1.RemoteSvc("fleetMgr").AcceptInvite(pf["fleet_id"], 0, 0)
        self.assertTrue(partner.fleet_move_member(90000001, w["wing_id"], sq["squad_id"], 4)["ok"])
        self.assertTrue(partner.fleet_warp(60003760)["ok"])
        self.assertTrue(partner.fleet_kick_member(90000001)["ok"])
        self.assertTrue(partner.fleet_leave()["ok"])

        # 2. Contracts: reject, exchange accept, auction bid, courier accept + complete + conservation
        c_rej = sm1.RemoteSvc("contractProxy").CreateContract(
            {"type": "Courier", "assigneeID": 90000002, "reward": 5000.0, "collateral": 10000.0, "itemID": 200000001, "quantity": 5}
        )
        self.assertTrue(partner.contract_get_info(c_rej)["ok"])
        self.assertTrue(partner.contract_reject(c_rej)["ok"])

        a_c_before = pd.capture_party_inventory_and_wallet(sm1, station_id=60003760)
        c_ex = sm1.RemoteSvc("contractProxy").CreateContract(
            {"type": "ItemExchange", "assigneeID": 90000002, "price": 25000.0, "itemID": 200000001, "quantity": 5}
        )
        c_auc = sm1.RemoteSvc("contractProxy").CreateContract({"type": "Auction", "price": 10000.0})
        c_cour = sm1.RemoteSvc("contractProxy").CreateContract(
            {"type": "Courier", "assigneeID": 90000002, "reward": 15000.0, "collateral": 10000.0, "itemID": 200000001, "quantity": 5}
        )
        proc = partner.process_contracts(c_ex=c_ex, c_auc=c_auc, c_cour=c_cour, bid_amount=15000.0)
        self.assertTrue(proc["ok"], proc)
        a_c_after = pd.capture_party_inventory_and_wallet(sm1, station_id=60003760)
        cons_c = pd.verify_two_party_conservation(
            a_c_before, a_c_after, proc["b_before"], proc["b_after"],
            stated_fees_isk=15000.0,  # 15,000 ISK escrowed in active auction bid
            expected_a_isk_delta=10000.0,  # +25k exchange - 15k courier reward
            expected_b_isk_delta=-25000.0,  # -25k exchange - 15k bid + 15k courier reward
        )
        self.assertTrue(cons_c["ok"], cons_c)

        # 3. Duels: challenge -> decline -> challenge -> accept -> OnCrimewatchEngagementCreated
        duel_cur1 = partner.sm.mark_cursor()
        sm1.RemoteSvc("crimewatch").StartDuelChallenge(90000002)
        self.assertIsNotNone(partner.sm.wait_for_event(duel_cur1, "OnDuelChallenge", timeout=1.0))
        self.assertTrue(partner.duel_respond(accept=False)["ok"])
        duel_cur2 = partner.sm.mark_cursor()
        sm1.RemoteSvc("crimewatch").StartDuelChallenge(90000002)
        self.assertIsNotNone(partner.sm.wait_for_event(duel_cur2, "OnDuelChallenge", timeout=1.0))
        duel_acc = partner.duel_respond(accept=True)
        self.assertTrue(duel_acc["ok"], duel_acc)
        self.assertTrue(any(n["event"] == "OnCrimewatchEngagementCreated" for n in duel_acc["notifications"]))

        # 3b. Move to grid & move back to station + partner chat API
        sm1.RemoteSvc("ship").Undock()
        mg = partner.move_to_grid(solar_system_id=30000142, target_item_id=60003760, target_ball_id=100000001)
        self.assertTrue(mg["ok"], mg)
        self.assertTrue(mg["saw_ship"])
        ms_dock = partner.move_to_station(station_id=60003760)
        self.assertTrue(ms_dock["ok"], ms_dock)
        self.assertEqual(ms_dock["station_id"], 60003760)
        sm1.RemoteSvc("stationSvc").Dock(60003760)

        ch_res = partner.chat_create_channel("PartnerOps", None, "Ops")
        self.assertTrue(ch_res["ok"], ch_res)
        self.assertTrue(partner.chat_add_character(ch_res["channel_id"], 90000001)["ok"])
        self.assertTrue(partner.chat_send(ch_res["channel_id"], "o7 squad")["ok"])
        mem_res = partner.chat_get_members(ch_res["channel_id"])
        self.assertTrue(mem_res["ok"], mem_res)
        self.assertIn(90000001, mem_res["member_ids"])
        self.assertIn(90000002, mem_res["member_ids"])
        rcv_res = partner.chat_get_received()
        self.assertTrue(rcv_res["ok"], rcv_res)
        self.assertGreaterEqual(len(rcv_res["messages"]), 1)

        # 3c. Individual contract_accept, contract_place_bid, contract_complete
        c_ex2 = sm1.RemoteSvc("contractProxy").CreateContract(
            {"type": "ItemExchange", "assigneeID": 90000002, "price": 1000.0, "itemID": 200000001, "quantity": 2}
        )
        self.assertTrue(partner.contract_accept(c_ex2)["ok"])
        c_auc2 = sm1.RemoteSvc("contractProxy").CreateContract({"type": "Auction", "price": 1000.0})
        self.assertTrue(partner.contract_place_bid(c_auc2, 2000.0)["ok"])
        c_cour2 = sm1.RemoteSvc("contractProxy").CreateContract(
            {"type": "Courier", "assigneeID": 90000002, "reward": 1000.0, "collateral": 500.0, "itemID": 200000001, "quantity": 2}
        )
        self.assertTrue(partner.contract_accept(c_cour2)["ok"])
        self.assertTrue(partner.contract_complete(c_cour2)["ok"])

        # 4. Corporation: apply -> C1 accepts -> partner leaves -> C1 invites -> partner accepts -> C1 kicks
        app = partner.corp_apply(98000001, "Let me in")
        self.assertTrue(app["ok"], app)
        sm1.RemoteSvc("corpRegistry").UpdateApplicationOffer(app["application_id"], "Accepted")
        self.assertEqual(self.router.chars[90000002]["corporationID"], 98000001)
        self.assertTrue(partner.corp_leave()["ok"])
        self.assertEqual(self.router.chars[90000002]["corporationID"], 1000045)
        inv = sm1.RemoteSvc("corpRegistry").InsertInvitation(90000002)
        self.assertTrue(partner.corp_respond_application(inv["applicationID"], "Accepted")["ok"])
        sm1.RemoteSvc("corpRegistry").KickOutMember(90000002)
        self.assertEqual(self.router.chars[90000002]["corporationID"], 1000045)

        # 5. Market buy, sell, cancel
        buy = partner.market_place_buy_order(60003760, 34, 25.0, 4)
        self.assertTrue(buy["ok"], buy)
        self.assertTrue(partner.market_cancel_order(buy["order_id"])["ok"])
        sell = partner.market_place_sell_order(60003760, 34, 200000002, 50.0, 5)
        self.assertTrue(sell["ok"], sell)

        # 6. GiveCash & AddToBounty with conservation checks
        a_g_b = pd.capture_party_inventory_and_wallet(sm1, station_id=60003760)
        gc = partner.give_cash(90000001, 12345.0, "Fuel")
        self.assertTrue(gc["ok"], gc)
        a_g_a = pd.capture_party_inventory_and_wallet(sm1, station_id=60003760)
        self.assertTrue(
            pd.verify_two_party_conservation(
                a_g_b, a_g_a, gc["b_before"], gc["b_after"],
                stated_fees_isk=0.0, expected_a_isk_delta=12345.0, expected_b_isk_delta=-12345.0,
            )["ok"]
        )

        bnt = partner.add_to_bounty(90000001, 100000.0, party_a_before=a_g_a, party_a_after=a_g_a)
        self.assertTrue(bnt["ok"], bnt)
        self.assertTrue(bnt["conservation"]["ok"])

        # 7. Mail send + unread + GetState summary
        ms = partner.mail_send([90000001], "Partner Mail", "From partner")
        self.assertTrue(ms["ok"], ms)
        sm1.RemoteSvc("mailMgr").SendMail([90000002], None, None, "Unread Note", "Unread body", False, False)
        unread = partner.mail_list_unread()
        self.assertTrue(unread["ok"])
        self.assertGreaterEqual(unread["unread_count"], 1)
        state = partner.get_state(station_id=60003760)
        self.assertTrue(state["ok"], state)
        self.assertIn("location", state["state"])
        self.assertIn("wallet_isk", state["state"])
        self.assertIn("items", state["state"])
        self.assertGreaterEqual(len(state["state"]["unread_mail"]), 1)

    def test_conservation_verifier_catches_duplication_loss_isk_drift_and_singleton_overlap(self):
        a_b = {"isk": 1000.0, "items_by_type": {34: 100, 587: 1}, "items_by_id": {10: {"type_id": 587, "qty": 1, "singleton": True}}}
        b_b = {"isk": 500.0, "items_by_type": {34: 50}, "items_by_id": {}}

        # Duplication (+1 unit of 34)
        a_dup = {"isk": 1000.0, "items_by_type": {34: 101, 587: 1}, "items_by_id": {10: {"type_id": 587, "qty": 1, "singleton": True}}}
        res_dup = pd.verify_two_party_conservation(a_b, a_dup, b_b, b_b)
        self.assertFalse(res_dup["ok"])
        self.assertFalse(res_dup["items_conserved"])
        self.assertIn("duplicated", res_dup["errors"][0])

        # Loss (-1 unit of 34)
        a_loss = {"isk": 1000.0, "items_by_type": {34: 99, 587: 1}, "items_by_id": {10: {"type_id": 587, "qty": 1, "singleton": True}}}
        res_loss = pd.verify_two_party_conservation(a_b, a_loss, b_b, b_b)
        self.assertFalse(res_loss["ok"])
        self.assertIn("lost", res_loss["errors"][0])

        # ISK created out of thin air
        b_isk = {"isk": 600.0, "items_by_type": {34: 50}, "items_by_id": {}}
        res_isk = pd.verify_two_party_conservation(a_b, a_b, b_b, b_isk)
        self.assertFalse(res_isk["ok"])
        self.assertFalse(res_isk["isk_conserved"])

        # Overlapping singleton itemID owned by both parties simultaneously
        b_ov = {"isk": 500.0, "items_by_type": {34: 50}, "items_by_id": {10: {"type_id": 587, "qty": 1, "singleton": True}}}
        res_ov = pd.verify_two_party_conservation(a_b, a_b, b_b, b_ov)
        self.assertFalse(res_ov["ok"])
        self.assertIn("Duplicate itemID", res_ov["errors"][0])

    def test_consecutive_incoming_trades_without_disconnect_or_bound_id_and_conflict_guard(self):
        sm1, _ = self._connect_client1()
        partner = self._make_partner()
        self.assertTrue(partner.ensure_ready()["ok"])

        # Trade 1: incoming trade WITHOUT passing bound_id to partner methods
        a_before_1 = pd.capture_party_inventory_and_wallet(sm1, station_id=60003760)
        b_before_1 = pd.capture_party_inventory_and_wallet(partner.sm, station_id=60003760)
        cur1 = partner.sm.mark_cursor()
        mon_a1 = sm1.RemoteSvc("trademgr").InitiateTrade(90000002, 60003760)
        bound_a1 = evomu_bridge.RemoteServiceShim(
            sm1.RemoteSvc("trademgr")._bridge, "trademgr", bound_id=pd.extract_bound_id(mon_a1)
        )
        tid1 = pd.extract_int_id(bound_a1.List(), ("tradeContainerID",))
        self.assertIsNotNone(partner.sm.wait_for_event(cur1, "OnTradeInitiate", timeout=1.0))
        bound_a1.OfferMoney(1000.0)
        bound_a1.MakeOffer(True)
        add1 = partner.trade_add_item(trade_id=tid1, item_id=200000003, qty=5)
        self.assertTrue(add1["ok"], add1)
        bound_a1.MakeOffer(True)
        acc1 = partner.trade_accept(trade_id=tid1, station_id=60003760, expect_complete=True)
        self.assertTrue(acc1["ok"], acc1)
        self.assertTrue(acc1["completed"])
        self.assertEqual(partner.sm.pending_trade_sessions, {})

        # Trade 2 on the SAME session (no disconnect, no bound_id passed!)
        cur2 = partner.sm.mark_cursor()
        mon_a2 = sm1.RemoteSvc("trademgr").InitiateTrade(90000002, 60003760)
        bound_a2 = evomu_bridge.RemoteServiceShim(
            sm1.RemoteSvc("trademgr")._bridge, "trademgr", bound_id=pd.extract_bound_id(mon_a2)
        )
        tid2 = pd.extract_int_id(bound_a2.List(), ("tradeContainerID",))
        self.assertNotEqual(tid1, tid2)
        self.assertIsNotNone(partner.sm.wait_for_event(cur2, "OnTradeInitiate", timeout=1.0))
        bound_a2.OfferMoney(2500.0)
        bound_a2.MakeOffer(True)
        add2 = partner.trade_add_item(trade_id=tid2, item_id=200000003, qty=7)
        self.assertTrue(add2["ok"], add2)
        bound_a2.MakeOffer(True)
        acc2 = partner.trade_accept(trade_id=tid2, station_id=60003760, expect_complete=True)
        self.assertTrue(acc2["ok"], acc2)
        self.assertTrue(acc2["completed"])
        self.assertEqual(partner.sm.pending_trade_sessions, {})

        a_after_2 = pd.capture_party_inventory_and_wallet(sm1, station_id=60003760)
        b_after_2 = pd.capture_party_inventory_and_wallet(partner.sm, station_id=60003760)
        cons = pd.verify_two_party_conservation(
            a_before_1, a_after_2, b_before_1, b_after_2,
            stated_fees_isk=0.0, expected_a_isk_delta=-3500.0, expected_b_isk_delta=3500.0,
        )
        self.assertTrue(cons["ok"], cons)
        self.assertEqual(cons["item_deltas_by_type"][35]["a_delta"], 12)
        self.assertEqual(cons["item_deltas_by_type"][35]["b_delta"], -12)

        # Untouched incoming trade cancelled by Client 1 is evicted when next trade resolves
        cur3 = partner.sm.mark_cursor()
        mon_a3 = sm1.RemoteSvc("trademgr").InitiateTrade(90000002, 60003760)
        bound_a3 = evomu_bridge.RemoteServiceShim(
            sm1.RemoteSvc("trademgr")._bridge, "trademgr", bound_id=pd.extract_bound_id(mon_a3)
        )
        tid3 = pd.extract_int_id(bound_a3.List(), ("tradeContainerID",))
        self.assertIsNotNone(partner.sm.wait_for_event(cur3, "OnTradeInitiate", timeout=1.0))
        bound_a3.Abort()
        self.assertIsNotNone(partner.sm.wait_for_event(cur3, "OnTradeCancel", timeout=1.0))

        cur4 = partner.sm.mark_cursor()
        mon_a4 = sm1.RemoteSvc("trademgr").InitiateTrade(90000002, 60003760)
        bound_a4 = evomu_bridge.RemoteServiceShim(
            sm1.RemoteSvc("trademgr")._bridge, "trademgr", bound_id=pd.extract_bound_id(mon_a4)
        )
        tid4 = pd.extract_int_id(bound_a4.List(), ("tradeContainerID",))
        self.assertIsNotNone(partner.sm.wait_for_event(cur4, "OnTradeInitiate", timeout=1.0))
        bound_a4.MakeOffer(True)
        acc4 = partner.trade_accept(trade_id=tid4, station_id=60003760, expect_complete=True)
        self.assertTrue(acc4["ok"], acc4)
        self.assertEqual(partner.sm.pending_trade_sessions, {})

        # Conflicting single-entry trade_id MUST NOT fall back to an unrelated bound_id
        cur5 = partner.sm.mark_cursor()
        mon_a5 = sm1.RemoteSvc("trademgr").InitiateTrade(90000002, 60003760)
        bound_a5 = evomu_bridge.RemoteServiceShim(
            sm1.RemoteSvc("trademgr")._bridge, "trademgr", bound_id=pd.extract_bound_id(mon_a5)
        )
        tid5 = pd.extract_int_id(bound_a5.List(), ("tradeContainerID",))
        ev5 = partner.sm.wait_for_event(cur5, "OnTradeInitiate", timeout=1.0)
        self.assertIsNotNone(ev5)
        bid5 = pd.extract_bound_id(ev5[1][1])
        partner.sm.record_trade_bound_id(bid5, tid5)
        wrong_res = partner.trade_offer_money(trade_id=tid5 + 999, amount_isk=10.0)
        self.assertFalse(wrong_res["ok"])
        self.assertIn("TradeNotFound", wrong_res["error"])
        self.assertTrue(partner.trade_cancel(trade_id=tid5)["ok"])
        self.assertEqual(partner.sm.pending_trade_sessions, {})

    def test_chat_watermark_and_channel_filter_prevent_false_positives(self):
        sm1, _ = self._connect_client1()
        partner = self._make_partner()
        self.assertTrue(partner.ensure_ready()["ok"])

        chan_a = sm1.RemoteSvc("XmppChatMgr").CreatePlayerOwnedChannel("RoomAlpha", None, "A")
        chan_b = sm1.RemoteSvc("XmppChatMgr").CreatePlayerOwnedChannel("RoomBeta", None, "B")
        sm1.RemoteSvc("XmppChatMgr").AddCharacterToChannel(chan_a, 90000002, 1)
        sm1.RemoteSvc("XmppChatMgr").AddCharacterToChannel(chan_b, 90000002, 1)

        # 1. Partner's own prior send (zero-arg OnClientEvent_ChatMessageSent echo) must NOT satisfy expect_incoming=True
        self.assertTrue(partner.chat_send(chan_a, "echo-only")["ok"])
        echo_fail = partner.test_chat_with_partner(chan_a, "second", expect_incoming=True, wait_timeout=0.05)
        self.assertFalse(echo_fail["ok"])
        self.assertIn("Expected incoming chat notification", echo_fail["error"])

        # 2. Zero-arg OnClientEvent_ChatMessageSent must NOT bypass chat_get_received(channel_id=...)
        rcv_filtered = partner.chat_get_received(channel_id=chan_a)
        self.assertTrue(rcv_filtered["ok"], rcv_filtered)
        self.assertEqual(rcv_filtered["messages"], [])
        self.assertGreaterEqual(rcv_filtered["unattributed_count"], 1)

        # 3. Cross-channel OnLSC notification for chan_a must NOT match chan_b in either helper
        partner.sm.ScatterEvent("OnLSC", "channel:roomalpha", "from room alpha")
        cross_fail = partner.test_chat_with_partner(chan_b, "in beta", expect_incoming=True, wait_timeout=0.05)
        self.assertFalse(cross_fail["ok"])
        self.assertEqual(partner.chat_get_received(channel_id=chan_b)["messages"], [])
        self.assertEqual(len(partner.chat_get_received(channel_id=chan_a)["messages"]), 1)

        # 4. Explicit since_cursor ignores pre-cursor events and accepts subsequent incoming messages
        partner.sm.ScatterEvent("OnLSC", "channel:roombeta", "stale beta msg")
        cur = partner.mark_chat_cursor()
        stale_fail = partner.test_chat_with_partner(
            chan_b, "after stale", expect_incoming=True, wait_timeout=0.05, since_cursor=cur
        )
        self.assertFalse(stale_fail["ok"])
        cur2 = partner.mark_chat_cursor()
        sm1.RemoteSvc("LSC").SendMessage(chan_b, "fresh from c1")
        ok_inc = partner.test_chat_with_partner(
            chan_b, "ack", expect_incoming=True, wait_timeout=0.5, since_cursor=cur2
        )
        self.assertTrue(ok_inc["ok"], ok_inc)

    def test_invalid_coercions_fail_closed_and_ipc_errors_preserve_reply_and_notifications(self):
        sm1, _ = self._connect_client1()
        partner = self._make_partner()
        self.assertTrue(partner.ensure_ready()["ok"])

        # 1. execute_command with None / non-numeric / bool args always returns ok=False without raising
        bad_exec_cases = [
            ("partner_place_buy_order", {"order_range": None}),
            ("partner_place_buy_order", {"station_id": "bad"}),
            ("partner_place_buy_order", {"price": "bad"}),
            ("partner_place_buy_order", {"price": float("nan")}),
            ("partner_place_buy_order", {"min_volume": None}),
            ("partner_place_sell_order", {"station_id": 60003760, "type_id": 34, "item_id": 1, "price": "bad", "quantity": 1}),
            ("partner_move_to_station", {"station_id": "bad"}),
            ("partner_move_to_station", {"station_id": None}),
            ("c2_check_ball_and_dock", {"target_ball_id": "bad"}),
            ("c2_check_ball_and_dock", {"target_ball_id": True}),
            ("partner_chat_add_character", {"channel_id": "ch:1", "target_char_id": "bad"}),
            ("partner_send_mail", {"recipient_ids": ["bad"], "subject": "s", "body": "b"}),
            ("c2_read_mail", {"mail_id": "bad"}),
            ("partner_fleet_warp", {"destination_id": "bad"}),
            ("partner_trade_initiate", {"target_char_id": "bad"}),
            ("partner_trade_cancel", {"trade_id": "bad"}),
            ("partner_contract_accept", {"contract_id": "bad"}),
            ("partner_contract_bid", {"contract_id": 1, "bid_amount": "bad"}),
            ("c2_process_contracts", {"c_ex": "bad"}),
            ("partner_give_cash", {"target_id": 90000001, "amount_isk": "bad"}),
            ("partner_add_to_bounty", {"target_id": "bad", "amount_isk": 100000.0}),
            ("partner_cancel_order", {"order_id": "bad"}),
        ]
        for cmd, payload in bad_exec_cases:
            res = partner.execute_command(cmd, payload)
            self.assertFalse(res["ok"], msg="%s(%r) unexpectedly returned ok=True: %r" % (cmd, payload, res))
            self.assertIn("server_reply", res)
            self.assertIn("notifications", res)
            self.assertTrue(res.get("error"))

        # 2. Direct method calls with None / non-numeric args fail closed too
        direct_bad = [
            partner.check_ball_and_dock("bad"),  # type: ignore[arg-type]
            partner.check_ball_and_dock(None),  # type: ignore[arg-type]
            partner.chat_add_character("ch:1", "bad"),  # type: ignore[arg-type]
            partner.mail_send(None, "s", "b"),  # type: ignore[arg-type]
            partner.mail_read("bad"),  # type: ignore[arg-type]
            partner.fleet_warp("bad"),  # type: ignore[arg-type]
            partner.trade_initiate("bad"),  # type: ignore[arg-type]
            partner.trade_cancel("bad"),  # type: ignore[arg-type]
            partner.market_place_buy_order(order_range=None),  # type: ignore[arg-type]
            partner.market_place_sell_order(60003760, 34, 1, "bad", 1),  # type: ignore[arg-type]
            partner.market_cancel_order("bad"),  # type: ignore[arg-type]
            partner.give_cash("bad", 10.0),  # type: ignore[arg-type]
            partner.add_to_bounty(90000001, "bad"),  # type: ignore[arg-type]
        ]
        for res in direct_bad:
            self.assertFalse(res["ok"], msg="Expected fail-closed dict, got %r" % (res,))
            self.assertIn("server_reply", res)
            self.assertIn("notifications", res)

        # 3. verify_two_party_conservation handles non-numeric deltas/maps/item keys cleanly
        valid = {"isk": 100.0, "items_by_type": {34: 1}, "items_by_id": {}}
        for kwargs in (
            {"expected_a_isk_delta": "bad"},
            {"expected_b_isk_delta": "bad"},
            {"escrowed_items_by_type": {34: "bad"}},
        ):
            r_bad = pd.verify_two_party_conservation(valid, valid, valid, valid, **kwargs)
            self.assertFalse(r_bad["ok"])
            self.assertTrue(r_bad["errors"])
        r_bad_id = pd.verify_two_party_conservation(
            valid, {"isk": 100.0, "items_by_type": {}, "items_by_id": {"bad_key": {}}}, valid, valid
        )
        self.assertFalse(r_bad_id["ok"])
        self.assertTrue(r_bad_id["errors"])

        # 4. Real IPC socket _serve_loop preserves server_reply & notifications on propagated errors
        rj = _load_run_journeys()
        tmp = tempfile.mkdtemp(prefix="evomu_1203_ipcerr_")
        self.addCleanup(lambda: shutil.rmtree(tmp, ignore_errors=True))
        ipc = rj.IpcCoordinator("127.0.0.1", self.srv.port, os.path.join(tmp, "c2.log"), {})
        self.addCleanup(ipc.close)

        def _ipc_send(obj):
            with socket.create_connection(("127.0.0.1", ipc.port), timeout=5.0) as s:
                s.sendall((json.dumps(obj) + "\n").encode("utf-8"))
                buf = b""
                while not buf.endswith(b"\n"):
                    chunk = s.recv(4096)
                    if not chunk:
                        break
                    buf += chunk
                return json.loads(buf.decode("utf-8"))

        # Ensure client2 is ready and verify non-exception failure returns server_reply + notifications
        self.assertTrue(_ipc_send({"cmd": "ensure_client2_ready"})["ok"])
        sent_mail_id = sm1.RemoteSvc("mailMgr").SendMail(
            [90000002], None, None, "Notice", "PingBodyText", False, False
        )
        self.assertIsNotNone(ipc.partner.sm.wait_for_event(0, "OnMailSent", timeout=1.0))

        miss_text_resp = _ipc_send(
            {"cmd": "c2_read_mail", "mail_id": sent_mail_id, "expected_substring": "NOT_IN_BODY"}
        )
        self.assertFalse(miss_text_resp["ok"])
        self.assertIsNotNone(miss_text_resp["server_reply"])
        self.assertIn("notifications", miss_text_resp)

        # Emit an event *during* the failing RPC call so notifications since command cursor contain OnMailSent
        orig_remote_svc = ipc.partner.sm.RemoteSvc

        class _EventDuringMailGetBodyProxy:
            def __init__(self, inner):
                self._inner = inner
                self._fired = False

            def __getattr__(self, attr):
                fn = getattr(self._inner, attr)
                if attr != "GetBody":
                    return fn

                def _wrapped(*args, **kwargs):
                    if not self._fired:
                        self._fired = True
                        ev_cursor = ipc.partner._mark_cursor()
                        sm1.RemoteSvc("mailMgr").SendMail(
                            [90000002], None, None, "MidError", "DuringGetBody", False, False
                        )
                        ipc.partner.sm.wait_for_event(ev_cursor, "OnMailSent", timeout=1.0)
                    return fn(*args, **kwargs)

                return _wrapped

        ipc.partner.sm.RemoteSvc = (
            lambda name: _EventDuringMailGetBodyProxy(orig_remote_svc(name))
            if name == "mailMgr"
            else orig_remote_svc(name)
        )
        try:
            err_resp = _ipc_send({"cmd": "c2_read_mail", "mail_id": 88888888, "require_header": False})
        finally:
            ipc.partner.sm.RemoteSvc = orig_remote_svc
        self.assertFalse(err_resp["ok"])
        self.assertIn("MailNotFound", err_resp["error"])
        self.assertIn("server_reply", err_resp)
        self.assertIn("notifications", err_resp)
        self.assertTrue(any(n["event"] == "OnMailSent" for n in err_resp["notifications"]))

        # Trigger propagated TypeError from order_range=None over IPC
        type_err_resp = _ipc_send({"cmd": "partner_place_buy_order", "order_range": None})
        self.assertFalse(type_err_resp["ok"])
        self.assertIn("TypeError", type_err_resp["error"])
        self.assertIn("server_reply", type_err_resp)
        self.assertIn("notifications", type_err_resp)

    def test_ensure_ready_closes_bridge_on_failure_and_ipc_gates_commands(self):
        # 1. Empty GetCharactersToSelect() closes bridge, clears authenticated, fails closed
        def _mk_fake_bridge(chars_reply, login_exc=None):
            closed_flag = [False]
            bridge_obj = types.SimpleNamespace(
                connected=True,
                close=lambda: (closed_flag.__setitem__(0, True), setattr(bridge_obj, "connected", False)),
            )

            class _FakeSM(pd.PartnerServiceManager):
                def RemoteSvc(self, svc):
                    if svc == "authentication":
                        def _login(*_a):
                            if login_exc is not None:
                                raise login_exc
                            return {"userID": 99}
                        return types.SimpleNamespace(Login=_login)
                    if svc == "charUnboundMgr":
                        return types.SimpleNamespace(
                            GetCharactersToSelect=lambda: chars_reply,
                            SelectCharacterID=lambda cid: {"characterID": cid},
                        )
                    raise AssertionError("Unexpected service %s" % svc)

            return bridge_obj, closed_flag, _FakeSM

        b_empty, empty_closed, sm_empty_cls = _mk_fake_bridge([])
        p_empty = pd.PartnerDriver(
            config=pd.PartnerConfig(bridge_port=self.srv.port),
            sm=sm_empty_cls(),
            bridge_installer=lambda *_a, **_kw: b_empty,
        )
        res_empty = p_empty.ensure_ready(propagate_exceptions=False)
        self.assertFalse(res_empty["ok"])
        self.assertTrue(empty_closed[0])
        self.assertIsNone(p_empty.bridge)
        self.assertFalse(p_empty.authenticated)

        # propagate_exceptions=True must raise RuntimeError on non-exception failure too
        b_empty2, empty_closed2, sm_empty2_cls = _mk_fake_bridge([])
        p_empty2 = pd.PartnerDriver(
            config=pd.PartnerConfig(bridge_port=self.srv.port),
            sm=sm_empty2_cls(),
            bridge_installer=lambda *_a, **_kw: b_empty2,
        )
        with self.assertRaises(RuntimeError):
            p_empty2.ensure_ready(propagate_exceptions=True)
        self.assertTrue(empty_closed2[0])
        self.assertIsNone(p_empty2.bridge)
        self.assertFalse(p_empty2.authenticated)

        # 2. Invalid characterID (<= 0) closes bridge and fails closed
        b_badid, badid_closed, sm_badid_cls = _mk_fake_bridge([{"characterID": 0}])
        p_badid = pd.PartnerDriver(
            config=pd.PartnerConfig(bridge_port=self.srv.port),
            sm=sm_badid_cls(),
            bridge_installer=lambda *_a, **_kw: b_badid,
        )
        with self.assertRaises(RuntimeError):
            p_badid.ensure_ready(propagate_exceptions=True)
        self.assertTrue(badid_closed[0])
        self.assertIsNone(p_badid.bridge)
        self.assertFalse(p_badid.authenticated)

        # 3. P2-01: explicit config.character_id absent from chars fails closed instead of falling back to chars[0]
        b_miss, miss_closed, sm_miss_cls = _mk_fake_bridge([{"characterID": 90000001}])
        p_miss = pd.PartnerDriver(
            config=pd.PartnerConfig(bridge_port=self.srv.port, character_id=90000004),
            sm=sm_miss_cls(),
            bridge_installer=lambda *_a, **_kw: b_miss,
        )
        res_miss = p_miss.ensure_ready(propagate_exceptions=False)
        self.assertFalse(res_miss["ok"])
        self.assertIn("90000004", res_miss["error"])
        self.assertTrue(miss_closed[0])
        self.assertIsNone(p_miss.bridge)
        self.assertFalse(p_miss.authenticated)

        # 4. Login exception closes bridge and keeps authenticated=False
        b_lexc, lexc_closed, sm_lexc_cls = _mk_fake_bridge([], login_exc=RuntimeError("bad login"))
        p_lexc = pd.PartnerDriver(
            config=pd.PartnerConfig(bridge_port=self.srv.port),
            sm=sm_lexc_cls(),
            bridge_installer=lambda *_a, **_kw: b_lexc,
        )
        res_lexc = p_lexc.ensure_ready(propagate_exceptions=False)
        self.assertFalse(res_lexc["ok"])
        self.assertTrue(lexc_closed[0])
        self.assertIsNone(p_lexc.bridge)
        self.assertFalse(p_lexc.authenticated)

        # 5. _require_ready_sm checks self.authenticated (open bridge with authenticated=False triggers ensure_ready)
        b_unauth = types.SimpleNamespace(connected=True, close=lambda: None)
        p_unauth = pd.PartnerDriver(
            config=pd.PartnerConfig(bridge_port=self.srv.port),
            sm=pd.PartnerServiceManager(),
            bridge=b_unauth,
            bridge_installer=lambda *_a, **_kw: (_ for _ in ()).throw(RuntimeError("reauth attempted")),
        )
        p_unauth.authenticated = False
        with self.assertRaises(RuntimeError) as reauth_err:
            p_unauth._require_ready_sm()
        self.assertIn("reauth attempted", str(reauth_err.exception))

        # 6. IpcCoordinator._ensure_c2 checks non-exception return dict and _handle_cmd skips _ensure_c2 for disconnect/reconnect/unknown
        rj = _load_run_journeys()
        tmp = tempfile.mkdtemp(prefix="evomu_1203_ipcgates_")
        self.addCleanup(lambda: shutil.rmtree(tmp, ignore_errors=True))
        ipc = rj.IpcCoordinator("127.0.0.1", self.srv.port, os.path.join(tmp, "c2.log"), {})
        self.addCleanup(ipc.close)

        with mock.patch.object(ipc.partner, "ensure_ready", return_value={"ok": False, "error": "empty chars"}):
            with self.assertRaises(RuntimeError) as c2_err:
                ipc._ensure_c2()
            self.assertIn("empty chars", str(c2_err.exception))
            with self.assertRaises(RuntimeError):
                ipc._handle_cmd({"cmd": "chat_get_received"})

        ensure_spy = []
        with mock.patch.object(ipc, "_ensure_c2", side_effect=lambda force=False: ensure_spy.append(force)):
            self.assertTrue(ipc._handle_cmd({"cmd": "disconnect"})["ok"])
            self.assertEqual(ensure_spy, [])
            unk_res = ipc._handle_cmd({"cmd": "totally_unknown_cmd"})
            self.assertFalse(unk_res["ok"])
            self.assertEqual(ensure_spy, [])
            reconn_res = ipc._handle_cmd({"cmd": "reconnect"})
            self.assertTrue(reconn_res["ok"], reconn_res)
            self.assertEqual(ensure_spy, [])
            self.assertTrue(ipc._handle_cmd({"cmd": "partner_chat_received"})["ok"])
            self.assertEqual(ensure_spy, [False])

    def test_p2_destiny_removal_sell_order_id_and_decimal_isk_cents(self):
        # P2-02: RemoveBall and RemoveBalls must return False in destiny_update_contains_ball
        self.assertFalse(pd.destiny_update_contains_ball([1, ("RemoveBall", (100000001,))], 100000001))
        self.assertFalse(pd.destiny_update_contains_ball([1, ("RemoveBalls", ([100000001],))], 100000001))
        self.assertTrue(pd.destiny_update_contains_ball([1, ("SetState", ({"ego": 100000001},))], 100000001))
        self.assertTrue(pd.destiny_update_contains_ball([1, ("AddBall", (({"itemID": 100000001},),))], 100000001))

        # P2-03: market_place_sell_order returns top-level order_id and order_ids
        partner = self._make_partner()
        self.assertTrue(partner.ensure_ready()["ok"])
        sell_res = partner.market_place_sell_order(60003760, 34, 200000002, 50.0, 5)
        self.assertTrue(sell_res["ok"], sell_res)
        self.assertGreater(sell_res["order_id"], 0)
        self.assertEqual(sell_res["order_ids"], [sell_res["order_id"]])

        # P2-04: Decimal precision in isk_to_cents above 2^53 / 100 and exact string/Decimal conversion
        self.assertEqual(pd.isk_to_cents(Decimal("100000000000000.01")), 10000000000000001)
        self.assertEqual(pd.isk_to_cents(Decimal("12345.675")), 1234568)
        self.assertEqual(pd.isk_to_cents(100000000), 10000000000)

    def test_stale_invalid_bound_object_trade_eviction_and_probe_fallback_guards(self):
        sm1, _ = self._connect_client1()
        partner = self._make_partner()
        self.assertTrue(partner.ensure_ready()["ok"])

        # 1. Initiate Trade A (server creates bid_a), abort it on server, and inject a stale
        # unresolved entry (trade_id=None) whose bound object was deleted from router.bound_objects.
        cur_a = partner.sm.mark_cursor()
        mon_a = sm1.RemoteSvc("trademgr").InitiateTrade(90000002, 60003760)
        bound_a = evomu_bridge.RemoteServiceShim(
            sm1.RemoteSvc("trademgr")._bridge, "trademgr", bound_id=pd.extract_bound_id(mon_a)
        )
        ev_a = partner.sm.wait_for_event(cur_a, "OnTradeInitiate", timeout=1.0)
        self.assertIsNotNone(ev_a)
        bid_a = pd.extract_bound_id(ev_a[1][1])
        self.assertIsNotNone(bid_a)
        bound_a.Abort()
        self.assertIsNotNone(partner.sm.wait_for_event(cur_a, "OnTradeCancel", timeout=1.0))

        # Re-seed dead bid_a with trade_id=None to simulate missed OnTradeCancel / race
        with partner.sm._lock:
            partner.sm.pending_trade_sessions[bid_a] = {
                "from_char_id": 90000001,
                "bound_id": bid_a,
                "trade_id": None,
                "trade_items": [],
                "ts": 0.0,
            }

        # Calling with tid_arg <= 0 while dead unresolved bid_a is sole entry must probe List(),
        # get InvalidBoundObject, evict bid_a, and never fall back to dead bid_a.
        res_dead_zero = partner.trade_offer_money(trade_id=0, amount_isk=10.0)
        self.assertFalse(res_dead_zero["ok"])
        self.assertNotIn(bid_a, partner.sm.pending_trade_sessions)

        # Calling with a new trade_id while dead bid_a is sole entry also evicts bid_a and never misroutes.
        with partner.sm._lock:
            partner.sm.pending_trade_sessions[bid_a] = {
                "from_char_id": 90000001,
                "bound_id": bid_a,
                "trade_id": None,
                "trade_items": [],
                "ts": 0.0,
            }
        cur_b = partner.sm.mark_cursor()
        mon_b = sm1.RemoteSvc("trademgr").InitiateTrade(90000002, 60003760)
        bound_b = evomu_bridge.RemoteServiceShim(
            sm1.RemoteSvc("trademgr")._bridge, "trademgr", bound_id=pd.extract_bound_id(mon_b)
        )
        tid_b = pd.extract_int_id(bound_b.List(), ("tradeContainerID",))
        ev_b = partner.sm.wait_for_event(cur_b, "OnTradeInitiate", timeout=1.0)
        self.assertIsNotNone(ev_b)
        bid_b = pd.extract_bound_id(ev_b[1][1])

        # With BOTH stale unresolved bid_a and live unresolved bid_b, tid_arg=0 probes both,
        # evicts bid_a via InvalidBoundObject, resolves bid_b, and routes cleanly to bid_b!
        offer_b = partner.trade_offer_money(trade_id=0, amount_isk=25.0)
        self.assertTrue(offer_b["ok"], offer_b)
        self.assertEqual(offer_b["trade_id"], tid_b)
        self.assertNotIn(bid_a, partner.sm.pending_trade_sessions)
        self.assertIn(bid_b, partner.sm.pending_trade_sessions)
        bound_b.MakeOffer(True)
        acc_b = partner.trade_accept(trade_id=tid_b, station_id=60003760, expect_complete=True)
        self.assertTrue(acc_b["ok"], acc_b)
        self.assertEqual(partner.sm.pending_trade_sessions, {})

        # 2. Non-stale List() probe failure on sole entry MUST prevent fallback to that failed bound_id
        with partner.sm._lock:
            partner.sm.pending_trade_sessions[777777] = {
                "from_char_id": 90000001,
                "bound_id": 777777,
                "trade_id": None,
                "trade_items": [],
                "ts": 0.0,
            }
        routed_bids = []

        def _fake_bound_proxy(svc, bid):
            if int(bid) == 777777:
                return types.SimpleNamespace(
                    List=lambda: (_ for _ in ()).throw(RuntimeError("transient probe failure")),
                    OfferMoney=lambda *_a: routed_bids.append(int(bid)),
                )
            return pd.PartnerDriver._bound_proxy(partner, svc, bid)

        with mock.patch.object(partner, "_bound_proxy", side_effect=_fake_bound_proxy):
            fail_probe = partner.trade_offer_money(trade_id=0, amount_isk=15.0)
            self.assertFalse(fail_probe["ok"])
            self.assertEqual(routed_bids, [])
        partner.sm.evict_trade_session(bound_id=777777)

        # 3. Verify all server stale-binding error signatures match
        for msg in (
            "EvoMu RPC Error [InvalidBoundObject]: Bound object 42 does not exist",
            "EvoMu RPC Error [BoundObjectOwnershipViolation]: Bound object 42 is not owned by this session",
            "Bound object 42 is no longer valid in current session context",
        ):
            self.assertTrue(pd.PartnerDriver._is_stale_trade_binding_error(RuntimeError(msg)), msg)

        # 4. Explicitly passed bound_id takes precedence over _trade_proxies[tid_arg]
        init_res = partner.trade_initiate(90000001, station_id=60003760)
        self.assertTrue(init_res["ok"], init_res)
        init_tid = init_res["trade_id"]
        init_bid = init_res["bound_id"]
        cached_calls = []
        explicit_calls = []
        partner._trade_proxies[init_tid] = types.SimpleNamespace(
            OfferMoney=lambda amt: (cached_calls.append(amt), {"tradeContainerID": init_tid})[1],
            MakeOffer=lambda *_a: {"tradeContainerID": init_tid},
        )
        orig_bound_proxy = partner._bound_proxy
        with mock.patch.object(
            partner,
            "_bound_proxy",
            side_effect=lambda svc, bid: (
                types.SimpleNamespace(
                    OfferMoney=lambda amt: (explicit_calls.append((bid, amt)), {"tradeContainerID": init_tid})[1]
                )
                if int(bid) == init_bid + 100
                else orig_bound_proxy(svc, bid)
            ),
        ):
            ov_res = partner.trade_offer_money(trade_id=init_tid, amount_isk=5.0, bound_id=init_bid + 100)
            self.assertTrue(ov_res["ok"], ov_res)
            self.assertEqual(cached_calls, [])
            self.assertEqual(explicit_calls, [(init_bid + 100, 5.0)])
        self.assertTrue(partner.trade_cancel(trade_id=init_tid, bound_id=init_bid)["ok"])

    def test_post_connection_disconnect_and_reset_keep_require_ready_sm_fail_closed(self):
        rj = _load_run_journeys()
        tmp = tempfile.mkdtemp(prefix="evomu_1203_postdisc_")
        self.addCleanup(lambda: shutil.rmtree(tmp, ignore_errors=True))
        ipc = rj.IpcCoordinator("127.0.0.1", self.srv.port, os.path.join(tmp, "c2.log"), {})
        self.addCleanup(ipc.close)

        # Connect first so ipc.partner.sm becomes a real PartnerServiceManager
        self.assertTrue(ipc._handle_cmd({"cmd": "reconnect"})["ok"])
        self.assertIsInstance(ipc.partner.sm, pd.PartnerServiceManager)
        self.assertFalse(ipc.partner._allow_injected_sm)

        # Post-connection disconnect() must NOT enable _allow_injected_sm when _run_c2_cmd runs
        self.assertTrue(ipc._handle_cmd({"cmd": "disconnect"})["ok"])
        self.assertIsNone(ipc.partner.bridge)
        self.assertFalse(ipc.partner.authenticated)
        self.assertFalse(ipc.partner._allow_injected_sm)

        # Block reconnection and verify both _run_c2_cmd and _require_ready_sm fail closed
        with mock.patch.object(
            ipc.partner, "_install_bridge", side_effect=RuntimeError("bridge unavailable after disconnect")
        ):
            with self.assertRaises(RuntimeError) as err1:
                ipc._run_c2_cmd("partner_chat_received", {})
            self.assertIn("bridge unavailable", str(err1.exception))
            self.assertFalse(ipc.partner._allow_injected_sm)
            with self.assertRaises(RuntimeError):
                ipc.partner._require_ready_sm()

        # Reconnect again, then reset_connections() -> must also fail closed
        self.assertTrue(ipc._handle_cmd({"cmd": "reconnect"})["ok"])
        ipc.reset_connections()
        self.assertIsNone(ipc.partner.bridge)
        self.assertFalse(ipc.partner.authenticated)
        self.assertFalse(ipc.partner._allow_injected_sm)
        with mock.patch.object(
            ipc.partner, "_install_bridge", side_effect=RuntimeError("bridge unavailable after reset")
        ):
            with self.assertRaises(RuntimeError) as err2:
                ipc._run_c2_cmd("partner_chat_received", {})
            self.assertIn("bridge unavailable", str(err2.exception))
            self.assertFalse(ipc.partner._allow_injected_sm)

        # sm2 setter only sets _allow_injected_sm=True for non-PartnerServiceManager test fakes,
        # and installing a real bridge resets _allow_injected_sm=False even if Login fails.
        ipc.sm2 = pd.PartnerServiceManager()
        self.assertFalse(ipc.partner._allow_injected_sm)

        class _FakeInjectedSM(object):
            events = []

            def RemoteSvc(self, _name):
                return types.SimpleNamespace(
                    Login=lambda *_a: (_ for _ in ()).throw(RuntimeError("login denied"))
                )

        ipc.sm2 = _FakeInjectedSM()
        self.assertTrue(ipc.partner._allow_injected_sm)
        with mock.patch.object(
            ipc.partner,
            "_install_bridge",
            side_effect=lambda: (
                setattr(ipc.partner, "_allow_injected_sm", False),
                types.SimpleNamespace(connected=True, close=lambda: None),
            )[1],
        ):
            fail_ready = ipc.partner.ensure_ready(propagate_exceptions=False)
            self.assertFalse(fail_ready["ok"])
            self.assertFalse(ipc.partner._allow_injected_sm)

    def test_reconnect_and_close_advance_chat_cursor_and_clear_state_safely(self):
        sm1, _ = self._connect_client1()
        partner = self._make_partner()
        self.assertTrue(partner.ensure_ready()["ok"])

        chan = sm1.RemoteSvc("XmppChatMgr").CreatePlayerOwnedChannel("ReconnectRoom", None, "R")
        sm1.RemoteSvc("XmppChatMgr").AddCharacterToChannel(chan, 90000002, 1)

        # Emit pre-disconnect self-echo in sm.events
        self.assertTrue(partner.chat_send(chan, "before-disconnect")["ok"])
        pre_events_len = len(partner.sm.events)
        self.assertGreater(pre_events_len, 0)

        # Reconnect preserves sm.events via _ensure_sm(), so _chat_incoming_cursor MUST NOT rewind to 0
        self.assertTrue(partner.reconnect()["ok"])
        self.assertGreaterEqual(partner._chat_incoming_cursor, pre_events_len)
        stale_echo_res = partner.test_chat_with_partner(
            chan, "post-reconnect", expect_incoming=True, wait_timeout=0.05
        )
        self.assertFalse(stale_echo_res["ok"])
        self.assertIn("Expected incoming chat notification", stale_echo_res["error"])

        # Prefix channel names must not collide in _chat_notification_matches_channel
        self.assertFalse(pd._chat_notification_matches_channel("OnLSC", ("channel:room2", "hi"), "channel:room"))
        self.assertTrue(pd._chat_notification_matches_channel("OnLSC", ("channel:room@conf", "hi"), "channel:room"))

        # disconnect() must always clear bridge, authenticated, and connection state even if close() raises
        partner.sm.pending_trade_sessions[999] = {"bound_id": 999, "trade_id": 123}
        partner.bridge = types.SimpleNamespace(
            connected=True,
            close=lambda: (_ for _ in ()).throw(OSError("socket close fault")),
        )
        partner.authenticated = True
        disc_err = partner.disconnect()
        self.assertFalse(disc_err["ok"])
        self.assertIn("socket close fault", disc_err["error"])
        self.assertIsNone(partner.bridge)
        self.assertFalse(partner.authenticated)
        self.assertEqual(partner.sm.pending_trade_sessions, {})

        # close() also clears connection-bound trade state and advances _chat_incoming_cursor
        self.assertTrue(partner.reconnect()["ok"])
        partner.sm.pending_trade_sessions[998] = {"bound_id": 998, "trade_id": 124}
        pre_close_len = len(partner.sm.events)
        partner.close()
        self.assertIsNone(partner.bridge)
        self.assertFalse(partner.authenticated)
        self.assertEqual(partner.sm.pending_trade_sessions, {})
        self.assertGreaterEqual(partner._chat_incoming_cursor, pre_close_len)

    def test_timeout_nan_inf_bool_ids_and_non_integer_conservation_quantities_fail_closed(self):
        sm1, _ = self._connect_client1()
        partner = self._make_partner()
        self.assertTrue(partner.ensure_ready()["ok"])

        # 1. NaN / inf / -inf / negative / bool timeouts must fail immediately without hanging
        bad_timeouts = (float("nan"), float("inf"), float("-inf"), -0.5, True, False, "bad")
        for bad_t in bad_timeouts:
            with self.assertRaises((TypeError, ValueError)):
                partner.sm.wait_for_event(0, "OnTradeInitiate", timeout=bad_t)  # type: ignore[arg-type]
            with self.assertRaises((TypeError, ValueError)):
                partner._wait_for_notifications(0, ("OnTradeInitiate",), timeout=bad_t)  # type: ignore[arg-type]
            with self.assertRaises((TypeError, ValueError)):
                partner._poll_for_ball(None, 0, 100000001, wait_timeout=bad_t)  # type: ignore[arg-type]

        for bad_t in bad_timeouts:
            self.assertFalse(partner.move_to_grid(wait_timeout=bad_t)["ok"])  # type: ignore[arg-type]
            self.assertFalse(partner.check_ball_and_dock(100000001, wait_timeout=bad_t)["ok"])  # type: ignore[arg-type]
            self.assertFalse(partner.chat_send("solarsystemid2:30000142", "hi", wait_timeout=bad_t)["ok"])  # type: ignore[arg-type]
            self.assertFalse(partner.test_chat_with_partner("solarsystemid2:30000142", "hi", wait_timeout=bad_t)["ok"])  # type: ignore[arg-type]
            self.assertFalse(partner.fleet_accept_invite(fleet_id=1, wait_timeout=bad_t)["ok"])  # type: ignore[arg-type]
            self.assertFalse(partner.trade_accept(trade_id=1, wait_timeout=bad_t)["ok"])  # type: ignore[arg-type]
            self.assertFalse(partner.duel_respond(challenger_id=90000001, accept=False, wait_timeout=bad_t)["ok"])  # type: ignore[arg-type]

        # 2. bool / invalid numeric coercions on get_state, move_to_grid, fleet_*, capture_*, _resolve_station_id, _run_conserved_action
        self.assertFalse(partner.get_state(station_id=True)["ok"])  # type: ignore[arg-type]
        self.assertFalse(partner.move_to_grid(solar_system_id=True)["ok"])  # type: ignore[arg-type]
        self.assertFalse(partner.move_to_grid(target_item_id=True)["ok"])  # type: ignore[arg-type]
        self.assertFalse(partner.move_to_grid(target_ball_id=True)["ok"])  # type: ignore[arg-type]
        self.assertFalse(partner.move_to_grid(warp_range=True)["ok"])  # type: ignore[arg-type]
        self.assertFalse(partner.fleet_accept_invite(fleet_id=True)["ok"])  # type: ignore[arg-type]
        self.assertFalse(partner.fleet_reject_invite(fleet_id=True)["ok"])  # type: ignore[arg-type]
        with self.assertRaises(TypeError):
            pd.capture_party_inventory_and_wallet(partner.sm, station_id=True)  # type: ignore[arg-type]
        with self.assertRaises(TypeError):
            pd.capture_party_inventory_and_wallet(partner.sm, ship_id=True)  # type: ignore[arg-type]
        with self.assertRaises(TypeError):
            partner._resolve_station_id(True)  # type: ignore[arg-type]
        cons_bool_fee = partner._run_conserved_action(
            "test_fee",
            0,
            lambda: None,
            party_a_before={"isk": 100.0, "items_by_type": {}, "items_by_id": {}},
            party_a_after={"isk": 100.0, "items_by_type": {}, "items_by_id": {}},
            fees_isk=True,  # type: ignore[arg-type]
        )
        self.assertFalse(cons_bool_fee["ok"])

        # fleet_reject_invite verifies rep_fid == fid when explicit fid > 0
        with mock.patch.object(
            partner.sm,
            "RemoteSvc",
            return_value=types.SimpleNamespace(
                RejectInvite=lambda _arg: {"fleetID": 999, "rejected": True}
            ),
        ):
            rej_mismatch = partner.fleet_reject_invite(fleet_id=123)
            self.assertFalse(rej_mismatch["ok"])
            self.assertIn("expected=123", rej_mismatch["error"])

        # 3. Non-integer float / Decimal / bool quantities & type keys in verify_two_party_conservation fail closed
        valid = {"isk": 100.0, "items_by_type": {34: 1}, "items_by_id": {}}
        bad_maps = (
            {34: 1.9},
            {34: 34.7},
            {34: Decimal("1.9")},
            {34: True},
            {34.5: 1},
            {True: 1},
        )
        for bad_map in bad_maps:
            bad_snap = {"isk": 100.0, "items_by_type": bad_map, "items_by_id": {}}
            res = pd.verify_two_party_conservation(bad_snap, valid, valid, valid)
            self.assertFalse(res["ok"], msg="Expected fail for items_by_type=%r" % (bad_map,))
            self.assertFalse(res["items_conserved"])
            self.assertTrue(res["errors"])
            res_esc = pd.verify_two_party_conservation(
                valid, valid, valid, valid, escrowed_items_by_type=bad_map
            )
            self.assertFalse(res_esc["ok"], msg="Expected fail for escrowed=%r" % (bad_map,))


if __name__ == "__main__":
    unittest.main()
