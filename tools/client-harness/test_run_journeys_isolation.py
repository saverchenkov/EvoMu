#!/usr/bin/env python3
"""Unit tests for Issue #1201 Part A: journey isolation, log attribution, dynamic staging, and CLI flags."""

import builtins
import importlib.machinery
import importlib.util
import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import types
import unittest
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
REPO_ROOT = os.path.abspath(os.path.join(HERE, "..", ".."))
RUN_JOURNEYS_PATH = os.path.join(HERE, "run_journeys")
DRIVER_PATH = os.path.join(HERE, "evomu_inclient_driver.py")
JOURNEYS_JSON_PATH = os.path.join(
    REPO_ROOT,
    ".agents",
    "skills",
    "evomu-adversarial-review",
    "references",
    "parity",
    "client_journeys.json",
)

if HERE not in sys.path:
    sys.path.insert(0, HERE)


def _load_run_journeys():
    loader = importlib.machinery.SourceFileLoader("evomu_run_journeys", RUN_JOURNEYS_PATH)
    spec = importlib.util.spec_from_loader("evomu_run_journeys", loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


class _FakeSession:
    def __init__(self):
        self.userid = 1
        self.charid = 90000001
        self.shipid = 100001
        self.stationid = 60003760
        self.structureid = None
        self.solarsystemid = None
        self.solarsystemid2 = 30000142
        self.corpid = 1000167
        self.allianceid = None
        self.fleetid = None
        self.warfactionid = None
        self.mutating = 0
        self.changing = None
        self.nextSessionChange = None


class _FakeItem:
    def __init__(self, item_id, type_id, quantity=1, flag_id=4, singleton=1, location_id=60003760, category_id=None):
        self.itemID = item_id
        self.typeID = type_id
        self.quantity = quantity
        self.flagID = flag_id
        self.singleton = singleton
        self.locationID = location_id
        if category_id is not None:
            self.categoryID = category_id


class _FakeCharRow:
    def __init__(self, char_id, ship_id=100001):
        self.characterID = char_id
        self.shipID = ship_id


class _FakeServiceProxy:
    def __init__(self, name, state, handlers):
        self._name = name
        self._state = state
        self._handlers = handlers

    def __getattr__(self, method_name):
        key = "%s.%s" % (self._name, method_name)
        if key in self._handlers:
            return self._handlers[key]

        def _default_method(*args, **kwargs):
            return self._state.handle_rpc(self._name, method_name, *args, **kwargs)

        return _default_method


class _FakeBoundObject:
    def __init__(self, svc_name, obj_id, state):
        self._svc_name = svc_name
        self._obj_id = obj_id
        self._state = state

    def __getattr__(self, method_name):
        def _method(*args, **kwargs):
            return self._state.handle_bound(
                self._svc_name, self._obj_id, method_name, *args, **kwargs
            )

        return _method


class _FakeWorldState:
    def __init__(self, sess, fail_methods=None):
        self.sess = sess
        self.fail_methods = dict(fail_methods or {})
        self.next_id = 200000
        self.hangar = [
            _FakeItem(100001, 587, 1, 4, 1),
        ]
        self.destroyed_ships = []
        self.unanchored_structs = []
        self.resigned_corps = []
        self.fleet_leaves = 0
        self.board_history = []
        self.calls = []
        self.sim_now = 1000.0
        self.session_change_until = 0.0
        self.in_dock_range_station = sess.stationid
        self.structures = {}
        self.unassembled_ships = set()
        self.space_ships = set()
        self.slash_cmds = []
        self.fitted_items = []
        self.unfitted_items = []
        self.destroyed_fittings = []
        self.charge_item_ids = set()
        self.fail_on_subsystem_with_modules = False
        self.sticky_fitted_items = set()
        self.omit_list_category_id = False
        self.locked_targets = set()
        self.cleared_targets = []
        self.fw_resignations = []
        self.balance = 1000000000.0

    def _is_charge(self, it):
        return (
            int(getattr(it, "categoryID", 0) or 0) == 8
            or int(getattr(it, "itemID", 0)) in self.charge_item_ids
        )

    def _alloc(self):
        self.next_id += 1
        return self.next_id

    def handle_bound(self, svc_name, obj_id, method_name, *args, **kwargs):
        self.calls.append((svc_name + ".bound", method_name, obj_id))
        full = "%s.%s" % (svc_name, method_name)
        if full in self.fail_methods:
            raise self.fail_methods[full]
        if svc_name == "dogmaIM" and method_name == "Activate":
            if len(args) >= 2 and args[1] == "mining":
                ore_iid = self._alloc()
                self.fitted_items.append(_FakeItem(ore_iid, 1228, 200, flag_id=134, singleton=0, location_id=int(obj_id)))
                return {"ok": True}
            return {"probeIDs": [70001, 70002]}
        if svc_name == "dogmaIM" and method_name == "DestroyFitting":
            item_id = int(args[0]) if args else 0
            self.fitted_items = [
                it for it in self.fitted_items if int(getattr(it, "itemID", 0)) != item_id
            ]
            self.destroyed_fittings.append(item_id)
            return True
        if svc_name == "dogmaIM" and method_name == "GetShipAttributes":
            return {"maxVelocity": 350.0}
        if svc_name == "invbroker" and method_name == "Add":
            item_id = int(args[0]) if args else 0
            target_loc_arg = int(args[1]) if len(args) > 1 and args[1] is not None else None
            flag = kwargs.get("flag")
            if int(obj_id) in (60003760, 60015169) and (flag == 4 or flag is None) and item_id:
                if item_id in self.sticky_fitted_items:
                    return True
                found_idx = next(
                    (idx for idx, it in enumerate(self.fitted_items) if int(getattr(it, "itemID", 0)) == item_id),
                    None,
                )
                if found_idx is not None:
                    src = self.fitted_items[found_idx]
                    old_loc = int(getattr(src, "locationID", obj_id))
                    old_flag = int(getattr(src, "flagID", 4))
                    if self.fail_on_subsystem_with_modules and 125 <= old_flag <= 132:
                        has_mod = any(
                            11 <= int(getattr(o, "flagID", 0)) <= 34
                            and not self._is_charge(o)
                            and int(getattr(o, "locationID", 0)) == old_loc
                            for o in self.fitted_items
                        )
                        if has_mod:
                            raise RuntimeError("SubsystemHasFittedModules")
                    self.fitted_items.pop(found_idx)
                    src.flagID = 4
                    src.locationID = int(obj_id)
                    self.hangar.append(src)
                    self.unfitted_items.append(item_id)
                    if 11 <= old_flag <= 34 and not self._is_charge(src):
                        kept = []
                        for other in self.fitted_items:
                            if (
                                int(getattr(other, "locationID", 0)) == old_loc
                                and int(getattr(other, "flagID", 0)) == old_flag
                                and self._is_charge(other)
                            ):
                                other.flagID = 4
                                other.locationID = int(obj_id)
                                self.hangar.append(other)
                                self.unfitted_items.append(int(other.itemID))
                            else:
                                kept.append(other)
                        self.fitted_items = kept
                    return True
                # Model resolve_inv_target_location fallback (inventory_bound.rs:2205-2211)
                # when item is already at bound station obj_id and args[1] != obj_id.
                if target_loc_arg is not None and target_loc_arg != int(obj_id):
                    hangar_idx = next(
                        (
                            idx
                            for idx, it in enumerate(self.hangar)
                            if int(getattr(it, "itemID", 0)) == item_id
                            and int(getattr(it, "locationID", 0)) == int(obj_id)
                        ),
                        None,
                    )
                    if hangar_idx is not None:
                        moved = self.hangar.pop(hangar_idx)
                        moved.locationID = target_loc_arg
                        moved.flagID = int(flag)
                        self.fitted_items.append(moved)
            return True
        if svc_name == "beyonce" and method_name in ("CmdWarpToStuff",):
            return True
        if svc_name == "reprocessingSvc" and method_name == "GetQuotes":
            return {"quotes": []}
        if svc_name == "reprocessingSvc" and method_name == "Reprocess":
            self.hangar.append(_FakeItem(self._alloc(), 34, 415, flag_id=4, singleton=0, location_id=60003760))
            return {"yield": 100}
        if svc_name == "agentMgr" and method_name == "DoAction":
            return {"ok": True}
        if svc_name == "fleetObjectHandler" and method_name == "GetMotd":
            return "Fleet Operations"
        return {}

    def handle_rpc(self, svc_name, method_name, *args, **kwargs):
        full = "%s.%s" % (svc_name, method_name)
        self.calls.append((svc_name, method_name, args))
        if full in self.fail_methods:
            raise self.fail_methods[full]

        if method_name == "ClearSessionTimer":
            self.session_change_until = self.sim_now
            self.sess.nextSessionChange = None
            return True

        if method_name == "MachoBindObject":
            obj_id = args[0]
            call = args[1] if len(args) > 1 else None
            if svc_name == "invbroker" and isinstance(call, tuple) and call[0] == "List":
                if int(obj_id) in (60003760, 60015169):
                    return (None, list(self.hangar))
                rows = [it for it in self.fitted_items if int(getattr(it, "locationID", obj_id)) == int(obj_id)]
                if self.omit_list_category_id:
                    rows = [
                        _FakeItem(
                            it.itemID,
                            it.typeID,
                            it.quantity,
                            it.flagID,
                            it.singleton,
                            it.locationID,
                        )
                        for it in rows
                    ]
                return (None, rows)
            if svc_name == "dogmaIM" and isinstance(call, tuple) and call[0] == "GetShipAttributes":
                return (None, {"maxVelocity": 350.0})
            return (_FakeBoundObject(svc_name, obj_id, self), [])

        if svc_name == "charUnboundMgr":
            if method_name == "GetCharactersToSelect":
                return [_FakeCharRow(90000001, 100001), _FakeCharRow(90000002, 100002)]
            if method_name == "ValidateNameEx":
                return True
            if method_name == "CreateCharacterWithDoll":
                return self._alloc()
            if method_name == "SelectCharacterID":
                self.sess.charid = int(args[0])
                return {"characterID": int(args[0])}

        if svc_name == "machoNet" and method_name == "GetTime":
            return 133000000000000000

        if svc_name == "slash" and method_name == "SlashCmd":
            cmd = str(args[0])
            self.slash_cmds.append(cmd)
            parts = cmd.split()
            if parts[0] == "/giveisk":
                amt = float(parts[1]) if len(parts) > 1 else 0.0
                self.balance += amt
                return {"ok": True, "balance": self.balance}
            if parts[0] == "/createitem":
                tid = int(parts[1])
                qty = int(parts[2]) if len(parts) > 2 else 1
                nid = self._alloc()
                self.hangar.append(_FakeItem(nid, tid, qty, 4, 0))
                return {"itemID": nid, "typeID": tid}
            if parts[0] == "/spawnnpc":
                return {"npcID": self._alloc()}
            if parts[0] == "/spawn":
                sid = self._alloc()
                self.space_ships.add(sid)
                return {"spawnedID": sid}
            if parts[0] == "/fit":
                return {"itemID": self._alloc()}
            if parts[0] == "/load":
                return {"itemID": self._alloc()}
            if parts[0] == "/tr":
                dest = int(parts[1])
                self.sess.stationid = None
                self.sess.structureid = None
                if 60000000 <= dest < 61000000:
                    self.sess.solarsystemid = 30000142
                    self.sess.solarsystemid2 = 30000142
                    self.in_dock_range_station = dest
                else:
                    self.sess.solarsystemid = dest
                    self.sess.solarsystemid2 = dest
                    self.in_dock_range_station = None
                return {"solarSystemID": self.sess.solarsystemid}
            if parts[0] == "/structure" and len(parts) >= 4 and parts[1] == "state":
                st_id = int(parts[2])
                state_id = int(parts[3])
                state_map = {
                    1: "Unanchored",
                    101: "Anchoring",
                    110: "ShieldVulnerable",
                    111: "ShieldReinforced",
                    115: "Unanchoring",
                }
                if st_id in self.structures:
                    self.structures[st_id]["state"] = state_map.get(state_id, "ShieldVulnerable")
                return {"ok": True}
            if parts[0] == "/upwelltimer":
                targets = [int(parts[1])] if len(parts) > 1 else list(self.structures.keys())
                for st_id in targets:
                    st = self.structures.get(st_id)
                    if not st:
                        continue
                    if st["state"] == "Unanchoring":
                        self.structures.pop(st_id, None)
                    elif st["state"] == "Anchoring":
                        st["state"] = "ShieldVulnerable"
                return {"ok": True}
            if parts[0] == "/sessiontimer":
                self.session_change_until = self.sim_now
                self.sess.nextSessionChange = None
                return {"ok": True}
            return {"ok": True}

        if svc_name == "ship":
            if method_name == "Undock":
                prev_st = self.sess.stationid
                self.sess.stationid = None
                self.sess.solarsystemid = self.sess.solarsystemid2
                self.in_dock_range_station = prev_st or 60003760
                return True
            if method_name == "AssembleShip":
                raw = args[0] if args else []
                ids = raw if isinstance(raw, (list, tuple, set)) else [raw]
                for x in ids:
                    self.unassembled_ships.discard(int(x))
                return True
            if method_name == "Board":
                sid = int(args[0])
                if self.sess.stationid is None and sid not in self.space_ships:
                    raise RuntimeError("MustBeDocked")
                if self.sim_now < self.session_change_until:
                    raise RuntimeError("SessionChangeInProgress")
                if sid in self.unassembled_ships:
                    raise RuntimeError("ShipNotAssembled")
                self.sess.shipid = sid
                self.board_history.append(sid)
                return True
            if method_name == "SelfDestruct":
                self.destroyed_ships.append(self.sess.shipid)
                pod_id = self._alloc()
                self.sess.shipid = pod_id
                return True
            return True

        if svc_name == "stationSvc" and method_name == "Dock":
            sid = int(args[0])
            if self.sess.stationid != sid and self.in_dock_range_station != sid:
                raise RuntimeError("DockOutOfRange")
            self.sess.stationid = sid
            self.sess.structureid = None
            self.sess.solarsystemid = None
            self.in_dock_range_station = sid
            return True

        if svc_name == "beyonce" and method_name == "CmdStargateJump":
            gate_to_sys = {
                50001249: 30000144,
                50002184: 30000139,
                50000547: 30000141,
                50001004: 30000139,
                50000549: 30000144,
                50002185: 30000142,
            }
            dest = gate_to_sys.get(int(args[0]), 30000142)
            self.sess.solarsystemid = dest
            self.sess.solarsystemid2 = dest
            self.in_dock_range_station = None
            return True

        if svc_name == "corpRegistry":
            if method_name == "AddCorporation":
                cid = 98000000 + (self._alloc() % 1000)
                self.sess.corpid = cid
                self.session_change_until = self.sim_now + 10.0
                return {"corporationID": cid}
            if method_name == "CreateAlliance":
                aid = 99000000 + (self._alloc() % 1000)
                self.sess.allianceid = aid
                self.session_change_until = self.sim_now + 10.0
                return {"allianceID": aid}
            if method_name == "ResignFromCorp":
                if self.sim_now < self.session_change_until:
                    raise RuntimeError("SessionChangeInProgress")
                if self.sess.stationid is None:
                    raise RuntimeError("MustBeDocked")
                active = [
                    sid
                    for sid, st in self.structures.items()
                    if st["ownerCorpID"] == self.sess.corpid and st["state"] != "Destroyed"
                ]
                if active:
                    raise RuntimeError("ActiveStructuresPreventClosure")
                self.resigned_corps.append(self.sess.corpid)
                self.sess.corpid = 1000167
                self.sess.allianceid = None
                return True
            if method_name == "GetCorporation":
                return {"corporationName": "State War Academy"}

        if svc_name == "fleetMgr":
            if method_name == "CreateFleet":
                fid = self._alloc()
                self.sess.fleetid = fid
                return fid
            if method_name == "LeaveFleet":
                self.fleet_leaves += 1
                self.sess.fleetid = None
                return True

        if svc_name == "structureDirectory":
            if method_name == "GetMyCorporationStructures":
                return {
                    sid: dict(st)
                    for sid, st in self.structures.items()
                    if st["ownerCorpID"] == self.sess.corpid and st["state"] != "Destroyed"
                }

        if svc_name == "structureDeployment":
            if method_name == "Anchor":
                st_id = int(args[0])
                self.structures[st_id] = {
                    "structureID": st_id,
                    "corporationID": self.sess.corpid,
                    "ownerCorpID": self.sess.corpid,
                    "state": "Anchoring",
                }
                return {"structureID": st_id}
            if method_name == "Unanchor":
                st_id = int(args[0])
                st = self.structures.get(st_id)
                if st is not None:
                    if st["state"] not in ("ShieldVulnerable", "Anchored"):
                        raise RuntimeError("WrongStructureState: %s" % st["state"])
                    st["state"] = "Unanchoring"
                self.unanchored_structs.append(st_id)
                return True

        if svc_name == "structureDocking":
            if method_name == "Dock":
                self.sess.structureid = int(args[0])
                self.sess.solarsystemid = None
                self.in_dock_range_station = None
                return True
            if method_name == "Undock":
                self.sess.structureid = None
                self.sess.solarsystemid = self.sess.solarsystemid2
                return True

        if svc_name == "abyssalMgr":
            if method_name == "AbyssalEntranceDeployment":
                return {"traceBallID": 1895000100}
            if method_name == "AbyssalEntranceGateActivation":
                self.sess.solarsystemid = 32000001
                self.sess.solarsystemid2 = 32000001
                self.in_dock_range_station = None
                return {"pocketID": 1, "solarSystemID": 32000001, "npcBallIDs": []}
            if method_name == "AbyssalGateActivation":
                return {"npcBallIDs": []}
            if method_name == "AbyssalEndGateActivation":
                self.sess.solarsystemid = 30000142
                self.sess.solarsystemid2 = 30000142
                self.in_dock_range_station = None
                return True
            return True

        if svc_name == "facWarMgr" and method_name == "JoinFactionAsCharacter":
            self.sess.warfactionid = int(args[0])
            return True

        if svc_name == "fwCharacterEnlistmentMgr":
            if method_name == "GetMyEnlistment":
                return (self.sess.warfactionid, self.sess.warfactionid, None)
            if method_name == "RemoveMyDirectEnlistment":
                if not self.sess.stationid:
                    raise RuntimeError("Direct FW resignation requires being docked")
                self.fw_resignations.append(self.sess.warfactionid)
                self.sess.warfactionid = None
                return True

        if svc_name == "dogmaIM":
            if method_name == "AddTarget":
                if args:
                    self.locked_targets.add(int(args[0]))
                return True
            if method_name == "ClearTargets":
                self.cleared_targets.append(sorted(self.locked_targets))
                self.locked_targets.clear()
                return True

        if svc_name == "randomJumpMgr" and method_name == "ActivateRandomJumpFilament":
            self.sess.solarsystemid = 30002000
            self.sess.solarsystemid2 = 30002000
            self.in_dock_range_station = None
            return {"solarSystemID": 30002000}

        if svc_name == "charMgr" and method_name == "GetRecentShipKillsAndLosses":
            return [{"killID": 1}]

        if svc_name == "storeManager":
            if method_name == "get_offers":
                return [{"offerID": 10, "price": 100, "products": [{"typeID": 170}]}]
            if method_name == "can_purchase_offer":
                return True
            if method_name == "buy_offer":
                return {"deliveredItemID": 55501, "plexRemaining": 50000}

        if svc_name == "FastCheckoutService":
            if method_name == "GetOffersForUser":
                return {"offers": [{"offerId": 1, "price": 0.0}]}
            if method_name == "BuyOffer":
                return {"status": "COMPLETED", "newPlexBalance": 50100}

        if svc_name == "shipCosmeticsMgr" and method_name == "GetLicencedSkins":
            return [170]

        if svc_name == "marketProxy":
            if method_name == "GetMarketGroups":
                return [1, 2]
            if method_name == "PlaceMultiSellOrder":
                return [{"orderID": 8801}]
            if method_name == "GetCharOrders":
                return [{"orderID": 8801, "typeID": 19658, "bid": False}]
            if method_name == "CharGetTransactions":
                return [{"typeID": 19658, "quantity": 5}]
            if method_name == "GetOldPriceHistory":
                return [{"price": 50.0}]

        if svc_name == "contractProxy" and method_name == "CreateContract":
            return {"contractID": self._alloc()}

        if svc_name == "accessGroupBookmarkMgr" and method_name == "BookmarkStaticLocation":
            return [90001]

        if svc_name == "account" and method_name == "GetCashBalance":
            return self.balance

        if svc_name == "facilityManager" and method_name == "GetFacilities":
            return [{"facilityID": 60003760}]

        if svc_name == "skillMgr2" and method_name == "GetSkills":
            return {3300: {"skillLevel": 5}}

        if svc_name == "mailMgr" and method_name == "GetLabels":
            return {1: "Inbox"}

        if svc_name == "notificationMgr" and method_name == "GetUnprocessed":
            return []

        if svc_name == "calendarMgr" and method_name == "GetEventList":
            return []

        if svc_name == "agentMgr":
            if method_name == "GetAgents":
                return [{"agentID": 3020034, "level": 1, "solarSystemID": 30000142, "stationID": 60003760}]
            if method_name == "GetMyJournalDetails":
                return ([], [])

        if svc_name == "scanSvc" and method_name == "ConeScan":
            return [{"id": 1}]
        if svc_name == "scanMgr" and method_name == "RequestScans":
            return [{"id": "DAT-30000142"}]
        if svc_name == "fwWarzoneSolarsystem" and method_name == "GetAllWarzones":
            return [10]

        return {"ok": True}


class _FakeViewState:
    def __init__(self, sess):
        self.sess = sess
        self.isOpeningView = None

    def GetCurrentViewInfo(self):
        return types.SimpleNamespace(
            name="hangar" if self.sess.stationid else "inflight"
        )

    def IsViewActive(self, name):
        if name in ("hangar", "station"):
            return bool(self.sess.stationid)
        return not bool(self.sess.stationid)

    def ChangePrimaryView(self, name):
        return None


class _FakeBallpark:
    def __init__(self, sess):
        self._sess = sess
        self.balls = {999999: True, 999998: True}
        self.validState = True

    @property
    def solarsystemID(self):
        return self._sess.solarsystemid2

    def GetInvItem(self, bid):
        if int(bid) == 999998:
            return types.SimpleNamespace(categoryID=2, groupID=538, typeID=21740)
        return types.SimpleNamespace(categoryID=25, groupID=9, typeID=1228)

    def GetBall(self, bid):
        return types.SimpleNamespace(mode=0)


class _FakeSM:
    def __init__(self, state):
        self._state = state
        bp = _FakeBallpark(state.sess)
        self.services = {
            "loading": types.SimpleNamespace(IsLoading=lambda: False),
            "space": types.SimpleNamespace(lazyLoadQueueCount=0),
            "viewState": _FakeViewState(state.sess),
            "sceneManager": types.SimpleNamespace(
                GetActiveScene=lambda: types.SimpleNamespace(name="scene")
            ),
            "godma": types.SimpleNamespace(state=4),
            "michelle": types.SimpleNamespace(
                _Michelle__bp=bp,
                bpReady=True,
                GetBallpark=lambda: bp,
                GetRemotePark=lambda: None,
            ),
            "fleet": types.SimpleNamespace(
                fleet=None,
                GetMyShipTypeID=lambda: 587,
                InitFleet=lambda: None,
            ),
            "invCache": types.SimpleNamespace(
                GetInventoryFromId=lambda sid: types.SimpleNamespace(Add=lambda *a, **kw: None)
            ),
            "publicGatewaySvc": types.SimpleNamespace(
                is_available=lambda: True,
                publicGateway=types.SimpleNamespace(
                    set_authenticated_user_id=lambda uid: None,
                    set_active_character_id=lambda cid: None,
                    get_request_broker_details=lambda: {"connected": True},
                ),
            ),
            "sessionMgr": types.SimpleNamespace(
                PerformSessionChange=lambda _reason, fn, *args: fn(*args)
            ),
            "target": types.SimpleNamespace(
                GetTargets=lambda: list(state.locked_targets),
                ClearTargets=lambda: state.locked_targets.clear(),
            ),
        }

    def IsServiceRunning(self, name):
        return True

    def GetService(self, name):
        return self.services.get(name, types.SimpleNamespace())

    def RemoteSvc(self, name):
        return _FakeServiceProxy(name, self._state, {})


class _FakeIPC:
    def __init__(self, state=None):
        self.messages = []
        self.state = state

    def request(self, payload):
        self.messages.append(payload)
        cmd = payload.get("cmd")
        if cmd == "ensure_client2_ready":
            return {"ok": True, "char2_id": 90000002}
        if cmd == "advance_clock":
            if self.state is not None:
                self.state.sim_now += float(payload.get("secs", 0))
                if self.state.sim_now >= self.state.session_change_until:
                    self.state.sess.nextSessionChange = None
            return {"ok": True, "time": True, "via": "gm_bridge"}
        if cmd == "clear_session_timer":
            if self.state is not None:
                self.state.handle_rpc("timeControl", "ClearSessionTimer")
            return {"ok": True, "via": "gm_bridge"}
        if cmd == "c2_check_ball_and_dock":
            return {"ok": True, "saw_ship": True, "updates": 2}
        if cmd == "slash_cmd":
            if self.state is not None:
                res = self.state.handle_rpc("slash", "SlashCmd", str(payload.get("command") or ""))
                return {"ok": True, "handled": True, "via": "gm_bridge", "result": res}
            return {"ok": True, "handled": True}
        return {"ok": True}

    def notify(self, payload):
        self.messages.append(payload)
        return {"ok": True}


class RunJourneysIsolationTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="evomu_1201_test_")
        self.addCleanup(lambda: shutil.rmtree(self.tmp, ignore_errors=True))

    def test_zero_v24_01_and_all_journey_ids_present_in_driver(self):
        with open(DRIVER_PATH, "r", encoding="utf-8") as df:
            driver_src = df.read()
        self.assertEqual(driver_src.count("V24.01"), 0)

        with open(JOURNEYS_JSON_PATH, "r", encoding="utf-8") as jf:
            journeys = json.load(jf)["journeys"]
        for j in journeys:
            self.assertIn('"%s"' % j["id"], driver_src)

    def test_driver_continues_when_journey_2_raises_and_isolates_state(self):
        import evomu_inclient_driver as drv
        import evomu_inclient_helpers as hlp

        sess = _FakeSession()
        state = _FakeWorldState(
            sess,
            fail_methods={
                "charUnboundMgr.CreateCharacterWithDoll": RuntimeError("boom in journey 2")
            },
        )
        sm = _FakeSM(state)
        ipc = _FakeIPC(state)

        # Keep test fast and deterministic by avoiding real HTTP/sleep delays.
        mock_http_resp = mock.MagicMock()
        mock_http_resp.getcode.return_value = 200
        mock_http_resp.read.return_value = b'{"players": 1}'

        with (
            mock.patch.object(drv.__builtin__, "sm", sm, create=True),
            mock.patch.object(drv.__builtin__, "session", sess, create=True),
            mock.patch.object(hlp.__builtin__, "sm", sm, create=True),
            mock.patch.object(hlp.__builtin__, "session", sess, create=True),
            mock.patch.object(hlp, "_sleep_ms", return_value=None),
            mock.patch.object(hlp, "_sleep_sim_ms", return_value=None),
            mock.patch.object(hlp, "_wait_warp_fx_settled", return_value=None),
            mock.patch.object(drv, "_warp_full", return_value={"warp": True}),
            mock.patch.object(drv, "_warp_animated", return_value={"warp": True}),
            mock.patch.object(drv._urllib, "urlopen", return_value=mock_http_resp),
        ):
            out_dir = os.path.join(self.tmp, "driver_out")
            outcomes = drv._execute_all_journeys(
                {
                    "out_dir": out_dir,
                    "user": "demo",
                    "password": "demo-secret",
                    "char_id": 90000001,
                    "esi_port": 26004,
                    "silent": True,
                },
                ipc,
            )

        # Journey 2 failed with traceback; journeys 3..N still executed.
        self.assertIn("create_character", outcomes)
        self.assertFalse(outcomes["create_character"]["passed"])
        self.assertIn("RuntimeError: boom in journey 2", outcomes["create_character"]["traceback"])

        expected_order = [jid for jid, _ in drv._JOURNEY_HANDLERS]
        for jid in expected_order[2:]:
            self.assertIn(jid, outcomes, msg="Journey %s was skipped after failure" % jid)
            self.assertIsInstance(outcomes[jid]["rpcs_sent"], list)
            self.assertNotIn("Real V24.01", outcomes[jid]["evidence"])
            self.assertNotIn("eliminated rat", outcomes[jid]["evidence"])

        # Persisted JSON matches and preserves all outcomes
        outcomes_file = os.path.join(out_dir, "real_client_outcomes.json")
        self.assertTrue(os.path.exists(outcomes_file))
        with open(outcomes_file, "r", encoding="utf-8") as of:
            persisted = json.load(of)
        self.assertEqual(set(persisted.keys()), set(expected_order))

        # Baseline isolation guarantees:
        # 1. ship_loss did not destroy primary ship 100001 and returned to 100001
        self.assertNotIn(100001, state.destroyed_ships)
        self.assertEqual(sess.shipid, 100001)
        # 2. corporation / structures resigned back to baseline NPC corp 1000167
        self.assertEqual(sess.corpid, 1000167)
        self.assertGreaterEqual(len(state.resigned_corps), 1)
        # 3. structures unanchored deployed citadel
        self.assertGreaterEqual(len(state.unanchored_structs), 1)
        # 4. wormholes_filaments & fleet cleaned up fleet state
        self.assertIsNone(sess.fleetid)
        self.assertGreaterEqual(state.fleet_leaves, 2)
        # 5. journey start/end markers sent over IPC for every journey
        started_ids = [m["id"] for m in ipc.messages if m.get("cmd") == "journey_start"]
        ended_ids = [m["id"] for m in ipc.messages if m.get("cmd") == "journey_end"]
        self.assertEqual(started_ids, expected_order)
        self.assertEqual(ended_ids, expected_order)

    def test_single_client_only_filter_never_requests_client2(self):
        import evomu_inclient_driver as drv
        import evomu_inclient_helpers as hlp

        sess = _FakeSession()
        state = _FakeWorldState(sess)
        sm = _FakeSM(state)
        ipc = _FakeIPC(state)

        with (
            mock.patch.object(drv.__builtin__, "sm", sm, create=True),
            mock.patch.object(drv.__builtin__, "session", sess, create=True),
            mock.patch.object(hlp.__builtin__, "sm", sm, create=True),
            mock.patch.object(hlp.__builtin__, "session", sess, create=True),
            mock.patch.object(hlp, "_sleep_ms", return_value=None),
            mock.patch.object(hlp, "_sleep_sim_ms", return_value=None),
        ):
            outcomes = drv._execute_all_journeys(
                {
                    "out_dir": os.path.join(self.tmp, "only_out"),
                    "only_journeys": ["launch_login", "station_ui"],
                    "silent": True,
                },
                ipc,
            )

        self.assertEqual(list(outcomes.keys()), ["launch_login", "station_ui"])
        self.assertTrue(all(v["passed"] for v in outcomes.values()))
        cmds = [m.get("cmd") for m in ipc.messages]
        self.assertNotIn("ensure_client2_ready", cmds)

    def test_synthetic_log_attribution_and_exit_code_gate(self):
        rj = _load_run_journeys()
        journeys = [
            {"id": "launch_login", "title": "Launch"},
            {"id": "create_character", "title": "Create"},
            {"id": "station_ui", "title": "Station"},
            {"id": "fit_ship", "title": "Fit"},
            {"id": "undock_navigate", "title": "Undock"},
            {"id": "local_chat", "title": "Chat"},
        ]

        client_log = os.path.join(self.tmp, "real_client_1.log")
        server_log = os.path.join(self.tmp, "server.log")
        with open(client_log, "w", encoding="utf-8") as cf:
            for j in journeys:
                jid = j["id"]
                cf.write("[EVOMU_JOURNEY_START] id=%s\n" % jid)
                cf.write("[client-1] running %s\n" % jid)
                if jid == "undock_navigate":
                    cf.write("EXCEPTION inside synthetic journey 5 nav failure\n")
                cf.write("[EVOMU_JOURNEY_END] id=%s passed=True\n" % jid)

        with open(server_log, "w", encoding="utf-8") as sf:
            for j in journeys:
                jid = j["id"]
                sf.write("[harness] [EVOMU_JOURNEY_START] id=%s\n" % jid)
                sf.write("[server] INFO dispatch %s\n" % jid)
                sf.write("[harness] [EVOMU_JOURNEY_END] id=%s\n" % jid)

        real_outcomes = {
            j["id"]: {
                "passed": True,
                "real_client_verified": True,
                "bridge_verified": True,
                "rpcs_sent": [{"service": "machoNet", "method": "GetTime", "status": "ok"}],
                "metrics": {"ok": True},
                "evidence": "rpcs=1",
            }
            for j in journeys
        }

        result, exit_code = rj.finalize_journey_run(
            out_dir=self.tmp,
            journey_list=journeys,
            server_log_path=server_log,
            client_logs=[client_log],
            client_app_path=self.tmp,
            build_info={"build": "1234567", "version": "24.09"},
            concurrent_clients_tested=1,
            should_launch_real_client=True,
            real_outcomes=real_outcomes,
            bridge_outcomes={},
        )

        self.assertEqual(exit_code, 2)
        self.assertEqual(len(result["log_errors"]), 1)
        self.assertIn("EXCEPTION inside synthetic journey 5", result["log_errors"][0])

        # Only journey 5 (`undock_navigate`) fails due to its attributed error line.
        for j in journeys:
            jid = j["id"]
            entry = result["journeys"][jid]
            if jid == "undock_navigate":
                self.assertFalse(entry["passed"])
                self.assertEqual(len(entry["log_errors"]), 1)
                self.assertIn("EXCEPTION inside synthetic journey 5", entry["log_errors"][0])
            else:
                self.assertTrue(entry["passed"], msg="%s should remain passed" % jid)
                self.assertEqual(entry["log_errors"], [])
            self.assertTrue(entry["client_log_excerpt"])
            self.assertTrue(entry["server_log_excerpt"])

    def test_dynamic_client_build_staging_and_result_json(self):
        rj = _load_run_journeys()
        fake_build = os.path.join(self.tmp, "build")
        os.makedirs(os.path.join(fake_build, "bin64"), exist_ok=True)
        with open(os.path.join(fake_build, "start.ini"), "w", encoding="utf-8") as sf:
            sf.write("[main]\nversion = 24.09\nbuild = 1234567\ncodename = V24.09\n")
        with open(os.path.join(fake_build, "bin64", "exefile"), "w", encoding="utf-8") as ef:
            ef.write("#!/bin/sh\nexit 0\n")

        stage_root = os.path.join(self.tmp, "cache")
        stage_dir, _ = rj.stage_real_client(fake_build, stage_root=stage_root)
        self.assertTrue(stage_dir.endswith("client_build_1234567"))
        self.assertTrue(os.path.exists(os.path.join(stage_dir, "common.ini")))
        self.assertTrue(os.path.exists(os.path.join(stage_dir, "tools", "startup", "evomu.py")))

        out_dir = os.path.join(self.tmp, "cli_out")
        # Use an unbound ephemeral port (> 1) rather than hardcoding 65432,
        # which can be bound locally by host IDE/daemon processes and stall the probe.
        closed_port = str(rj.find_free_port())
        res = subprocess.run(
            [
                sys.executable,
                RUN_JOURNEYS_PATH,
                "--out",
                out_dir,
                "--journeys",
                JOURNEYS_JSON_PATH,
                "--bridge-port",
                closed_port,
                "--client-app",
                fake_build,
                "--skip-real-client",
                "--only",
                "launch_login,station_ui",
            ],
            capture_output=True,
            text=True,
            timeout=15,
        )
        self.assertEqual(res.returncode, 1)
        with open(os.path.join(out_dir, "result.json"), "r", encoding="utf-8") as rf:
            res_json = json.load(rf)
        self.assertEqual(res_json["client_build"], "1234567")
        self.assertEqual(res_json["client_version"], "24.09")
        self.assertEqual(list(res_json["journeys"].keys()), ["launch_login", "station_ui"])
        self.assertEqual(res_json["concurrent_clients_tested"], 0)

    def test_concurrent_clients_tested_and_silent_opt_in(self):
        rj = _load_run_journeys()
        log2_path = os.path.join(self.tmp, "c2.log")
        srv_log_path = os.path.join(self.tmp, "server.log")
        outcomes_dict = {}
        ipc = rj.IpcCoordinator("127.0.0.1", 1, log2_path, outcomes_dict, server_log_path=srv_log_path)
        try:
            self.assertEqual(ipc._handle_cmd({"cmd": "client1_authenticated"}), {"ok": True})
            self.assertEqual(ipc._handle_cmd({"cmd": "journey_start", "id": "station_ui"}), {"ok": True})
            adv_res = ipc._handle_cmd({"cmd": "advance_clock", "secs": 12})
            self.assertFalse(adv_res.get("ok"))
            self.assertEqual(adv_res.get("via"), "gm_bridge")
            self.assertEqual(ipc._handle_cmd({"cmd": "journey_end", "id": "station_ui", "passed": True}), {"ok": True})
            self.assertTrue(ipc.c1_authenticated)
            self.assertFalse(ipc.c2_authenticated)
            c1_count = (1 if ipc.c1_authenticated else 0) + (1 if ipc.c2_authenticated else 0)
            self.assertEqual(c1_count, 1)
        finally:
            ipc.close()

        # Verify /silent is opt-in rather than unconditional in launch_real_client
        fake_build = os.path.join(self.tmp, "build_launch")
        os.makedirs(os.path.join(fake_build, "bin64"), exist_ok=True)
        with open(os.path.join(fake_build, "start.ini"), "w", encoding="utf-8") as sf:
            sf.write("[main]\nversion = 24.02\nbuild = 3698585\n")
        with open(os.path.join(fake_build, "bin64", "exefile"), "w", encoding="utf-8") as ef:
            ef.write("#!/bin/sh\nexit 0\n")

        stage_root_launch = os.path.join(self.tmp, "cache_launch")
        rj.stage_real_client(fake_build, stage_root=stage_root_launch)

        captured_cmds = []

        def _fake_popen(cmd, **kwargs):
            captured_cmds.append(list(cmd))
            proc = mock.MagicMock()
            proc.pid = 4242
            return proc

        with (
            mock.patch.object(rj, "_pids_matching", return_value=set()),
            mock.patch.object(rj.subprocess, "Popen", side_effect=_fake_popen),
        ):
            rj.launch_real_client(
                fake_build,
                "127.0.0.1",
                26000,
                "demo:demo-secret",
                os.path.join(self.tmp, "rl1.log"),
                silent=False,
                stage_root=stage_root_launch,
            )
            rj.launch_real_client(
                fake_build,
                "127.0.0.1",
                26000,
                "demo:demo-secret",
                os.path.join(self.tmp, "rl2.log"),
                silent=True,
                stage_root=stage_root_launch,
            )

        self.assertNotIn("/silent", captured_cmds[0])
        self.assertIn("/silent", captured_cmds[1])
        rj._SPAWNED.clear()

    def test_server_log_append_preserves_interleaved_subprocess_markers(self):
        rj = _load_run_journeys()
        server_log = os.path.join(self.tmp, "server.log")
        with open(server_log, "w", encoding="utf-8") as stale_f:
            stale_f.write("STALE_RUN_LINE\n")

        # Mirror run_journeys' truncate-then-append pattern around Popen
        with open(server_log, "w", encoding="utf-8"):
            pass
        child_script = (
            "import sys, time\n"
            "for i in range(25):\n"
            "    sys.stdout.write('srv_tick_%02d\\n' % i)\n"
            "    sys.stdout.flush()\n"
            "    time.sleep(0.005)\n"
        )
        with open(server_log, "a", encoding="utf-8") as slog:
            proc = subprocess.Popen(
                [sys.executable, "-c", child_script],
                stdout=slog,
                stderr=subprocess.STDOUT,
            )
            try:
                for k in range(3):
                    rj._append_log_line(server_log, "[harness] [EVOMU_JOURNEY_START] id=j%d" % k)
                    rj._append_log_line(server_log, "[harness] [EVOMU_JOURNEY_END] id=j%d passed=True" % k)
                proc.wait(timeout=10)
            finally:
                if proc.poll() is None:
                    proc.kill()
                    proc.wait(timeout=5)

        self.assertEqual(proc.returncode, 0)
        with open(server_log, "r", encoding="utf-8") as rf:
            content = rf.read()
        self.assertNotIn("STALE_RUN_LINE", content)
        for i in range(25):
            self.assertIn("srv_tick_%02d" % i, content)
        for k in range(3):
            self.assertIn("[EVOMU_JOURNEY_START] id=j%d" % k, content)
            self.assertIn("[EVOMU_JOURNEY_END] id=j%d" % k, content)

    def test_ipc_coordinator_emits_markers_and_byte_offsets_for_client_logs(self):
        import evomu_inclient_driver as drv

        rj = _load_run_journeys()
        out_dir = os.path.join(self.tmp, "ipc_out")
        client_logs_dir = os.path.join(out_dir, "client_logs")
        os.makedirs(client_logs_dir, exist_ok=True)
        c1_ext = os.path.join(client_logs_dir, "20261118_1.log")
        c2_log = os.path.join(out_dir, "client_2.log")
        tb_log = os.path.join(out_dir, "client_tracebacks.log")
        srv_log = os.path.join(out_dir, "server.log")
        for p in (c1_ext, tb_log, srv_log):
            with open(p, "w", encoding="utf-8"):
                pass

        ipc = rj.IpcCoordinator(
            "127.0.0.1",
            1,
            c2_log,
            {},
            server_log_path=srv_log,
            out_dir=out_dir,
            client_logs_dir=client_logs_dir,
        )
        try:
            ipc._handle_cmd({"cmd": "journey_start", "id": "launch_login"})
            with open(c1_ext, "a", encoding="utf-8") as ef:
                ef.write("notice clean login packet\n")
            ipc._handle_cmd({"cmd": "journey_end", "id": "launch_login", "passed": True})

            ipc._handle_cmd({"cmd": "journey_start", "id": "undock_navigate"})
            with open(c1_ext, "a", encoding="utf-8") as ef:
                ef.write("Traceback (most recent call last): client_logs external navigation fault\n")
            ipc.log2.info("EXCEPTION c2 ball sync mismatch")
            ipc._handle_cmd({"cmd": "journey_end", "id": "undock_navigate", "passed": True})

            ipc._handle_cmd({"cmd": "journey_start", "id": "station_ui"})
            with open(c1_ext, "a", encoding="utf-8") as ef:
                ef.write("notice station panel loaded\n")
            ipc._handle_cmd({"cmd": "journey_end", "id": "station_ui", "passed": True})
            byte_spans = dict(ipc.journey_byte_spans)
        finally:
            ipc.close()

        for path in (srv_log, c2_log, tb_log):
            with open(path, "r", encoding="utf-8") as rf:
                txt = rf.read()
            self.assertIn("[EVOMU_JOURNEY_START] id=undock_navigate", txt, msg=path)
            self.assertIn("[EVOMU_JOURNEY_END] id=undock_navigate", txt, msg=path)

        journeys = [
            {"id": "launch_login", "title": "Launch"},
            {"id": "undock_navigate", "title": "Undock"},
            {"id": "station_ui", "title": "Station"},
        ]
        real_outcomes = {
            j["id"]: {
                "passed": True,
                "real_client_verified": True,
                "bridge_verified": True,
                "rpcs_sent": [{"service": "machoNet", "method": "GetTime", "status": "ok"}],
                "metrics": {"ok": True},
                "evidence": "rpcs=1",
            }
            for j in journeys
        }
        result, exit_code = rj.finalize_journey_run(
            out_dir=out_dir,
            journey_list=journeys,
            server_log_path=srv_log,
            client_logs=[c1_ext, c2_log, tb_log],
            client_app_path=self.tmp,
            build_info={"build": "1234567", "version": "24.09"},
            concurrent_clients_tested=1,
            should_launch_real_client=True,
            real_outcomes=real_outcomes,
            bridge_outcomes={},
            journey_byte_spans=byte_spans,
        )
        self.assertEqual(exit_code, 2)
        self.assertTrue(result["journeys"]["launch_login"]["passed"])
        self.assertEqual(result["journeys"]["launch_login"]["log_errors"], [])
        self.assertTrue(result["journeys"]["station_ui"]["passed"])
        self.assertEqual(result["journeys"]["station_ui"]["log_errors"], [])

        undock = result["journeys"]["undock_navigate"]
        self.assertFalse(undock["passed"])
        joined_errs = "\n".join(undock["log_errors"])
        self.assertIn("Traceback (most recent call last): client_logs external navigation fault", joined_errs)
        self.assertIn("EXCEPTION c2 ball sync mismatch", joined_errs)

        # Verify _emit_client_marker invokes logmodule.general.Log cleanly (2-arg and 1-arg fallback)
        recorded_logs = []

        def _two_arg_log(msg, lvl):
            recorded_logs.append((msg, lvl))

        fake_lm_2 = types.SimpleNamespace(general=types.SimpleNamespace(Log=_two_arg_log), INFO=1)
        with mock.patch.dict(sys.modules, {"logmodule": fake_lm_2}):
            drv._emit_client_marker({"out_dir": out_dir}, "EVOMU_JOURNEY_START", "launch_login")
        self.assertTrue(any("[EVOMU_JOURNEY_START] id=launch_login" in m for m, _ in recorded_logs))

        recorded_1 = []

        def _one_arg_only(msg):
            recorded_1.append(msg)

        fake_lm_1 = types.SimpleNamespace(general=types.SimpleNamespace(Log=_one_arg_only), INFO=1)
        with mock.patch.dict(sys.modules, {"logmodule": fake_lm_1}):
            drv._emit_client_marker({"out_dir": out_dir}, "EVOMU_JOURNEY_END", "launch_login", extra="passed=True")
        self.assertTrue(any("[EVOMU_JOURNEY_END] id=launch_login passed=True" in m for m in recorded_1))

    def test_structures_and_corp_cleanup_enforce_server_invariants_and_board_fallback(self):
        import evomu_inclient_helpers as hlp

        sess = _FakeSession()
        state = _FakeWorldState(sess)
        sm = _FakeSM(state)
        ipc = _FakeIPC(state)

        with (
            mock.patch.object(hlp.__builtin__, "sm", sm, create=True),
            mock.patch.object(hlp.__builtin__, "session", sess, create=True),
            mock.patch.object(hlp, "_sleep_ms", return_value=None),
            mock.patch.object(hlp, "_sleep_sim_ms", return_value=None),
        ):
            # 1. Structure anchored in Anchoring state + active 10s corp timer:
            #    ResignFromCorp must fail unless _resign_player_corp flips state -> Unanchor -> /upwelltimer -> advance_clock.
            sm.RemoteSvc("corpRegistry").AddCorporation()
            self.assertNotEqual(sess.corpid, 1000167)
            st_id = 1090000123
            sm.RemoteSvc("structureDeployment").Anchor(st_id)
            sm.RemoteSvc("structureDocking").Dock(st_id)
            with self.assertRaises(RuntimeError):
                sm.RemoteSvc("corpRegistry").ResignFromCorp()

            hlp._resign_player_corp(sm, baseline_corp_id=1000167, ipc=ipc, structure_ids=[st_id])
            self.assertEqual(sess.corpid, 1000167)
            self.assertEqual(state.structures, {})
            self.assertIn(st_id, state.unanchored_structs)
            self.assertEqual(sess.stationid, 60003760)
            self.assertTrue(any(c.startswith("/structure state %d 110" % st_id) for c in state.slash_cmds))

            # 2. _ensure_docked_jita falls back to /tr <station_id> (never system_id) when DockOutOfRange hits
            state.slash_cmds.clear()
            sm.RemoteSvc("slash").SlashCmd("/tr 30000142")
            with self.assertRaises(RuntimeError):
                sm.RemoteSvc("stationSvc").Dock(60003760)
            hlp._ensure_docked_jita(sm, ipc, station_id=60003760, system_id=30000142)
            self.assertEqual(sess.stationid, 60003760)
            self.assertIn("/tr 60003760", state.slash_cmds)
            self.assertEqual(state.slash_cmds[-1], "/tr 60003760")

            # 3. _ensure_home_ship handles ShipNotAssembled via AssembleShip + Board retry (no unimplemented RPCs)
            sess.shipid = 200999
            state.unassembled_ships.add(100001)
            hlp._ensure_home_ship(sm, 100001, ipc=ipc)
            self.assertEqual(sess.shipid, 100001)
            called_methods = ["%s.%s" % (s, m) for s, m, _ in state.calls]
            self.assertIn("ship.AssembleShip", called_methods)
            self.assertNotIn("dogmaIM.ShipAccess", called_methods)
            self.assertNotIn("station.TryActivateShip", called_methods)

    def test_helpers_python3_extract_id_ipc_and_recorded_proxy(self):
        import evomu_inclient_helpers as hlp

        # 1. Python 3 _extract_id on tuple/int/dict/None without NameError on `long`
        self.assertEqual(hlp._extract_id((42,)), 42)
        self.assertEqual(hlp._extract_id(42), 42)
        self.assertEqual(hlp._extract_id({"structureID": 777}), 777)
        self.assertIsNone(hlp._extract_id(None))

        # 2. Real loopback TCP socket UTF-8 bytes encode/decode in IpcClient.request
        srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        srv.bind(("127.0.0.1", 0))
        srv.listen(1)
        port = srv.getsockname()[1]
        received = []

        def _serve_one():
            conn, _ = srv.accept()
            try:
                raw = b""
                while not raw.endswith(b"\n"):
                    chunk = conn.recv(4096)
                    if not chunk:
                        break
                    raw += chunk
                req = json.loads(raw.decode("utf-8").strip())
                received.append(req)
                resp = json.dumps({"ok": True, "echo": req.get("cmd")}) + "\n"
                conn.sendall(resp.encode("utf-8"))
            finally:
                conn.close()

        t = threading.Thread(target=_serve_one, daemon=True)
        t.start()
        try:
            client = hlp.IpcClient(port)
            try:
                reply = client.request({"cmd": "ping_py3", "val": 123})
            finally:
                client.close()
            t.join(timeout=5)
        finally:
            srv.close()

        self.assertEqual(received, [{"cmd": "ping_py3", "val": 123}])
        self.assertEqual(reply, {"ok": True, "echo": "ping_py3"})

        # 3. _RecordedBoundProxy attribute/setattr/dunder handling + _get_beyonce wrapping
        class _FakeRemotePark:
            def __init__(self):
                self.boundObject = True
                self._internal = "keep_private"
                self.warps = []

            def CmdWarpToStuff(self, *args):
                self.warps.append(args)
                return "warped"

        def _fail_bind(*_a, **_kw):
            raise RuntimeError("no bound park")

        park = _FakeRemotePark()
        sink = []
        fake_michelle = types.SimpleNamespace(
            _Michelle__bp=types.SimpleNamespace(solarsystemID=30000142),
            GetRemotePark=lambda: park,
        )
        fake_sm = types.SimpleNamespace(
            _evomu_rpc_sink=sink,
            RemoteSvc=lambda name: types.SimpleNamespace(MachoBindObject=_fail_bind),
            GetService=lambda name: fake_michelle,
        )
        proxy = hlp._get_beyonce(fake_sm, 30000142)
        self.assertEqual(proxy._internal, "keep_private")
        proxy.custom_flag = 99
        self.assertEqual(park.custom_flag, 99)
        self.assertEqual(proxy.CmdWarpToStuff("bookmark", 12345), "warped")
        self.assertEqual(park.warps, [("bookmark", 12345)])
        self.assertEqual(len(sink), 1)
        self.assertEqual(sink[0]["service"], "beyonce.bound")
        self.assertEqual(sink[0]["method"], "CmdWarpToStuff")
        self.assertEqual(sink[0]["status"], "ok")

    def _run_driver_subset(self, only_journeys, fail_methods=None, ipc_override=None):
        import evomu_inclient_driver as drv
        import evomu_inclient_helpers as hlp

        sess = _FakeSession()
        state = _FakeWorldState(sess, fail_methods=fail_methods)
        sm = _FakeSM(state)
        ipc = ipc_override if ipc_override is not None else _FakeIPC(state)
        mock_http_resp = mock.MagicMock()
        mock_http_resp.getcode.return_value = 200
        mock_http_resp.read.return_value = b'{"players": 1}'
        with (
            mock.patch.object(drv.__builtin__, "sm", sm, create=True),
            mock.patch.object(drv.__builtin__, "session", sess, create=True),
            mock.patch.object(hlp.__builtin__, "sm", sm, create=True),
            mock.patch.object(hlp.__builtin__, "session", sess, create=True),
            mock.patch.object(hlp, "_sleep_ms", return_value=None),
            mock.patch.object(hlp, "_sleep_sim_ms", return_value=None),
            mock.patch.object(hlp, "_wait_warp_fx_settled", return_value=None),
            mock.patch.object(drv, "_warp_full", return_value={"warp": True}),
            mock.patch.object(drv, "_warp_animated", return_value={"warp": True}),
            mock.patch.object(drv._urllib, "urlopen", return_value=mock_http_resp),
        ):
            outcomes = drv._execute_all_journeys(
                {
                    "out_dir": os.path.join(self.tmp, "subset_" + "_".join(only_journeys)),
                    "user": "demo",
                    "password": "demo-secret",
                    "char_id": 90000001,
                    "esi_port": 26004,
                    "only_journeys": only_journeys,
                    "silent": True,
                },
                ipc,
            )
        return outcomes, state, sess

    def test_driver_fail_closed_bridge_verified_and_no_swallowed_errors(self):
        # Failed journey never gets hardcoded bridge_verified=True
        outcomes, _, _ = self._run_driver_subset(
            ["create_character"],
            fail_methods={"charUnboundMgr.CreateCharacterWithDoll": RuntimeError("char boom")},
        )
        self.assertFalse(outcomes["create_character"]["passed"])
        self.assertFalse(outcomes["create_character"]["bridge_verified"])
        self.assertFalse(outcomes["create_character"]["real_client_verified"])
        self.assertIn("char boom", outcomes["create_character"]["traceback"])

        # _journey_structures propagates TakeControl failure and still emergency-undocks
        outcomes_st, _, sess_st = self._run_driver_subset(
            ["structures"],
            fail_methods={"structureControl.TakeControl": RuntimeError("control denied")},
        )
        self.assertFalse(outcomes_st["structures"]["passed"])
        self.assertFalse(outcomes_st["structures"]["bridge_verified"])
        self.assertIsNone(sess_st.structureid)
        self.assertIn("control denied", outcomes_st["structures"]["traceback"])

        # _journey_structures propagates Undock failure
        outcomes_su, _, _ = self._run_driver_subset(
            ["structures"],
            fail_methods={"structureDocking.Undock": RuntimeError("undock jammed")},
        )
        self.assertFalse(outcomes_su["structures"]["passed"])
        self.assertFalse(outcomes_su["structures"]["bridge_verified"])
        self.assertIn("undock jammed", outcomes_su["structures"]["traceback"])

        # _journey_mining_loop propagates Reprocess failure
        outcomes_m, _, _ = self._run_driver_subset(
            ["mining_loop"],
            fail_methods={"reprocessingSvc.Reprocess": RuntimeError("reprocess failed")},
        )
        self.assertFalse(outcomes_m["mining_loop"]["passed"])
        self.assertFalse(outcomes_m["mining_loop"]["bridge_verified"])
        self.assertIn("reprocess failed", outcomes_m["mining_loop"]["traceback"])

        # _journey_pve_combat propagates AddTarget failure
        outcomes_p, _, _ = self._run_driver_subset(
            ["pve_combat"],
            fail_methods={"dogmaIM.AddTarget": RuntimeError("targeting offline")},
        )
        self.assertFalse(outcomes_p["pve_combat"]["passed"])
        self.assertFalse(outcomes_p["pve_combat"]["bridge_verified"])
        self.assertIn("targeting offline", outcomes_p["pve_combat"]["traceback"])

        # C2 failure inside _execute_all_journeys fails closed without synthesizing char2_id=90000002
        class _FailC2IPC(_FakeIPC):
            def request(self, payload):
                if payload.get("cmd") == "ensure_client2_ready":
                    raise RuntimeError("client2 unavailable")
                return super(_FailC2IPC, self).request(payload)

        outcomes_c2, _, _ = self._run_driver_subset(["fleet"], ipc_override=_FailC2IPC())
        self.assertFalse(outcomes_c2["fleet"]["passed"])
        self.assertFalse(outcomes_c2["fleet"]["bridge_verified"])
        self.assertIn("client2 unavailable", outcomes_c2["fleet"]["traceback"])

        # Real IPC {"ok": False} error reply and invalid/missing char2_id also fail closed (BF-02)
        class _ErrDictC2IPC(_FakeIPC):
            def request(self, payload):
                if payload.get("cmd") == "ensure_client2_ready":
                    return {"ok": False, "error": "client2 unavailable"}
                return super(_ErrDictC2IPC, self).request(payload)

        outcomes_c2_dict, _, _ = self._run_driver_subset(["fleet"], ipc_override=_ErrDictC2IPC())
        self.assertFalse(outcomes_c2_dict["fleet"]["passed"])
        self.assertFalse(outcomes_c2_dict["fleet"]["bridge_verified"])
        self.assertIn("client2 unavailable", outcomes_c2_dict["fleet"]["traceback"])

        class _BadCidC2IPC(_FakeIPC):
            def request(self, payload):
                if payload.get("cmd") == "ensure_client2_ready":
                    return {"ok": True}
                return super(_BadCidC2IPC, self).request(payload)

        outcomes_c2_bad, _, _ = self._run_driver_subset(["fleet"], ipc_override=_BadCidC2IPC())
        self.assertFalse(outcomes_c2_bad["fleet"]["passed"])
        self.assertIn("invalid char2_id", outcomes_c2_bad["fleet"]["traceback"])

        class _ErrFleetCmdIPC(_FakeIPC):
            def request(self, payload):
                if payload.get("cmd") == "c2_accept_fleet":
                    return {"ok": False, "error": "fleet invite failed"}
                return super(_ErrFleetCmdIPC, self).request(payload)

        outcomes_c2_cmd, _, _ = self._run_driver_subset(["fleet"], ipc_override=_ErrFleetCmdIPC())
        self.assertFalse(outcomes_c2_cmd["fleet"]["passed"])
        self.assertIn("fleet invite failed", outcomes_c2_cmd["fleet"]["traceback"])

    def test_reset_baseline_state_resets_fw_targets_fittings_and_propagates_errors(self):
        import evomu_inclient_helpers as hlp

        sess = _FakeSession()
        state = _FakeWorldState(sess)
        sm = _FakeSM(state)
        ipc = _FakeIPC(state)
        base_item = _FakeItem(888000, 3413, 1, flag_id=19, singleton=1, location_id=100001)
        extra_item = _FakeItem(888001, 2889, 1, flag_id=27, singleton=1, location_id=100001)
        state.fitted_items = [base_item, extra_item]

        # Dirty state spanning FW, locked targets, non-baseline modules, fleet, space, ship, player corp
        sess.warfactionid = 500001
        state.locked_targets = {777001, 777002}
        sess.fleetid = 555
        sess.stationid = None
        sess.solarsystemid = 30000142
        sess.shipid = 999999
        sess.corpid = 98000010
        baseline = {
            "char_id": 90000001,
            "station_id": 60003760,
            "system_id": 30000142,
            "ship_id": 100001,
            "corp_id": 1000167,
            "warfaction_id": None,
            "fitted_item_ids": [888000],
        }

        with (
            mock.patch.object(hlp.__builtin__, "sm", sm, create=True),
            mock.patch.object(hlp.__builtin__, "session", sess, create=True),
            mock.patch.object(hlp, "_sleep_ms", return_value=None),
            mock.patch.object(hlp, "_sleep_sim_ms", return_value=None),
            mock.patch.object(hlp, "_wait_warp_fx_settled", return_value=None),
        ):
            hlp._reset_baseline_state(sm, ipc, baseline)

            self.assertIsNone(sess.warfactionid)
            self.assertEqual(state.fw_resignations, [500001])
            self.assertEqual(state.locked_targets, set())
            self.assertEqual(state.cleared_targets, [[777001, 777002]])
            self.assertEqual(state.unfitted_items, [888001])
            self.assertEqual([it.itemID for it in state.fitted_items], [888000])
            self.assertIsNone(sess.fleetid)
            self.assertEqual(sess.stationid, 60003760)
            self.assertEqual(sess.shipid, 100001)
            self.assertEqual(sess.corpid, 1000167)

            # Teardown failures must raise instead of swallowing errors
            sess.warfactionid = 500001
            state.fail_methods["fwCharacterEnlistmentMgr.RemoveMyDirectEnlistment"] = RuntimeError("fw locked")
            with self.assertRaises(RuntimeError) as ctx_fw:
                hlp._reset_baseline_state(sm, ipc, baseline)
            self.assertIn("leave_faction_warfare", str(ctx_fw.exception))
            state.fail_methods.pop("fwCharacterEnlistmentMgr.RemoveMyDirectEnlistment")
            sess.warfactionid = None

            sess.fleetid = 556
            state.fail_methods["fleetMgr.LeaveFleet"] = RuntimeError("fleet stuck")
            with self.assertRaises(RuntimeError) as ctx_fl:
                hlp._reset_baseline_state(sm, ipc, baseline)
            self.assertIn("fleet stuck", str(ctx_fl.exception))
            state.fail_methods.pop("fleetMgr.LeaveFleet")
            sess.fleetid = None

            # Quasar sync failure during _reset_baseline_state propagates instead of returning None
            sm.GetService("publicGatewaySvc").publicGateway._evomu_dev_uid = -1
            state.fail_methods["userSvc.GetUserToken"] = RuntimeError("quasar token failed")
            with self.assertRaises(RuntimeError) as ctx_qs:
                hlp._reset_baseline_state(sm, ipc, baseline)
            self.assertIn("sync_quasar_gateway", str(ctx_qs.exception))
            self.assertIn("quasar token failed", str(ctx_qs.exception))
            state.fail_methods.pop("userSvc.GetUserToken")

            # _cleanup_corp_structures fails if GetMyCorporationStructures still shows active structures
            sess.corpid = 98000099
            state.structures[1090000888] = {
                "structureID": 1090000888,
                "corporationID": 98000099,
                "ownerCorpID": 98000099,
                "state": "ShieldVulnerable",
            }
            state.fail_methods["slash.SlashCmd"] = RuntimeError("upwelltimer refused")
            with self.assertRaises(RuntimeError) as ctx_st:
                hlp._cleanup_corp_structures(sm, ipc=ipc, structure_ids=[1090000888])
            self.assertIn("upwelltimer refused", str(ctx_st.exception))
            self.assertIn("remaining active corp structures", str(ctx_st.exception))
            state.fail_methods.pop("slash.SlashCmd")
            state.structures.clear()
            sess.corpid = 1000167

            # _wait_session_attr defaults raise_on_timeout=True and _undock_ship fails closed on timeout
            with mock.patch.object(hlp.time, "time", side_effect=[0.0, 0.01, 1.0]):
                with self.assertRaises(RuntimeError):
                    hlp._wait_session_attr("solarsystemid2", 39999999, timeout_sec=0.05)
            sess.stationid = 60003760
            sess.solarsystemid = None
            t_now = [0.0]

            def _tick_clock():
                t_now[0] += 6.0
                return t_now[0]

            with (
                mock.patch.object(hlp.time, "time", side_effect=_tick_clock),
                mock.patch.object(hlp, "_wait_view_settled", return_value=None),
                mock.patch.object(state, "handle_rpc", return_value=True),
            ):
                with self.assertRaises(RuntimeError) as ctx_ud:
                    hlp._undock_ship(sm)
                self.assertIn("Timed out waiting for undock", str(ctx_ud.exception))

        # Post-reset failure inside _execute_all_journeys fails the journey rather than swallowing
        outcomes_fw, _, _ = self._run_driver_subset(
            ["sovereignty_fw"],
            fail_methods={"fwCharacterEnlistmentMgr.RemoveMyDirectEnlistment": RuntimeError("post fw fail")},
        )
        self.assertFalse(outcomes_fw["sovereignty_fw"]["passed"])
        self.assertFalse(outcomes_fw["sovereignty_fw"]["bridge_verified"])
        self.assertFalse(outcomes_fw["sovereignty_fw"]["real_client_verified"])
        self.assertTrue(outcomes_fw["sovereignty_fw"]["metrics"].get("post_reset_failed"))

    def test_finalize_journey_run_fails_closed_on_unattributed_stale_and_driver_errors(self):
        rj = _load_run_journeys()
        srv_log = os.path.join(self.tmp, "server.log")
        cli_log = os.path.join(self.tmp, "client_1.log")
        with open(srv_log, "w", encoding="utf-8") as sf:
            sf.write("EXCEPTION unattributed server crash before journey marker\n")
        with open(cli_log, "w", encoding="utf-8") as cf:
            cf.write("[EVOMU_JOURNEY_START] id=launch_login\n[EVOMU_JOURNEY_END] id=launch_login\n")
        clean_outcomes = {
            "launch_login": {"passed": True, "bridge_verified": True, "real_client_verified": True, "rpcs_sent": []},
            "station_ui": {"passed": True, "bridge_verified": True, "real_client_verified": True, "rpcs_sent": []},
        }
        res_unattr, rc_unattr = rj.finalize_journey_run(
            out_dir=self.tmp,
            journey_list=[{"id": "launch_login"}, {"id": "station_ui"}],
            server_log_path=srv_log,
            client_logs=[cli_log],
            client_app_path="/nonexistent/EVE.app",
            build_info={"build": "9999999"},
            concurrent_clients_tested=1,
            should_launch_real_client=True,
            real_outcomes=clean_outcomes,
            bridge_outcomes={},
        )
        self.assertEqual(rc_unattr, 2)
        self.assertEqual(len(res_unattr["unattributed_log_errors"]), 1)
        for jid in ("launch_login", "station_ui"):
            self.assertFalse(res_unattr["journeys"][jid]["passed"])
            self.assertFalse(res_unattr["journeys"][jid]["real_client_verified"])
            self.assertFalse(res_unattr["journeys"][jid]["bridge_verified"])
            self.assertIn("EXCEPTION unattributed server crash before journey marker", res_unattr["journeys"][jid]["log_errors"])

        # Stale Destiny action errors fail all journeys even with clean logs
        with open(srv_log, "w", encoding="utf-8") as sf:
            sf.write("INFO all clean\n")
        res_stale, rc_stale = rj.finalize_journey_run(
            out_dir=self.tmp,
            journey_list=[{"id": "launch_login"}],
            server_log_path=srv_log,
            client_logs=[cli_log],
            client_app_path="/nonexistent/EVE.app",
            build_info={"build": "9999999"},
            concurrent_clients_tested=1,
            should_launch_real_client=True,
            real_outcomes=clean_outcomes,
            bridge_outcomes={},
            stale_errors=["[classify_client_log] FAIL: stale-at-action=2 (stale-at-history=0)"],
        )
        self.assertEqual(rc_stale, 2)
        self.assertFalse(res_stale["journeys"]["launch_login"]["passed"])
        self.assertFalse(res_stale["journeys"]["launch_login"]["real_client_verified"])
        self.assertFalse(res_stale["journeys"]["launch_login"]["bridge_verified"])

        # Driver timeout / crash fails all journeys even with zero log errors (exit code 1)
        res_drv, rc_drv = rj.finalize_journey_run(
            out_dir=self.tmp,
            journey_list=[{"id": "launch_login"}],
            server_log_path=srv_log,
            client_logs=[cli_log],
            client_app_path="/nonexistent/EVE.app",
            build_info={"build": "9999999"},
            concurrent_clients_tested=1,
            should_launch_real_client=True,
            real_outcomes=clean_outcomes,
            bridge_outcomes={},
            driver_errors=["Real client timed out after 60.0s before driver completion"],
        )
        self.assertEqual(rc_drv, 1)
        self.assertEqual(res_drv["driver_errors"], ["Real client timed out after 60.0s before driver completion"])
        self.assertFalse(res_drv["journeys"]["launch_login"]["passed"])
        self.assertFalse(res_drv["journeys"]["launch_login"]["real_client_verified"])
        self.assertFalse(res_drv["journeys"]["launch_login"]["bridge_verified"])

    def test_strip_extra_fittings_handles_auto_unfitted_charges_rigs_and_subsystems(self):
        import evomu_inclient_helpers as hlp

        # Case 1 (HF-1483-01): module_id < charge_id WITH List() omitting categoryID.
        # Unfitting the module auto-unfits the charge to station hangar; re-snapshotting
        # must skip the already-unfitted charge so inv_hangar.Add never re-injects it
        # back onto home_ship with flag=4.
        sess = _FakeSession()
        state = _FakeWorldState(sess)
        state.omit_list_category_id = True
        sm = _FakeSM(state)
        ipc = _FakeIPC(state)
        base_mod = _FakeItem(888000, 3413, 1, flag_id=19, singleton=1, location_id=100001)
        extra_mod = _FakeItem(888001, 17938, 1, flag_id=27, singleton=1, location_id=100001)
        extra_charge = _FakeItem(888002, 30013, 8, flag_id=27, singleton=0, location_id=100001, category_id=8)
        state.charge_item_ids.add(888002)
        state.fitted_items = [base_mod, extra_mod, extra_charge]
        baseline = {
            "char_id": 90000001,
            "station_id": 60003760,
            "system_id": 30000142,
            "ship_id": 100001,
            "corp_id": 1000167,
            "warfaction_id": None,
            "fitted_item_ids": [888000],
        }
        with (
            mock.patch.object(hlp.__builtin__, "sm", sm, create=True),
            mock.patch.object(hlp.__builtin__, "session", sess, create=True),
            mock.patch.object(hlp, "_sleep_ms", return_value=None),
        ):
            hlp._reset_baseline_state(sm, ipc, baseline)
        self.assertEqual([it.itemID for it in state.fitted_items], [888000])
        self.assertIn(888001, state.unfitted_items)
        self.assertIn(888002, state.unfitted_items)
        hangar_charge = next(it for it in state.hangar if it.itemID == 888002)
        self.assertEqual(hangar_charge.locationID, 60003760)
        self.assertEqual(hangar_charge.flagID, 4)

        # Verify the test double itself reproduces resolve_inv_target_location re-injection
        # if a stale inv_hangar.Add(charge_id, home_ship, flag=4) call IS made.
        inv_hangar, _ = sm.RemoteSvc("invbroker").MachoBindObject(60003760, None)
        inv_hangar.Add(888002, 100001, flag=4)
        self.assertTrue(
            any(it.itemID == 888002 and it.locationID == 100001 and it.flagID == 4 for it in state.fitted_items)
        )

        # Case 2: Rigs (92..99) use dogmaIM.DestroyFitting, modules (11..34) strip before
        # T3 subsystems (125..132), and explicit categoryID=8 charges strip cleanly.
        sess2 = _FakeSession()
        state2 = _FakeWorldState(sess2)
        state2.fail_on_subsystem_with_modules = True
        sm2 = _FakeSM(state2)
        ipc2 = _FakeIPC(state2)
        sub_mod = _FakeItem(888010, 29968, 1, flag_id=125, singleton=1, location_id=100001)
        high_mod = _FakeItem(888020, 17938, 1, flag_id=27, singleton=1, location_id=100001)
        probe_chg = _FakeItem(888030, 30013, 8, flag_id=27, singleton=0, location_id=100001, category_id=8)
        rig_mod = _FakeItem(888025, 31089, 1, flag_id=92, singleton=1, location_id=100001)
        base2 = _FakeItem(888000, 29968, 1, flag_id=126, singleton=1, location_id=100001)
        state2.charge_item_ids.add(888030)
        state2.fitted_items = [base2, sub_mod, high_mod, probe_chg, rig_mod]
        with (
            mock.patch.object(hlp.__builtin__, "sm", sm2, create=True),
            mock.patch.object(hlp.__builtin__, "session", sess2, create=True),
            mock.patch.object(hlp, "_sleep_ms", return_value=None),
        ):
            hlp._reset_baseline_state(sm2, ipc2, baseline)
        self.assertEqual([it.itemID for it in state2.fitted_items], [888000])
        self.assertEqual(state2.destroyed_fittings, [888025])
        self.assertEqual(state2.unfitted_items, [888030, 888020, 888010])

        # Case 3: Stuck fitted item triggers fail-closed post-strip verification error.
        state2.sticky_fitted_items.add(888099)
        state2.fitted_items.append(_FakeItem(888099, 2889, 1, flag_id=27, singleton=1, location_id=100001))
        with (
            mock.patch.object(hlp.__builtin__, "sm", sm2, create=True),
            mock.patch.object(hlp.__builtin__, "session", sess2, create=True),
            mock.patch.object(hlp, "_sleep_ms", return_value=None),
        ):
            with self.assertRaises(RuntimeError) as ctx_sticky:
                hlp._reset_baseline_state(sm2, ipc2, baseline)
        self.assertIn("Extra fitted items remain", str(ctx_sticky.exception))
        self.assertIn("888099", str(ctx_sticky.exception))

    def test_journey_structures_preserves_primary_error_when_cleanup_undock_fails(self):
        outcomes_both, _, _ = self._run_driver_subset(
            ["structures"],
            fail_methods={
                "structureControl.TakeControl": RuntimeError("control denied"),
                "structureDocking.Undock": RuntimeError("undock jammed"),
            },
        )
        self.assertFalse(outcomes_both["structures"]["passed"])
        self.assertFalse(outcomes_both["structures"]["bridge_verified"])
        self.assertIn("control denied", outcomes_both["structures"]["traceback"])

    def test_find_hangar_item_matches_eve_singleton_negative_one_quantity(self):
        import evomu_inclient_driver as drv

        items = [
            _FakeItem(200000001, 587, -1, flag_id=4, singleton=1, location_id=60003760),
            _FakeItem(200023579, 587, -1, flag_id=4, singleton=1, location_id=60003760),
            types.SimpleNamespace(itemID=200023580, typeID=587, quantity=-1, stacksize=0, singleton=0),
            types.SimpleNamespace(itemID=200023581, typeID=587, quantity=0, singleton=0),
            _FakeItem(200023590, 34, 100, flag_id=4, singleton=0, location_id=60003760),
        ]
        # Attach stacksize=1 like inventory_bound.rs::item_to_packed_cells for EVE singletons.
        items[0].stacksize = 1
        items[1].stacksize = 1

        inv_svc = types.SimpleNamespace(MachoBindObject=lambda _loc, _call: (None, items))
        fake_sm = types.SimpleNamespace(RemoteSvc=lambda name: inv_svc if name == "invbroker" else None)

        found_id, _ = drv._find_hangar_item(fake_sm, 60003760, 587, exclude_id=200000001, reverse=True)
        self.assertEqual(found_id, 200023579)

        not_a_stack, _ = drv._find_hangar_item(fake_sm, 60003760, 587, min_qty=50, reverse=True)
        self.assertEqual(not_a_stack, 0)

        non_singleton_zero, _ = drv._find_hangar_item(
            types.SimpleNamespace(RemoteSvc=lambda _n: types.SimpleNamespace(MachoBindObject=lambda _l, _c: (None, items[2:4]))),
            60003760,
            587,
            reverse=False,
        )
        self.assertEqual(non_singleton_zero, 0)

        stacked_id, _ = drv._find_hangar_item(fake_sm, 60003760, 34, min_qty=50, reverse=True)
        self.assertEqual(stacked_id, 200023590)

    def test_ipc_coordinator_routes_gm_ops_and_records_dedup_sim_time(self):
        rj = _load_run_journeys()
        gm_calls = []

        class _FakeGmSm:
            class _Svc:
                def __init__(self, svc_name):
                    self.svc_name = svc_name

                def AdvanceClock(self, secs, tgt=0):
                    gm_calls.append(("timeControl.AdvanceClock", int(secs), int(tgt)))
                    return 133000000000000000 + int(secs) * 10000000

                def ClearSessionTimer(self, tgt=0):
                    gm_calls.append(("timeControl.ClearSessionTimer", int(tgt)))
                    return True

                def SlashCmd(self, cmd):
                    gm_calls.append(("slash.SlashCmd", str(cmd)))
                    return {"ok": True}

                def Dock(self, station_id):
                    gm_calls.append(("stationSvc.Dock", int(station_id)))
                    return {"ok": True}

            def RemoteSvc(self, name):
                return self._Svc(name)

        ipc = rj.IpcCoordinator("127.0.0.1", 26000, os.path.join(self.tmp, "c2.log"), {})
        try:
            ipc.sm_gm = _FakeGmSm()
            ipc.gm_char_id = 90000003
            ipc.b_gm = types.SimpleNamespace(connected=True, close=lambda: None)

            adv = ipc._handle_cmd({"cmd": "advance_clock", "secs": 24, "target_char_id": 90000001})
            self.assertTrue(adv["ok"])
            self.assertEqual(adv["via"], "gm_bridge")
            self.assertEqual(adv["target_char_id"], 90000001)
            self.assertTrue(adv["injection_id"])

            clr = ipc._handle_cmd({"cmd": "clear_session_timer", "target_char_id": 90000001})
            self.assertTrue(clr["ok"])
            self.assertEqual(clr["via"], "gm_bridge")

            sl_skills = ipc._handle_cmd({"cmd": "slash_cmd", "command": "/completeskills all", "target_char_id": 90000001})
            self.assertTrue(sl_skills["ok"])
            self.assertTrue(sl_skills["handled"])

            sl_upwell = ipc._handle_cmd({"cmd": "slash_cmd", "command": "/upwelltimer 1000000999", "target_char_id": 90000001})
            self.assertTrue(sl_upwell["ok"])

            # Off-Jita /despawn (e.g. Abyssal 32000001) translocates GM to target system, runs /despawn, and restores Jita dock
            sl_despawn_aby = ipc._handle_cmd({
                "cmd": "slash_cmd",
                "command": "/despawn 77001",
                "target_char_id": 90000001,
                "target_solar_system_id": 32000001,
            })
            self.assertTrue(sl_despawn_aby["ok"])

            # Same-system (Jita 30000142) /despawn runs directly without /tr
            sl_despawn_jita = ipc._handle_cmd({
                "cmd": "slash_cmd",
                "command": "/despawn 77002",
                "target_char_id": 90000001,
                "target_solar_system_id": 30000142,
            })
            self.assertTrue(sl_despawn_jita["ok"])

            # /advancetime 300 via GM bridge records deduplicated sim-time injection
            sl_adv = ipc._handle_cmd({"cmd": "slash_cmd", "command": "/advancetime 300", "target_char_id": 90000001})
            self.assertTrue(sl_adv["ok"])
            self.assertEqual(sl_adv["sim_time_injected_sec"], 300.0)
            self.assertTrue(sl_adv["injection_id"])

            self.assertEqual(
                gm_calls,
                [
                    ("timeControl.AdvanceClock", 24, 90000001),
                    ("timeControl.ClearSessionTimer", 90000001),
                    ("slash.SlashCmd", "/completeskills 90000001 all"),
                    ("slash.SlashCmd", "/upwelltimer 90000001 1000000999"),
                    ("slash.SlashCmd", "/tr me 32000001 noblock"),
                    ("slash.SlashCmd", "/despawn 77001"),
                    ("slash.SlashCmd", "/tr me 60003760 noblock"),
                    ("timeControl.ClearSessionTimer", 90000003),
                    ("stationSvc.Dock", 60003760),
                    ("slash.SlashCmd", "/despawn 77002"),
                    ("slash.SlashCmd", "/advancetime 90000001 300"),
                ],
            )

            # Server RPC error (EvoMu RPC Error) does NOT reconnect/retry GM bridge, whereas EOFError reconnects once.
            connects = [0]
            class _ErrGmSm:
                def __init__(self, fail_mode):
                    self._fail_mode = fail_mode
                def RemoteSvc(self, name):
                    class _S:
                        def SlashCmd(_s, c):
                            if self._fail_mode == "rpc_err":
                                raise RuntimeError("EvoMu RPC Error [EntityNotFound]: missing")
                            if self._fail_mode == "eof_once" and connects[0] == 1:
                                raise EOFError("Connection closed")
                            return {"ok": True}
                    return _S()
            def _fake_ensure(force=False):
                if force or ipc.sm_gm is None:
                    connects[0] += 1
                    if isinstance(ipc.sm_gm, _ErrGmSm) and ipc.sm_gm._fail_mode == "eof_once":
                        ipc.sm_gm = _ErrGmSm("ok")
                return ipc.sm_gm
            ipc._ensure_gm = _fake_ensure
            ipc.sm_gm = _ErrGmSm("rpc_err")
            with self.assertRaises(RuntimeError):
                ipc._gm_slash_cmd("/despawn 99999")
            self.assertEqual(connects[0], 0)
            ipc.sm_gm = _ErrGmSm("eof_once")
            connects[0] = 1
            eof_ok = ipc._gm_slash_cmd("/heal")
            self.assertTrue(eof_ok["ok"])
            self.assertEqual(connects[0], 2)

            # Deduplication across host coordinator + in-client journey telemetry
            deduped = rj._dedup_sim_time_injections(
                list(ipc._gm_sim_injections),
                [{"injection_id": adv["injection_id"], "seconds": 24, "target_char_id": 90000001}],
                [{"injection_id": "rj-extra-1", "seconds": 6, "target_char_id": 90000001}],
            )
            self.assertEqual(len(deduped), 3)
            self.assertEqual(sum(float(x["seconds"]) for x in deduped), 330.0)
        finally:
            ipc.close()


if __name__ == "__main__":
    unittest.main()
