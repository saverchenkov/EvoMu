#!/usr/bin/python3
# -*- coding: utf-8 -*-
"""Comprehensive unit and two-session loopback bridge tests for `partner_driver.py` and `run_journeys`."""

from __future__ import annotations

import importlib.machinery
import importlib.util
import json
import os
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
        self.sessions: Dict_or_Any = {}  # session_id -> session dict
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
                        other = tr["char_b"] if tr["char_a"] == cid else tr["char_a"]
                        self.emit_to_char(other, "OnTradeCancel", [{"$py": "Integer", "val": tr["trade_id"]}])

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

        if bound_id is not None and (session_id, bound_id) in self.bound_objects:
            _, tid = self.bound_objects[(session_id, bound_id)]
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
        self.addCleanup(lambda: os.system("rm -rf %s" % tmp))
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

        # Explicit --gm-partner writes [[admin_accounts]] instead of second [[player_accounts]]
        tmp_gm = tempfile.mkdtemp(prefix="evomu_1203_gm_")
        self.addCleanup(lambda: os.system("rm -rf %s" % tmp_gm))
        with mock.patch.object(rj, "find_server_binary", return_value="/fake/eve-server"), \
             mock.patch.object(rj, "spawn_eve_server", side_effect=RuntimeError("stop-after-cfg")):
            with self.assertRaises(RuntimeError):
                rj.main(["--out", tmp_gm, "--journeys", journeys_file, "--skip-real-client", "--gm-partner"])
        with open(os.path.join(tmp_gm, "evomu_harness.toml"), "r") as cf:
            gm_cfg_txt = cf.read()
        self.assertEqual(gm_cfg_txt.count("[[player_accounts]]"), 1)
        self.assertEqual(gm_cfg_txt.count("[[admin_accounts]]"), 1)
        self.assertIn('username = "partner_gm"', gm_cfg_txt)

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
        self.assertEqual(read_ok["header"]["senderID"], 90000001)

        # Verify run_journeys IpcCoordinator delegates to PartnerDriver & fails closed on hollow cases
        rj = _load_run_journeys()
        tmp = tempfile.mkdtemp(prefix="evomu_1203_ipc_")
        self.addCleanup(lambda: os.system("rm -rf %s" % tmp))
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


if __name__ == "__main__":
    unittest.main()
