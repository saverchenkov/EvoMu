#!/usr/bin/python3
# -*- coding: utf-8 -*-
"""Comprehensive unit and stateful 2-player tests for Probes #12 and #13 (GH #1241 / #1478 ECO-109).

Covers:
  - Declarative JSON spec loading and `playtester.validate_scenario` validation for:
      * `scenarios/probes/contracts_exchange_auction_courier_2p.json` (Probe 12)
      * `scenarios/probes/corp_founding_office_ad_and_shareholder_vote.json` (Probe 13)
  - Server-faithful contract fee schedule & auction minimum increment calculations
  - Standalone dual-wallet/collateral/item/plastic-wrap conservation oracle (positive + negative)
  - Standalone `#1478` / `ECO-109` corp multi-division auction conservation oracle (positive + negative)
  - Standalone Probe 13 governance, share conservation & shareholder voting oracle (positive + negative)
  - End-to-end 2-player `ContractsProbe12Runner` & `CorpGovernanceProbe13Runner` runs over
    a stateful server-faithful 2-session router built on `partner_driver.PartnerDriver`
  - Negative server-bug mutation tests (ECO-109 ISK duplication, wrong originating-division refund,
    ECO-112 delivery flag violation, stuck courier collateral, orphaned Plastic Wrap 3468,
    wrong courier destination, unrefunded auction deposit, item duplication, share inflation,
    corrupt vote weight, empty GetVotes, wrong recruitment ad fee)
  - macOS Python 3.9.6 compatibility AST audit

Compatibility: strictly macOS `/usr/bin/python3` (Python 3.9.6+) safe.
"""

from __future__ import annotations

import ast
import copy
import json
import os
import sys
import unittest
from typing import Any, Dict, List, Optional, Tuple

HERE = os.path.dirname(os.path.abspath(__file__))
BRIDGE_DIR = os.path.abspath(os.path.join(HERE, "..", "..", "client-bridge"))
for _p in (HERE, BRIDGE_DIR):
    if _p not in sys.path:
        sys.path.insert(0, _p)

import evomu_bridge  # noqa: E402
import partner_driver as pd  # noqa: E402
import partner_probes_contracts_corp as pp  # noqa: E402
import playtester  # noqa: E402


# ---------------------------------------------------------------------------
# Stateful Server-Faithful 2-Player Router for Probe 12 & Probe 13 Tests
# ---------------------------------------------------------------------------


class _FakeRowset(object):
    """Minimal Rowset / CRowset stand-in exposing `.header` and `.lines` like evomu_bridge."""

    def __init__(self, header: List[str], lines: List[List[Any]]) -> None:
        self.header = list(header)
        self.lines = [list(row) for row in lines]


class _FakeBoundService(object):
    def __init__(self, server: "_StatefulContractsCorpServer", char_id: int, service: str) -> None:
        self._server = server
        self._char_id = char_id
        self._service = service

    def __getattr__(self, method: str):
        def _call(*args: Any, **kwargs: Any) -> Any:
            return self._server.call(self._char_id, self._service, method, args, kwargs)

        return _call


class _FakePartnerSM(pd.PartnerServiceManager):
    """PartnerServiceManager backed by `_StatefulContractsCorpServer`."""

    def __init__(self, server: "_StatefulContractsCorpServer", char_id: int) -> None:
        super().__init__()
        self._server = server
        self._char_id = char_id

    def RemoteSvc(self, service_name: str) -> _FakeBoundService:
        return _FakeBoundService(self._server, self._char_id, service_name)


class _StatefulContractsCorpServer(object):
    """Server-faithful multi-player simulator matching EvoMu contract, corp, office, ad, and vote RPCs."""

    def __init__(
        self,
        *,
        inject_eco109_bug: bool = False,
        inject_partial_rollback_on_eco109: bool = False,
        inject_wrong_origin_refund_div: bool = False,
        inject_eco112_wrong_delivery_flag: bool = False,
        inject_courier_stuck_collateral: bool = False,
        inject_courier_orphan_wrap: bool = False,
        inject_courier_wrong_dest_station: bool = False,
        inject_deposit_not_refunded: bool = False,
        inject_dup_exchange_item: bool = False,
        inject_corp_share_mint_bug: bool = False,
        inject_wrong_ballot_weight: bool = False,
        inject_corrupt_get_votes_weight: bool = False,
        inject_empty_votes_query: bool = False,
        inject_wrong_ad_fee: bool = False,
        inject_non_completed_get_contract_status: Optional[int] = None,
        inject_missing_member_in_get_members: bool = False,
        inject_bad_invbroker_add_reply: bool = False,
        inject_give_cash_from_corp_noop: bool = False,
        enforce_session_timers: bool = True,
        partner_in_player_corp: bool = True,
    ) -> None:
        self.inject_eco109_bug = inject_eco109_bug
        self.inject_partial_rollback_on_eco109 = inject_partial_rollback_on_eco109
        self.inject_wrong_origin_refund_div = inject_wrong_origin_refund_div
        self.inject_eco112_wrong_delivery_flag = inject_eco112_wrong_delivery_flag
        self.inject_courier_stuck_collateral = inject_courier_stuck_collateral
        self.inject_courier_orphan_wrap = inject_courier_orphan_wrap
        self.inject_courier_wrong_dest_station = inject_courier_wrong_dest_station
        self.inject_deposit_not_refunded = inject_deposit_not_refunded
        self.inject_dup_exchange_item = inject_dup_exchange_item
        self.inject_corp_share_mint_bug = inject_corp_share_mint_bug
        self.inject_wrong_ballot_weight = inject_wrong_ballot_weight
        self.inject_corrupt_get_votes_weight = inject_corrupt_get_votes_weight
        self.inject_empty_votes_query = inject_empty_votes_query
        self.inject_wrong_ad_fee = inject_wrong_ad_fee
        self.inject_non_completed_get_contract_status = inject_non_completed_get_contract_status
        self.inject_missing_member_in_get_members = inject_missing_member_in_get_members
        self.inject_bad_invbroker_add_reply = inject_bad_invbroker_add_reply
        self.inject_give_cash_from_corp_noop = inject_give_cash_from_corp_noop
        self.enforce_session_timers = enforce_session_timers

        self.next_id = 700000
        self.rpc_log: List[Tuple[int, str, str]] = []
        self.sms: Dict[int, _FakePartnerSM] = {}
        self.session_timer_active: Dict[int, bool] = {90000001: False, 90000002: False}
        self.timer_clear_calls: List[int] = []

        # Primary (90000001) starts in NPC corp 1000045 (so Probe 13 can found a new corp cleanly);
        # Partner (90000002) starts in player corp 98000002 for Probe 12 ECO-109, or NPC corp for Probe 13.
        partner_corp_id = 98000002 if partner_in_player_corp else 1000045
        self.chars: Dict[int, Dict[str, Any]] = {
            90000001: {
                "characterID": 90000001,
                "characterName": "Primary Pilot",
                "corporationID": 1000045,
                "stationID": pp.JITA_STATION_ID,
                "solarSystemID": pp.JITA_SYSTEM_ID,
                "shipID": 100000001,
                "balance_c": pd.isk_to_cents(20000000.0),
                "corp_account_key": 1000,
                "skills": {pp.CORP_MGMT_SKILL_TYPE_ID: 2},
            },
            90000002: {
                "characterID": 90000002,
                "characterName": "Partner Pilot",
                "corporationID": partner_corp_id,
                "stationID": pp.JITA_STATION_ID,
                "solarSystemID": pp.JITA_SYSTEM_ID,
                "shipID": 100000002,
                "balance_c": pd.isk_to_cents(10000000.0),
                "corp_account_key": 1000,
                "skills": {pp.CORP_MGMT_SKILL_TYPE_ID: 2},
            },
        }
        self.items: Dict[int, Dict[str, Any]] = {
            100000001: {
                "itemID": 100000001, "typeID": 587, "ownerID": 90000001,
                "locationID": pp.JITA_STATION_ID, "flagID": 4, "quantity": -1, "singleton": 1,
            },
            100000002: {
                "itemID": 100000002, "typeID": 587, "ownerID": 90000002,
                "locationID": pp.JITA_STATION_ID, "flagID": 4, "quantity": -1, "singleton": 1,
            },
            # Four separate Tritanium stacks for Probe 12A (250), 12B (100), 12C (50), 12D (150)
            200000011: {
                "itemID": 200000011, "typeID": 34, "ownerID": 90000001,
                "locationID": pp.JITA_STATION_ID, "flagID": 4, "quantity": 250, "singleton": 0,
            },
            200000012: {
                "itemID": 200000012, "typeID": 34, "ownerID": 90000001,
                "locationID": pp.JITA_STATION_ID, "flagID": 4, "quantity": 100, "singleton": 0,
            },
            200000013: {
                "itemID": 200000013, "typeID": 34, "ownerID": 90000001,
                "locationID": pp.JITA_STATION_ID, "flagID": 4, "quantity": 50, "singleton": 0,
            },
            200000014: {
                "itemID": 200000014, "typeID": 34, "ownerID": 90000001,
                "locationID": pp.JITA_STATION_ID, "flagID": 4, "quantity": 150, "singleton": 0,
            },
            # Partner baseline Tritanium stack
            200000021: {
                "itemID": 200000021, "typeID": 34, "ownerID": 90000002,
                "locationID": pp.JITA_STATION_ID, "flagID": 4, "quantity": 75, "singleton": 0,
            },
        }
        self.corps: Dict[int, Dict[str, Any]] = {}
        if partner_in_player_corp:
            self.corps[98000002] = {
                "corporationID": 98000002,
                "corporationName": "Partner Trading Corp",
                "ticker": "PTC",
                "ceoID": 90000002,
                "members": {90000002},
                "divisions_c": {
                    1000: pd.isk_to_cents(500000.0),
                    1001: pd.isk_to_cents(250000.0),
                    1002: pd.isk_to_cents(800000.0),
                    1003: 0,
                    1004: 0,
                    1005: 0,
                    1006: 0,
                },
                "shares": {98000002: 1000},
                "offices": {},
                "ads": {},
                "applications": {},
                "vote_cases": {},
                "ballots": {},
            }
        self.contracts: Dict[int, Dict[str, Any]] = {}
        self.office_quote_isk = 100000.0

    def _alloc(self) -> int:
        self.next_id += 1
        return self.next_id

    def make_driver(
        self,
        char_id: int,
        *,
        wire_clear_timer: bool = True,
        wire_gm_slash: bool = True,
    ) -> pd.PartnerDriver:
        sm = _FakePartnerSM(self, char_id)
        self.sms[char_id] = sm
        cfg = pd.PartnerConfig(character_id=char_id)
        drv = pd.PartnerDriver(
            config=cfg,
            sm=sm,
            gm_clear_timer_fn=self._gm_clear_timer if wire_clear_timer else None,
            gm_slash_fn=self._gm_slash if wire_gm_slash else None,
            allow_injected_sm=True,
        )
        drv.char_id = char_id
        drv.authenticated = True
        return drv

    def _gm_clear_timer(self, target_char_id: Optional[int] = None) -> Dict[str, Any]:
        if target_char_id is None:
            for cid in list(self.session_timer_active.keys()):
                self.session_timer_active[cid] = False
                self.timer_clear_calls.append(cid)
        else:
            cid = int(target_char_id)
            self.session_timer_active[cid] = False
            self.timer_clear_calls.append(cid)
        return {"ok": True}

    def _gm_slash(self, cmd: str, target_char_id: Optional[int] = None) -> Dict[str, Any]:
        parts = str(cmd).strip().split()
        if parts and parts[0] == "/tr" and len(parts) >= 3:
            cid = int(parts[1])
            dest_st = int(parts[2])
            ch = self.chars[cid]
            ch["solarSystemID"] = pp.PERIMETER_SYSTEM_ID if dest_st == pp.PERIMETER_STATION_ID else pp.JITA_SYSTEM_ID
            ch["stationID"] = None
            return {"ok": True}
        return {"ok": True}

    def _emit(self, char_id: int, event_name: str, *args: Any) -> None:
        sm = self.sms.get(char_id)
        if sm is not None:
            sm.ScatterEvent(event_name, *args)

    def call(
        self,
        char_id: int,
        service: str,
        method: str,
        args: Tuple[Any, ...],
        kwargs: Dict[str, Any],
    ) -> Any:
        self.rpc_log.append((char_id, service, method))
        ch = self.chars[char_id]

        if service == "charMgr" and method == "GetCharacterInfo":
            return {
                "characterID": ch["characterID"],
                "characterName": ch["characterName"],
                "corporationID": ch["corporationID"],
                "stationID": ch["stationID"],
                "solarSystemID": ch["solarSystemID"],
                "shipID": ch["shipID"],
            }

        if service == "account":
            return self._handle_account(char_id, method, args, kwargs)
        if service == "invbroker":
            return self._handle_invbroker(char_id, method, args)
        if service in ("ship", "stationSvc"):
            return self._handle_dock_undock(char_id, method, args)
        if service == "beyonce":
            return self._handle_beyonce(method)
        if service == "contractProxy":
            return self._handle_contracts(char_id, method, args)
        if service == "corpRegistry":
            return self._handle_corp_registry(char_id, method, args)
        if service == "officeManager":
            return self._handle_office_manager(char_id, method, args)
        if service == "corpRecProxy":
            return self._handle_corp_rec(char_id, method, args)
        if service == "voteManager":
            return self._handle_vote_manager(char_id, method, args)

        raise ValueError("UnimplementedRPC: %s.%s" % (service, method))

    def _handle_account(
        self,
        char_id: int,
        method: str,
        args: Tuple[Any, ...],
        kwargs: Optional[Dict[str, Any]] = None,
    ) -> Any:
        ch = self.chars[char_id]
        kw = kwargs or {}
        if method == "GetCashBalance":
            is_corp = bool(args[0]) if len(args) > 0 else False
            if not is_corp:
                return ch["balance_c"] / 100.0
            key = int(args[1]) if len(args) > 1 else int(ch["corp_account_key"])
            corp = self.corps.get(ch["corporationID"])
            if not corp:
                raise ValueError("CorporationNotFound")
            if key not in corp["divisions_c"]:
                raise ValueError("InvalidAccountKey: %d" % key)
            return corp["divisions_c"][key] / 100.0
        if method == "GiveCash":
            to_id = int(args[0])
            amt_c = pd.isk_to_cents(float(args[1]))
            if amt_c <= 0 or ch["balance_c"] < amt_c:
                raise ValueError("InsufficientFunds")
            if to_id in self.corps:
                ch["balance_c"] -= amt_c
                # Real server (`wallet_serverops.rs:1710-1711`) hardcodes `corp.credit_division(1, amount)` (1000 only).
                self.corps[to_id]["divisions_c"][1000] += amt_c
                return ch["balance_c"] / 100.0
            if to_id in self.chars:
                ch["balance_c"] -= amt_c
                self.chars[to_id]["balance_c"] += amt_c
                return ch["balance_c"] / 100.0
            raise ValueError("InvalidRecipient: %d" % to_id)
        if method == "GiveCashFromCorpAccount":
            corp = self.corps.get(ch["corporationID"])
            if not corp:
                raise ValueError("NoCorporation")
            if corp["ceoID"] != char_id:
                raise ValueError("CrpAccessDenied")
            # Shape 1 (`wallet_ledger.rs:94-95, 837-947`): 3-arg division-to-division `(1..=7, 1..=7, Real)`
            if (
                len(args) == 3
                and isinstance(args[0], int)
                and not isinstance(args[0], bool)
                and 1 <= args[0] <= 7
                and isinstance(args[2], float)
            ):
                from_div = int(args[0])
                to_div = int(args[1])
                if from_div == to_div or not (1 <= from_div <= 7) or not (1 <= to_div <= 7):
                    raise ValueError("InvalidTransferDivision")
                amt_c = pd.isk_to_cents(float(args[2]))
                if amt_c <= 0:
                    raise ValueError("InvalidArgument")
                from_key = 999 + from_div
                to_key = 999 + to_div
                if corp["divisions_c"][from_key] < amt_c:
                    raise ValueError("InsufficientDivisionFunds")
                corp["divisions_c"][from_key] -= amt_c
                if not self.inject_give_cash_from_corp_noop:
                    corp["divisions_c"][to_key] += amt_c
                return {
                    "fromDivisionID": from_div,
                    "toDivisionID": to_div,
                    "transferredISK": float(args[2]),
                }
            # Shape 2 (`wallet_ledger.rs:187-270`): V24 `(toID, amount, fromAccountKey, toAccountKey=..., reason=...)`
            to_id = int(args[0])
            amt_c = pd.isk_to_cents(float(args[1]))
            if amt_c <= 0:
                raise ValueError("InvalidArgument")
            from_key = int(kw["fromAccountKey"] if "fromAccountKey" in kw else args[2])
            if from_key not in corp["divisions_c"]:
                raise ValueError("InvalidAccountKey: %d" % from_key)
            if corp["divisions_c"][from_key] < amt_c:
                raise ValueError("NotEnoughMoney")
            to_key_raw = kw.get("toAccountKey", args[3] if len(args) > 3 else None)
            to_key = int(to_key_raw) if to_key_raw not in (None, 0) else None
            if to_id == corp["corporationID"]:
                if to_key is None or to_key not in corp["divisions_c"]:
                    raise ValueError("InvalidAccountKey: %r" % (to_key,))
                corp["divisions_c"][from_key] -= amt_c
                if not self.inject_give_cash_from_corp_noop:
                    corp["divisions_c"][to_key] += amt_c
            elif to_id in self.chars:
                corp["divisions_c"][from_key] -= amt_c
                self.chars[to_id]["balance_c"] += amt_c
            elif to_id in self.corps:
                corp["divisions_c"][from_key] -= amt_c
                self.corps[to_id]["divisions_c"][1000] += amt_c
            else:
                raise ValueError("InvalidRecipient: %d" % to_id)
            return None
        raise ValueError("Unimplemented account.%s" % method)

    def _handle_invbroker(self, char_id: int, method: str, args: Tuple[Any, ...]) -> Any:
        ch = self.chars[char_id]
        corp_id = ch["corporationID"]
        if method == "ListStationItems":
            st_id = int(args[0])
            rows = [
                dict(it)
                for it in self.items.values()
                if it["ownerID"] == char_id and it["locationID"] == st_id
            ]
            return rows
        if method == "MachoBindObject":
            loc_id = int(args[0])
            nested = args[1] if len(args) > 1 else None
            if nested and nested[0] == "List":
                list_args = nested[1] if len(nested) > 1 else ()
                flag_filter = int(list_args[0]) if list_args else None
                # Enforce real server docking rule on station binds
                if loc_id >= 60000000 and ch["stationID"] != loc_id:
                    raise ValueError(
                        "BoundObjectOwnershipViolation: Character %d is not docked at %d"
                        % (char_id, loc_id)
                    )
                if flag_filter == pp.CORP_DELIVERIES_FLAG_ID:
                    rows = [
                        dict(it)
                        for it in self.items.values()
                        if it["locationID"] == loc_id
                        and it["flagID"] == pp.CORP_DELIVERIES_FLAG_ID
                        and (it["ownerID"] == char_id or (corp_id in self.corps and it["ownerID"] == corp_id))
                    ]
                    return (("N=1:%d" % self._alloc()).encode("ascii"), rows)
                rows = [
                    dict(it)
                    for it in self.items.values()
                    if it["ownerID"] == char_id and it["locationID"] == loc_id
                ]
                return (("N=1:%d" % self._alloc()).encode("ascii"), rows)
            if nested and nested[0] == "Add":
                add_args = nested[1]
                item_id = int(add_args[0])
                dest_flag = int(add_args[2]) if len(add_args) > 2 else 5
                it = self.items.get(item_id)
                if not it or it["ownerID"] != char_id:
                    raise ValueError("ItemNotFound: %d" % item_id)
                if self.inject_bad_invbroker_add_reply:
                    return (("N=1:%d" % self._alloc()).encode("ascii"), None)
                it["locationID"] = loc_id
                it["flagID"] = dest_flag
                return (("N=1:%d" % self._alloc()).encode("ascii"), item_id)
            return (("N=1:%d" % self._alloc()).encode("ascii"), None)
        raise ValueError("Unimplemented invbroker.%s" % method)

    def _handle_dock_undock(self, char_id: int, method: str, args: Tuple[Any, ...]) -> Any:
        ch = self.chars[char_id]
        ship = self.items[ch["shipID"]]
        if method == "Undock":
            ch["stationID"] = None
            ship["locationID"] = ch["solarSystemID"]
            return {"undocked": True, "shipID": ch["shipID"]}
        if method == "Dock":
            st_id = int(args[0])
            ch["stationID"] = st_id
            ship["locationID"] = st_id
            return {"stationID": st_id}
        raise ValueError("Unimplemented station/ship.%s" % method)

    def _handle_beyonce(self, method: str) -> Any:
        if method == "MachoBindObject":
            return (("N=1:%d" % self._alloc()).encode("ascii"), None)
        return True

    def _handle_contracts(self, char_id: int, method: str, args: Tuple[Any, ...]) -> Any:
        ch = self.chars[char_id]
        if method == "CreateContract":
            spec = dict(args[0]) if args and isinstance(args[0], dict) else {}
            ctype = str(spec.get("type", "ItemExchange"))
            avail = str(spec.get("availability", "Public"))
            assignee_id = int(spec.get("assigneeID", 0) or 0)
            if assignee_id > 0 and avail == "Public":
                avail = "Personal"
            start_st = int(spec.get("startStationID") or ch["stationID"])
            end_st = int(spec.get("endStationID") or start_st)
            price_isk = float(spec.get("price", 0.0) or 0.0)
            reward_isk = float(spec.get("reward", 0.0) or 0.0)
            collat_isk = float(spec.get("collateral", 0.0) or 0.0)
            buyout_isk = collat_isk if ctype == "Auction" else 0.0
            eff_collat_isk = collat_isk if ctype == "Courier" else 0.0
            eff_price_isk = 0.0 if ctype == "Courier" else price_isk
            eff_reward_isk = reward_isk if ctype in ("Courier", "ItemExchange") else 0.0

            fees = pp.compute_contract_fees(
                ctype, avail, assignee_id=assignee_id, price_isk=eff_price_isk, collateral_isk=eff_collat_isk
            )
            upfront_c = pd.isk_to_cents(eff_reward_isk) + pd.isk_to_cents(fees["total_upfront_fee_isk"])
            if ch["balance_c"] < upfront_c:
                raise ValueError("InsufficientFunds")
            ch["balance_c"] -= upfront_c

            cid = self._alloc()
            item_ids = [int(i) for i in (spec.get("itemList") or [])]
            if not item_ids:
                raise ValueError("ContractRequiresItem")
            for iid in item_ids:
                it = self.items.get(iid)
                if not it or it["ownerID"] != char_id or it["locationID"] != start_st or it["flagID"] != 4:
                    raise ValueError("ContractItemOwnershipOrLocationInvalid: %d" % iid)
                it["locationID"] = cid
                it["flagID"] = 63  # Locked

            self.contracts[cid] = {
                "contractID": cid,
                "type": ctype,
                "availability": avail,
                "issuerID": char_id,
                "assigneeID": assignee_id,
                "acceptorID": None,
                "status": "Outstanding",
                "startStationID": start_st,
                "endStationID": end_st,
                "price_c": pd.isk_to_cents(eff_price_isk),
                "reward_c": pd.isk_to_cents(eff_reward_isk),
                "collateral_c": pd.isk_to_cents(eff_collat_isk),
                "buyout_c": pd.isk_to_cents(buyout_isk),
                "deposit_c": pd.isk_to_cents(fees["deposit_isk"]),
                "item_ids": item_ids,
                "current_bid_c": 0,
                "current_bidder_id": None,
                "current_bid_is_corp": False,
                "current_bid_div_key": None,
                "wrap_id": None,
            }
            self._emit(char_id, "OnContractCreated", cid)
            if assignee_id > 0:
                self._emit(assignee_id, "OnContractAssigned", cid)
            # Real server `CreatedContractsReply::single(cid).to_pyrep()` returns `[cid]`.
            return [cid]

        cid = int(args[0])
        c = self.contracts.get(cid)
        if not c:
            raise ValueError("ContractNotFound: %d" % cid)

        if method in ("GetContract", "GetContractInfo"):
            # Real server `ContractReply::to_pyrep()` encodes `"status"` as integer code `0..9` (`4` = Completed).
            status_code = (
                int(self.inject_non_completed_get_contract_status)
                if self.inject_non_completed_get_contract_status is not None
                else int(pp.CONTRACT_STATUS_NAME_TO_CODE[c["status"].lower()])
            )
            return {
                "contractID": cid,
                "type": c["type"],
                "status": status_code,
                "issuerID": c["issuerID"],
                "assigneeID": c["assigneeID"],
                "acceptorID": c["acceptorID"],
                "currentBidISK": c["current_bid_c"] / 100.0,
                "highestBidderID": c["current_bidder_id"],
            }

        if method == "AcceptContract":
            if c["status"] != "Outstanding":
                raise ValueError("InvalidContractState")
            if ch["stationID"] != c["startStationID"]:
                raise ValueError("MustBeDockedAtStartStation")
            req_c = c["price_c"] + c["collateral_c"]
            if ch["balance_c"] < req_c:
                raise ValueError("InsufficientFunds")
            ch["balance_c"] -= req_c
            if c["type"] == "ItemExchange":
                ch["balance_c"] += c["reward_c"]
                self.chars[c["issuerID"]]["balance_c"] += c["price_c"]
                if not self.inject_deposit_not_refunded:
                    self.chars[c["issuerID"]]["balance_c"] += c["deposit_c"]
                for iid in c["item_ids"]:
                    it = self.items[iid]
                    it["ownerID"] = char_id
                    it["locationID"] = c["startStationID"]
                    it["flagID"] = 4
                    if self.inject_dup_exchange_item:
                        dup_id = self._alloc()
                        dup_row = dict(it)
                        dup_row["itemID"] = dup_id
                        self.items[dup_id] = dup_row
                c["acceptorID"] = char_id
                c["status"] = "Completed"
                self._emit(c["issuerID"], "OnContractAccepted", cid)
                self._emit(c["issuerID"], "OnContractCompleted", cid)
                return {"contractID": cid, "status": "Completed"}
            if c["type"] == "Courier":
                if not self.inject_deposit_not_refunded:
                    self.chars[c["issuerID"]]["balance_c"] += c["deposit_c"]
                wrap_id = self._alloc()
                self.items[wrap_id] = {
                    "itemID": wrap_id,
                    "typeID": pp.PLASTIC_WRAP_TYPE_ID,
                    "ownerID": char_id,
                    "locationID": c["startStationID"],
                    "flagID": 4,
                    "quantity": 1,
                    "singleton": 1,
                }
                for iid in c["item_ids"]:
                    self.items[iid]["locationID"] = wrap_id
                    self.items[iid]["flagID"] = 63
                c["wrap_id"] = wrap_id
                c["acceptorID"] = char_id
                c["status"] = "InProgress"
                self._emit(c["issuerID"], "OnContractAccepted", cid)
                return {"contractID": cid, "status": "InProgress", "courierPackageID": wrap_id}
            raise ValueError("InvalidContractType")

        if method == "PlaceBid":
            if c["type"] != "Auction" or c["status"] != "Outstanding":
                raise ValueError("InvalidContractState")
            raw_bid_c = pd.isk_to_cents(float(args[1]))
            for_corp = bool(args[2]) if len(args) > 2 else False
            is_buyout = c["buyout_c"] > 0 and raw_bid_c >= c["buyout_c"]
            eff_bid_c = c["buyout_c"] if is_buyout else raw_bid_c
            if not is_buyout:
                if c["current_bidder_id"] is None:
                    if eff_bid_c < c["price_c"]:
                        raise ValueError("BidTooLow")
                else:
                    min_req_c = c["current_bid_c"] + max(c["current_bid_c"] // 20, 10000)
                    if eff_bid_c < min_req_c:
                        raise ValueError("BidTooLow")

            if for_corp:
                corp_id = ch["corporationID"]
                corp = self.corps.get(corp_id)
                if not corp:
                    raise ValueError("CrpAccessDenied: no player corp")
                div_key = int(ch["corp_account_key"])
                same_bucket = (
                    c["current_bidder_id"] == corp_id
                    and c["current_bid_is_corp"]
                    and (self.inject_eco109_bug or c["current_bid_div_key"] == div_key)
                )
                prev_self = c["current_bid_c"] if same_bucket else 0
                if corp["divisions_c"][div_key] + prev_self < eff_bid_c:
                    if self.inject_partial_rollback_on_eco109 and c["current_bid_div_key"] is not None:
                        # Simulate non-atomic error path that erroneously refunded D1 before failing!
                        corp["divisions_c"][c["current_bid_div_key"]] += c["current_bid_c"]
                    raise ValueError("InsufficientFunds: insufficient corporation ISK")
                # Refund previous bidder
                if c["current_bidder_id"] is not None:
                    if c["current_bid_is_corp"]:
                        prev_corp = self.corps[c["current_bidder_id"]]
                        refund_div = c["current_bid_div_key"]
                        if self.inject_wrong_origin_refund_div and refund_div != div_key:
                            refund_div = 1001 if refund_div != 1001 else 1000
                        prev_corp["divisions_c"][refund_div] += c["current_bid_c"]
                    else:
                        self.chars[c["current_bidder_id"]]["balance_c"] += c["current_bid_c"]
                # Debit active division
                if self.inject_eco109_bug:
                    # Simulates the pre-fix `.checked_sub(effective_bid).unwrap_or(0)` bug!
                    corp["divisions_c"][div_key] = max(0, corp["divisions_c"][div_key] - eff_bid_c)
                else:
                    if corp["divisions_c"][div_key] < eff_bid_c:
                        raise ValueError("InsufficientFunds: division balance below bid")
                    corp["divisions_c"][div_key] -= eff_bid_c
                bidder_entity = corp_id
                bid_div_record = div_key
            else:
                same_bucket = (c["current_bidder_id"] == char_id and not c["current_bid_is_corp"])
                prev_self = c["current_bid_c"] if same_bucket else 0
                if ch["balance_c"] + prev_self < eff_bid_c:
                    raise ValueError("InsufficientFunds")
                if c["current_bidder_id"] is not None:
                    if c["current_bid_is_corp"]:
                        self.corps[c["current_bidder_id"]]["divisions_c"][c["current_bid_div_key"]] += c["current_bid_c"]
                    else:
                        self.chars[c["current_bidder_id"]]["balance_c"] += c["current_bid_c"]
                ch["balance_c"] -= eff_bid_c
                bidder_entity = char_id
                bid_div_record = None

            c["current_bid_c"] = eff_bid_c
            c["current_bidder_id"] = bidder_entity
            c["current_bid_is_corp"] = for_corp
            c["current_bid_div_key"] = bid_div_record

            if is_buyout:
                self.chars[c["issuerID"]]["balance_c"] += eff_bid_c
                if not self.inject_deposit_not_refunded:
                    self.chars[c["issuerID"]]["balance_c"] += c["deposit_c"]
                win_flag = pp.CORP_DELIVERIES_FLAG_ID if (for_corp and not self.inject_eco112_wrong_delivery_flag) else 4
                for iid in c["item_ids"]:
                    it = self.items[iid]
                    it["ownerID"] = bidder_entity if not self.inject_eco112_wrong_delivery_flag else char_id
                    it["locationID"] = c["startStationID"]
                    it["flagID"] = win_flag
                c["acceptorID"] = bidder_entity
                c["status"] = "Completed"
                self._emit(c["issuerID"], "OnContractBuyout", cid)
                self._emit(c["issuerID"], "OnContractCompleted", cid)

            return {
                "contractID": cid,
                "status": c["status"],
                "currentBidISK": eff_bid_c / 100.0,
                "highestBidderID": char_id,
                "boughtOut": is_buyout,
            }

        if method == "CompleteContract":
            if c["status"] != "InProgress" or c["acceptorID"] != char_id:
                raise ValueError("InvalidContractState")
            if ch["stationID"] != c["endStationID"]:
                raise ValueError("CourierNotAtDestinationStation")
            ship = self.items[ch["shipID"]]
            if ship["locationID"] != c["endStationID"]:
                raise ValueError("DeliveryShipNotAtDestination")
            wrap_id = c["wrap_id"]
            wrap = self.items.get(wrap_id)
            if not wrap or wrap["locationID"] not in (ch["shipID"], c["endStationID"]):
                raise ValueError("CourierPackageMissing")
            deliver_st = c["startStationID"] if self.inject_courier_wrong_dest_station else c["endStationID"]
            for iid in c["item_ids"]:
                it = self.items[iid]
                it["ownerID"] = c["issuerID"]
                it["locationID"] = deliver_st
                it["flagID"] = 4
            if not self.inject_courier_orphan_wrap:
                self.items.pop(wrap_id, None)
            payout_c = c["reward_c"] if self.inject_courier_stuck_collateral else (c["collateral_c"] + c["reward_c"])
            ch["balance_c"] += payout_c
            c["status"] = "Completed"
            self._emit(c["issuerID"], "OnContractCompleted", cid)
            return {"contractID": cid, "status": "Completed", "totalPayoutISK": payout_c / 100.0}

        raise ValueError("Unimplemented contractProxy.%s" % method)

    def _handle_corp_registry(self, char_id: int, method: str, args: Tuple[Any, ...]) -> Any:
        ch = self.chars[char_id]
        if method == "SetAccountKey":
            key = int(args[0])
            if key not in pp.CORP_WALLET_ACCOUNT_KEYS:
                raise ValueError("InvalidAccountKey")
            old_key = int(ch["corp_account_key"])
            if old_key != key:
                if self.enforce_session_timers and self.session_timer_active.get(char_id, False):
                    raise ValueError("SessionChangeInProgress")
                ch["corp_account_key"] = key
                self.session_timer_active[char_id] = True
            self._emit(char_id, "OnSessionChanged", {"corpAccountKey": key})
            return None

        if method == "AddCorporation":
            if self.enforce_session_timers and self.session_timer_active.get(char_id, False):
                raise ValueError("SessionChangeInProgress")
            cur_corp = self.corps.get(ch["corporationID"])
            if cur_corp is not None and cur_corp["ceoID"] == char_id:
                raise ValueError("AlreadyCEO")
            if ch["skills"].get(pp.CORP_MGMT_SKILL_TYPE_ID, 0) < 1:
                raise ValueError("MissingCorporationManagementSkill")
            if ch["stationID"] is None:
                raise ValueError("MustBeDocked")
            name = str(args[0]).strip()
            ticker = str(args[1]).strip()
            reg_c = pd.isk_to_cents(pp.CORP_REGISTRATION_FEE_ISK)
            if ch["balance_c"] < reg_c:
                raise ValueError("InsufficientFunds")
            ch["balance_c"] -= reg_c
            corp_id = self._alloc()
            self.corps[corp_id] = {
                "corporationID": corp_id,
                "corporationName": name,
                "ticker": ticker,
                "ceoID": char_id,
                "members": {char_id},
                "divisions_c": {k: 0 for k in pp.CORP_WALLET_ACCOUNT_KEYS},
                "shares": {corp_id: pp.DEFAULT_INITIAL_CORP_SHARES},
                "offices": {},
                "ads": {},
                "applications": {},
                "vote_cases": {},
                "ballots": {},
            }
            ch["corporationID"] = corp_id
            ch["corp_account_key"] = 1000
            self.session_timer_active[char_id] = True
            self._emit(char_id, "OnCorporationChanged", corp_id)
            return {"corporationID": corp_id, "corporationName": name, "ticker": ticker, "ceoID": char_id}

        if method == "GetCorporation":
            cid = int(args[0]) if args else ch["corporationID"]
            corp = self.corps.get(cid)
            if not corp:
                raise ValueError("CorporationNotFound")
            # Real server `CorpInfoReply::into_util_row()` (`fleet_social_corps.rs:980-1046`)
            # emits `PyRep::Object { type_name: "util.Row", args: Tuple([List(header), List(line)]) }`
            # with NO `members` column; `evomu_bridge.from_pyrep_json` hydrates this as
            # `LocalKeyVal({"__klass__": "util.Row", "type_name": "util.Row", "args": (header, line)})`.
            row_fields = [
                ("ceoID", corp["ceoID"]),
                ("corporationID", cid),
                ("corporationName", corp["corporationName"]),
                ("creatorID", corp["ceoID"]),
                ("memberCount", len(corp["members"])),
                ("shares", pp.DEFAULT_INITIAL_CORP_SHARES),
                ("ticker", corp["ticker"]),
                ("tickerName", corp["ticker"]),
            ]
            pyrep_node = {
                "$py": "Object",
                "val": {
                    "type_name": "util.Row",
                    "args": {
                        "$py": "Tuple",
                        "val": [
                            {"$py": "List", "val": [evomu_bridge.to_pyrep_json(k) for k, _ in row_fields]},
                            {"$py": "List", "val": [evomu_bridge.to_pyrep_json(v) for _, v in row_fields]},
                        ],
                    },
                },
            }
            return evomu_bridge.from_pyrep_json(pyrep_node)

        if method == "GetMembers":
            cid = int(args[0]) if args else ch["corporationID"]
            corp = self.corps.get(cid)
            if not corp:
                raise ValueError("CorporationNotFound")
            # Real server `handle_get_members_rpc` (`fleet_social_corps.rs:530-546`) returns
            # `PyRep::rowset(MEMBER_COLS, rows)` -> `evomu_bridge.LocalRowset`.
            cols = [
                "characterID", "name", "role", "title", "corporationID", "locationID",
                "shipTypeID", "logonDateTime", "roles", "grantableRoles",
                "rolesAtHQ", "grantableRolesAtHQ", "rolesAtBase", "grantableRolesAtBase",
                "rolesAtOther", "grantableRolesAtOther", "titleMask", "baseID",
                "startDateTime", "accountKey", "divisionID", "squadronID",
                "blockRoles", "blocksRoles",
            ]
            member_ids = sorted(corp["members"])
            if self.inject_missing_member_in_get_members:
                member_ids = [mid for mid in member_ids if mid == corp["ceoID"]]
            rows: List[List[Any]] = []
            for mid in member_ids:
                mch = self.chars[mid]
                rows.append([
                    mid, mch["characterName"], 1 if mid == corp["ceoID"] else 0,
                    "CEO" if mid == corp["ceoID"] else "", cid, mch["solarSystemID"],
                    587, 0, 1 if mid == corp["ceoID"] else 0, 0,
                    0, 0, 0, 0, 0, 0, 0, mch["stationID"], 0, mch["corp_account_key"],
                    0, 0, 0, 0,
                ])
            return evomu_bridge.LocalRowset(cols, rows)

        if method == "InsertApplication":
            cid = int(args[0])
            msg = str(args[1]) if len(args) > 1 else ""
            corp = self.corps.get(cid)
            if not corp:
                raise ValueError("CorporationNotFound")
            app_id = self._alloc()
            corp["applications"][app_id] = {
                "applicationID": app_id,
                "corporationID": cid,
                "characterID": char_id,
                "message": msg,
                "status": "Applied",
            }
            self._emit(char_id, "OnCorporationApplicationChanged", cid, char_id, app_id, {})
            self._emit(corp["ceoID"], "OnCorporationApplicationChanged", cid, char_id, app_id, {})
            return {"applicationID": app_id, "status": "Applied"}

        if method == "UpdateApplicationOffer":
            app_id = int(args[0])
            action = str(args[1]) if len(args) > 1 else "Accepted"
            target_corp = None
            target_app = None
            for corp in self.corps.values():
                if app_id in corp["applications"]:
                    target_corp = corp
                    target_app = corp["applications"][app_id]
                    break
            if not target_corp or not target_app:
                raise ValueError("ApplicationNotFound")
            if target_corp["ceoID"] != char_id:
                raise ValueError("CorpRoleDenied")
            target_app["status"] = action
            if action.lower() == "accepted":
                applicant_id = target_app["characterID"]
                target_corp["members"].add(applicant_id)
                self.chars[applicant_id]["corporationID"] = target_corp["corporationID"]
            return {"applicationID": app_id, "status": target_app["status"]}

        if method == "MoveCompanyShares":
            cid = int(args[0])
            to_id = int(args[1])
            qty = int(args[2])
            corp = self.corps.get(cid)
            if not corp or corp["ceoID"] != char_id:
                raise ValueError("CorpRoleDenied")
            if qty <= 0 or corp["shares"].get(cid, 0) < qty:
                raise ValueError("InsufficientShares")
            debit_qty = max(0, qty - 50) if self.inject_corp_share_mint_bug else qty
            corp["shares"][cid] -= debit_qty
            corp["shares"][to_id] = corp["shares"].get(to_id, 0) + qty
            self._emit(char_id, "OnShareChange", to_id, cid)
            return {"corporationID": cid, "targetID": to_id, "shares": corp["shares"][to_id]}

        if method == "GetSharesByShareholder":
            req_corp = bool(args[0]) if args else False
            cid = ch["corporationID"]
            corp = self.corps.get(cid)
            if not corp:
                return _FakeRowset(["shareholderID", "corporationID", "shares"], [])
            target = cid if req_corp else char_id
            cnt = corp["shares"].get(target, 0)
            lines = [[target, cid, cnt]] if cnt > 0 else []
            return _FakeRowset(["shareholderID", "corporationID", "shares"], lines)

        raise ValueError("Unimplemented corpRegistry.%s" % method)

    def _handle_office_manager(self, char_id: int, method: str, args: Tuple[Any, ...]) -> Any:
        ch = self.chars[char_id]
        corp = self.corps.get(ch["corporationID"])
        if not corp:
            raise ValueError("CorporationNotFound")
        if method == "GetPriceQuote":
            return float(self.office_quote_isk)
        if method == "RentOffice":
            st_id = int(args[0])
            if ch["stationID"] != st_id:
                raise ValueError("NotDockedAtStation")
            fee_c = pd.isk_to_cents(self.office_quote_isk)
            div_key = int(ch["corp_account_key"])
            if corp["divisions_c"][div_key] < fee_c:
                raise ValueError("NotEnoughISK")
            corp["divisions_c"][div_key] -= fee_c
            office_id = self._alloc()
            corp["offices"][office_id] = {
                "officeID": office_id,
                "officeFolderID": office_id,
                "stationID": st_id,
                "corporationID": corp["corporationID"],
                "typeID": pp.OFFICE_TYPE_ID,
            }
            self._emit(char_id, "OnOfficeRentalChange", corp["corporationID"], office_id)
            return {
                "officeID": office_id,
                "officeFolderID": office_id,
                "stationID": st_id,
                "corporationID": corp["corporationID"],
                "cost": self.office_quote_isk,
            }
        if method == "GetMyCorporationsOffices":
            return list(corp["offices"].values())
        raise ValueError("Unimplemented officeManager.%s" % method)

    def _handle_corp_rec(self, char_id: int, method: str, args: Tuple[Any, ...]) -> Any:
        ch = self.chars[char_id]
        corp = self.corps.get(ch["corporationID"])
        if not corp:
            raise ValueError("CorporationNotFound")
        if method == "CreateRecruitmentAd":
            title = str(args[0])
            desc = str(args[1]) if len(args) > 1 else ""
            type_mask = int(args[2]) if len(args) > 2 else 7
            fee_isk = 100000.0 if self.inject_wrong_ad_fee else pp.CORP_RECRUITMENT_AD_FEE_ISK
            fee_c = pd.isk_to_cents(fee_isk)
            div_key = int(ch["corp_account_key"])
            if corp["divisions_c"][div_key] < fee_c:
                raise ValueError("NotEnoughISK")
            corp["divisions_c"][div_key] -= fee_c
            ad_id = self._alloc()
            corp["ads"][ad_id] = {
                "adID": ad_id,
                "corporationID": corp["corporationID"],
                "title": title,
                "description": desc,
                "typeMask": type_mask,
            }
            self._emit(char_id, "OnCorporationRecruitmentAdChanged")
            return dict(corp["ads"][ad_id])
        if method == "GetRecruitmentAdsForCorporation":
            return list(corp["ads"].values())
        raise ValueError("Unimplemented corpRecProxy.%s" % method)

    def _handle_vote_manager(self, char_id: int, method: str, args: Tuple[Any, ...]) -> Any:
        ch = self.chars[char_id]
        corp = self.corps.get(ch["corporationID"])
        if not corp:
            raise ValueError("CorporationNotFound")
        if method == "InsertVoteCase":
            cid = int(args[0])
            if cid != corp["corporationID"] or corp["ceoID"] != char_id:
                raise ValueError("CorpRoleDenied")
            title = str(args[1])
            desc = str(args[2])
            vtype = int(args[3])
            opts = list(args[4]) if len(args) > 4 else []
            vc_id = self._alloc()
            corp["vote_cases"][vc_id] = {
                "voteCaseID": vc_id,
                "corporationID": cid,
                "voteCaseText": title,
                "description": desc,
                "voteType": vtype,
                "options": opts,
            }
            self._emit(char_id, "OnVoteCaseChanged", cid, vc_id)
            return {"voteCaseID": vc_id, "voteType": vtype, "parameter": 1}
        if method == "GetVoteCasesByCorporation":
            open_lines = [
                [vc["voteCaseID"], vc["voteType"], vc["corporationID"], vc["voteCaseText"]]
                for vc in corp["vote_cases"].values()
            ]
            # Exact V24 `{2: CRowset(open), 1: CRowset(closed)}` wire shape!
            return {
                2: _FakeRowset(["voteCaseID", "voteType", "corporationID", "voteCaseText"], open_lines),
                1: _FakeRowset(["voteCaseID", "voteType", "corporationID", "voteCaseText"], []),
            }
        if method == "InsertVote":
            cid = int(args[0])
            vc_id = int(args[1])
            opt_id = int(args[2])
            if cid != corp["corporationID"] or vc_id not in corp["vote_cases"]:
                raise ValueError("VoteCaseNotFound")
            weight = int(corp["shares"].get(char_id, 0))
            if weight <= 0:
                raise ValueError("CorpAccessDenied: Only corporation shareholders with > 0 shares may vote")
            if self.inject_wrong_ballot_weight and char_id == 90000002:
                weight += 15
            corp["ballots"][(vc_id, char_id)] = {
                "characterID": char_id,
                "voteCaseID": vc_id,
                "optionID": opt_id,
                "weight": weight,
            }
            self._emit(char_id, "OnVoteCast", cid, vc_id)
            return {"voteCaseID": vc_id, "optionID": opt_id, "weight": weight}
        if method == "GetVotes":
            vc_id = int(args[1]) if len(args) > 1 else int(args[0])
            if self.inject_empty_votes_query:
                return _FakeRowset(["characterID", "voteCaseID", "optionID", "weight"], [])
            lines = [
                [
                    b["characterID"],
                    b["voteCaseID"],
                    b["optionID"],
                    b["weight"] + (25 if (self.inject_corrupt_get_votes_weight and b["characterID"] == 90000002) else 0),
                ]
                for (b_vc, _), b in corp["ballots"].items()
                if b_vc == vc_id
            ]
            return _FakeRowset(["characterID", "voteCaseID", "optionID", "weight"], lines)
        raise ValueError("Unimplemented voteManager.%s" % method)


# ---------------------------------------------------------------------------
# Test Cases
# ---------------------------------------------------------------------------


class TestProbeSpecsAndValidation(unittest.TestCase):
    def test_probe_12_and_13_specs_pass_playtester_validation(self) -> None:
        self.assertTrue(os.path.isfile(pp.PROBE_12_SPEC_PATH))
        self.assertTrue(os.path.isfile(pp.PROBE_13_SPEC_PATH))

        spec12 = pp.load_probe_spec(pp.PROBE_12_SPEC_PATH)
        val12 = pp.validate_probe_spec(spec12, run_playtester_validator=True)
        self.assertEqual(val12["id"], "contracts_exchange_auction_courier_2p")
        self.assertEqual(val12["probe_number"], 12)
        self.assertIn(1478, val12["related_issues"])
        # Also test direct playtester.load_scenario_file compatibility
        from pathlib import Path
        pt12 = playtester.load_scenario_file(Path(pp.PROBE_12_SPEC_PATH))
        self.assertEqual(pt12["id"], "contracts_exchange_auction_courier_2p")

        # Verify ECO-109 precondition holds in declarative Probe 12 config
        c_cfg = spec12["probe_config"]["corp_multidiv_auction_eco109"]
        self.assertLess(c_cfg["division_2_initial_isk"], c_cfg["insufficient_rebid_isk"])
        self.assertGreaterEqual(
            c_cfg["division_2_initial_isk"] + c_cfg["first_corp_bid_isk"],
            c_cfg["insufficient_rebid_isk"],
        )
        self.assertEqual(c_cfg["expected_delivery_flag"], pp.CORP_DELIVERIES_FLAG_ID)
        # Verify 1-jump courier stations are distinct (Jita -> Perimeter) and GM transit matches spec
        cour_cfg = spec12["probe_config"]["courier_1jump"]
        self.assertEqual(cour_cfg["start_station_id"], pp.JITA_STATION_ID)
        self.assertEqual(cour_cfg["end_station_id"], pp.PERIMETER_STATION_ID)
        self.assertEqual(cour_cfg["end_system_id"], pp.PERIMETER_SYSTEM_ID)
        self.assertTrue(cour_cfg["allow_gm_courier_travel"])

        # P1-4: Verify NO GM slash_command or clear_timers step is assigned to non-GM actor "partner"
        self.assertFalse(spec12["starting_state"]["partner"]["is_gm"])
        for step in spec12["steps"]:
            act_type = step.get("action", {}).get("type", "")
            if act_type in ("slash_command", "clear_timers"):
                self.assertEqual(
                    step.get("actor"),
                    "primary",
                    "GM/time-control step %s must use GM primary actor, got %r"
                    % (step.get("id"), step.get("actor")),
                )

        # P1-4: Verify Probe 12 explicitly declares partner corp/division setup, inter-SetAccountKey
        # timer clears, the negative InsufficientFunds step (no_error_reply: false), and GM /tr transit.
        steps12_by_id = {s["id"]: s for s in spec12["steps"]}
        self.assertIn("setup_grant_partner_corp_management_skill", steps12_by_id)
        setup_corp_step = steps12_by_id["setup_partner_player_corp_and_divisions"]
        self.assertTrue(setup_corp_step["setup"])
        self.assertEqual(
            setup_corp_step["checks"]["rpc_sent"],
            [
                {"name": "corpRegistry.AddCorporation", "min_count": 1, "require_ok": True},
                {"name": "account.GiveCash", "min_count": 1, "require_ok": True},
                {"name": "account.GiveCashFromCorpAccount", "min_count": 2, "require_ok": True},
            ],
        )
        for tc_id in (
            "tc_clear_timers_before_partner_corp_setup",
            "tc_clear_timers_before_corp_multidiv",
            "tc_clear_timers_before_corp_div2_eco109",
            "tc_clear_timers_before_corp_div3_rebid",
            "tc_clear_timers_restore_corp_div1",
            "tc_clear_timers_courier_transit_and_dock",
        ):
            self.assertIn(tc_id, steps12_by_id)
            self.assertTrue(steps12_by_id[tc_id]["time_control"])
        neg_step = steps12_by_id["phase_12c_2_corp_div2_eco109_insufficient_rebid"]
        self.assertFalse(neg_step["checks"]["no_error_reply"])
        self.assertEqual(neg_step["expected_error_code"], c_cfg["expected_rejection_code"])
        self.assertEqual(neg_step["expected_error_code"], "InsufficientFunds")
        self.assertEqual(neg_step["expected_error_rpc"], "contractProxy.PlaceBid")
        gm_tr_step = steps12_by_id["setup_courier_1jump_gm_transit_jita_to_perimeter"]
        self.assertTrue(gm_tr_step["setup"])
        self.assertEqual(gm_tr_step["actor"], "primary")
        self.assertIn("/tr 90000002 60003754", gm_tr_step["action"]["command"])
        cour_done_step = steps12_by_id["phase_12d_2_courier_dock_and_complete_at_perimeter"]
        self.assertEqual(cour_done_step["actor"], "partner")
        self.assertNotIn("notification_received", cour_done_step["checks"])
        cour_notify_step = steps12_by_id["phase_12d_3_primary_receives_courier_completed_notification"]
        self.assertEqual(cour_notify_step["actor"], "primary")
        self.assertEqual(cour_notify_step["checks"]["notification_received"], ["OnContractCompleted"])

        spec13 = pp.load_probe_spec(pp.PROBE_13_SPEC_PATH)
        val13 = pp.validate_probe_spec(spec13, run_playtester_validator=True)
        self.assertEqual(val13["id"], "corp_founding_office_ad_and_shareholder_vote")
        self.assertEqual(val13["probe_number"], 13)
        pt13 = playtester.load_scenario_file(Path(pp.PROBE_13_SPEC_PATH))
        self.assertEqual(pt13["id"], "corp_founding_office_ad_and_shareholder_vote")
        sh_cfg = spec13["probe_config"]["shares"]
        self.assertEqual(sh_cfg["founder_grant"] + sh_cfg["partner_grant"], sh_cfg["initial_total"])
        for step in spec13["steps"]:
            act_type = step.get("action", {}).get("type", "")
            if act_type in ("slash_command", "clear_timers"):
                self.assertEqual(step.get("actor"), "primary")

    def test_validate_probe_spec_rejects_malformed_and_undeclared_gm_specs(self) -> None:
        with self.assertRaises(ValueError):
            pp.validate_probe_spec({"id": "", "probe_number": 12, "probe_config": {}, "steps": []})
        with self.assertRaises(ValueError):
            pp.validate_probe_spec({"id": "bad_num", "probe_number": True, "probe_config": {}, "steps": [{"id": "s1", "action": {"type": "wait"}}]})
        bad_gm = {
            "id": "bad_gm_probe",
            "probe_number": 99,
            "probe_config": {},
            "steps": [
                {"id": "sneaky_gm", "action": {"type": "slash_command", "command": "/giveisk 90000001 1000"}},
            ],
        }
        with self.assertRaises(playtester.ScenarioValidationError):
            pp.validate_probe_spec(bad_gm, run_playtester_validator=True)

    def test_cli_validate_only_succeeds(self) -> None:
        rc = pp.main(["--probe", "all", "--validate-only"])
        self.assertEqual(rc, 0)

    def test_probe_12_and_13_step_checks_evaluate_cleanly_in_playtester(self) -> None:
        spec12 = pp.load_probe_spec(pp.PROBE_12_SPEC_PATH)
        by12 = {s["id"]: s for s in spec12["steps"]}

        # Step Setup 12C (P1-R2-1): Partner corp founding + Master Wallet GiveCash + 2x GiveCashFromCorpAccount
        setup_corp_chk = by12["setup_partner_player_corp_and_divisions"]["checks"]
        fr_setup_corp_ok = {
            "action_ok": True,
            "flight_recorder": {
                "macho_calls": [
                    {"service": "corpRegistry", "method": "AddCorporation", "status": "OK"},
                    {"service": "account", "method": "GiveCash", "status": "OK"},
                    {"service": "account", "method": "GiveCashFromCorpAccount", "status": "OK"},
                    {"service": "account", "method": "GiveCashFromCorpAccount", "status": "OK"},
                ],
                "scatters_observed": [],
                "log_exceptions": [],
                "quasar_errors": [],
                "macho_exceptions": [],
            },
        }
        ok_sc, fk_sc, msg_sc = playtester.evaluate_scenario_checks(setup_corp_chk, {}, {}, fr_setup_corp_ok)
        self.assertTrue(ok_sc, (fk_sc, msg_sc))
        # Must fail when GiveCashFromCorpAccount count < 2 (including 1 call or GiveCash alone / 0 calls)
        for bad_count in (0, 1):
            fr_sc_few = copy.deepcopy(fr_setup_corp_ok)
            base_calls = [
                c for c in fr_sc_few["flight_recorder"]["macho_calls"]
                if c["method"] != "GiveCashFromCorpAccount"
            ]
            fr_sc_few["flight_recorder"]["macho_calls"] = base_calls + [
                {"service": "account", "method": "GiveCashFromCorpAccount", "status": "OK"}
                for _ in range(bad_count)
            ]
            ok_few, fk_few, _ = playtester.evaluate_scenario_checks(setup_corp_chk, {}, {}, fr_sc_few)
            self.assertFalse(ok_few, "Expected failure when GiveCashFromCorpAccount count=%d" % bad_count)
            self.assertEqual(fk_few, "rpc_sent")
        # Must also fail when one of the two GiveCashFromCorpAccount calls returned ERR (require_ok: true)
        fr_sc_err = copy.deepcopy(fr_setup_corp_ok)
        fr_sc_err["flight_recorder"]["macho_calls"][-1]["status"] = "ERR"
        fr_sc_err["flight_recorder"]["macho_exceptions"].append(
            {"service": "account", "method": "GiveCashFromCorpAccount", "error": "InvalidAccountKey"}
        )
        ok_sc_err, fk_sc_err, _ = playtester.evaluate_scenario_checks(setup_corp_chk, {}, {}, fr_sc_err)
        self.assertFalse(ok_sc_err)
        self.assertIn(fk_sc_err, ("no_error_reply", "rpc_sent"))

        # Step 12C.1: Opening D1 corp bid (no_error_reply: true)
        eco1_chk = by12["phase_12c_1_corp_div1_opening_bid"]["checks"]
        fr_eco1_ok = {
            "action_ok": True,
            "flight_recorder": {
                "macho_calls": [
                    {"service": "contractProxy", "method": "CreateContract", "status": "OK"},
                    {"service": "corpRegistry", "method": "SetAccountKey", "status": "OK"},
                    {"service": "contractProxy", "method": "PlaceBid", "status": "OK"},
                ],
                "scatters_observed": ["OnContractCreated"],
                "log_exceptions": [],
                "quasar_errors": [],
                "macho_exceptions": [],
            },
        }
        ok12_1, fk12_1, msg12_1 = playtester.evaluate_scenario_checks(eco1_chk, {}, {}, fr_eco1_ok)
        self.assertTrue(ok12_1, (fk12_1, msg12_1))

        # Step 12C.2 (P1-4): Intentional InsufficientFunds rejection on underfunded Division 2 (1001)
        # MUST pass with the REAL ERR PlaceBid call and macho_exceptions entry!
        eco2_chk = by12["phase_12c_2_corp_div2_eco109_insufficient_rebid"]["checks"]
        fr_eco2_reject = {
            "action_ok": True,
            "flight_recorder": {
                "macho_calls": [
                    {"service": "corpRegistry", "method": "SetAccountKey", "status": "OK"},
                    {
                        "service": "contractProxy",
                        "method": "PlaceBid",
                        "status": "ERR",
                        "error": "InsufficientFunds",
                    },
                ],
                "scatters_observed": [],
                "log_exceptions": [],
                "quasar_errors": [],
                "macho_exceptions": [
                    {
                        "service": "contractProxy",
                        "method": "PlaceBid",
                        "error": "InsufficientFunds",
                    }
                ],
            },
        }
        ok12_2, fk12_2, msg12_2 = playtester.evaluate_scenario_checks(eco2_chk, {}, {}, fr_eco2_reject)
        self.assertTrue(ok12_2, (fk12_2, msg12_2))
        # The same ERR PlaceBid fails on a no_error_reply=True step (confirming no_error_reply still enforces).
        fr_eco1_with_err = copy.deepcopy(fr_eco1_ok)
        fr_eco1_with_err["flight_recorder"]["macho_calls"].append(
            {"service": "contractProxy", "method": "PlaceBid", "status": "ERR", "error": "InsufficientFunds"}
        )
        fr_eco1_with_err["flight_recorder"]["macho_exceptions"].append(
            {"service": "contractProxy", "method": "PlaceBid", "error": "InsufficientFunds"}
        )
        ok12_err, fk12_err, _ = playtester.evaluate_scenario_checks(eco1_chk, {}, {}, fr_eco1_with_err)
        self.assertFalse(ok12_err)
        self.assertEqual(fk12_err, "no_error_reply")
        # Even on step 12C.2, SetAccountKey failing (require_ok: true) or missing fails rpc_sent!
        fr_eco2_bad_sak = copy.deepcopy(fr_eco2_reject)
        fr_eco2_bad_sak["flight_recorder"]["macho_calls"][0]["status"] = "ERR"
        ok12_2b, fk12_2b, _ = playtester.evaluate_scenario_checks(eco2_chk, {}, {}, fr_eco2_bad_sak)
        self.assertFalse(ok12_2b)
        self.assertEqual(fk12_2b, "rpc_sent")

        # Step 12C.3: Valid D3 cross-div re-bid + buyout (no_error_reply: true)
        eco3_chk = by12["phase_12c_3_corp_div3_rebid_and_buyout"]["checks"]
        fr_eco3_ok = {
            "action_ok": True,
            "flight_recorder": {
                "macho_calls": [
                    {"service": "corpRegistry", "method": "SetAccountKey", "status": "OK"},
                    {"service": "contractProxy", "method": "PlaceBid", "status": "OK"},
                    {"service": "contractProxy", "method": "PlaceBid", "status": "OK"},
                ],
                "scatters_observed": ["OnContractBuyout", "OnContractCompleted"],
                "log_exceptions": [],
                "quasar_errors": [],
                "macho_exceptions": [],
            },
        }
        ok12_3, fk12_3, msg12_3 = playtester.evaluate_scenario_checks(eco3_chk, {}, {}, fr_eco3_ok)
        self.assertTrue(ok12_3, (fk12_3, msg12_3))
        fr_eco3_bad = copy.deepcopy(fr_eco3_ok)
        fr_eco3_bad["flight_recorder"]["macho_calls"] = [
            c for c in fr_eco3_bad["flight_recorder"]["macho_calls"] if c["method"] != "SetAccountKey"
        ]
        ok12_b, fk12_b, _ = playtester.evaluate_scenario_checks(eco3_chk, {}, {}, fr_eco3_bad)
        self.assertFalse(ok12_b)
        self.assertEqual(fk12_b, "rpc_sent")

        # Step 12D.2 (partner CompleteContract) & 12D.3 (primary OnContractCompleted)
        cour_done_chk = by12["phase_12d_2_courier_dock_and_complete_at_perimeter"]["checks"]
        fr_cour_done = {
            "action_ok": True,
            "flight_recorder": {
                "macho_calls": [
                    {"service": "contractProxy", "method": "CompleteContract", "status": "OK"},
                ],
                "scatters_observed": [],
                "log_exceptions": [],
                "quasar_errors": [],
                "macho_exceptions": [],
            },
        }
        ok_cd, fk_cd, msg_cd = playtester.evaluate_scenario_checks(cour_done_chk, {}, {}, fr_cour_done)
        self.assertTrue(ok_cd, (fk_cd, msg_cd))

        cour_notify_chk = by12["phase_12d_3_primary_receives_courier_completed_notification"]["checks"]
        fr_cour_notify_ok = {
            "action_ok": True,
            "flight_recorder": {
                "macho_calls": [],
                "scatters_observed": ["OnContractCompleted"],
                "log_exceptions": [],
                "quasar_errors": [],
                "macho_exceptions": [],
            },
        }
        ok_cn, fk_cn, msg_cn = playtester.evaluate_scenario_checks(cour_notify_chk, {}, {}, fr_cour_notify_ok)
        self.assertTrue(ok_cn, (fk_cn, msg_cn))
        fr_cour_notify_bad = copy.deepcopy(fr_cour_notify_ok)
        fr_cour_notify_bad["flight_recorder"]["scatters_observed"] = []
        ok_cnb, fk_cnb, _ = playtester.evaluate_scenario_checks(cour_notify_chk, {}, {}, fr_cour_notify_bad)
        self.assertFalse(ok_cnb)
        self.assertEqual(fk_cnb, "notification_received")

        spec13 = pp.load_probe_spec(pp.PROBE_13_SPEC_PATH)
        by13 = {s["id"]: s for s in spec13["steps"]}
        app_chk = by13["phase_13d_partner_apply_and_ceo_accept"]["checks"]
        fr_app_ok = {
            "action_ok": True,
            "flight_recorder": {
                "macho_calls": [
                    {"service": "corpRegistry", "method": "InsertApplication", "status": "OK"},
                    {"service": "corpRegistry", "method": "UpdateApplicationOffer", "status": "OK"},
                    {"service": "corpRegistry", "method": "GetCorporation", "status": "OK"},
                    {"service": "corpRegistry", "method": "GetMembers", "status": "OK"},
                ],
                "scatters_observed": ["OnCorporationApplicationChanged"],
                "log_exceptions": [],
                "quasar_errors": [],
                "macho_exceptions": [],
            },
        }
        ok13_app, fk13_app, msg13_app = playtester.evaluate_scenario_checks(app_chk, {}, {}, fr_app_ok)
        self.assertTrue(ok13_app, (fk13_app, msg13_app))

        vote_chk = by13["phase_13e_distribute_shares_and_shareholder_vote"]["checks"]
        fr_vote_ok = {
            "action_ok": True,
            "flight_recorder": {
                "macho_calls": [
                    {"service": "corpRegistry", "method": "MoveCompanyShares", "status": "OK"},
                    {"service": "corpRegistry", "method": "MoveCompanyShares", "status": "OK"},
                    {"service": "voteManager", "method": "InsertVoteCase", "status": "OK"},
                    {"service": "voteManager", "method": "InsertVote", "status": "OK"},
                    {"service": "voteManager", "method": "InsertVote", "status": "OK"},
                ],
                "scatters_observed": ["OnVoteCaseChanged", "OnVoteCast"],
                "log_exceptions": [],
                "quasar_errors": [],
                "macho_exceptions": [],
            },
        }
        ok13, fk13, msg13 = playtester.evaluate_scenario_checks(vote_chk, {}, {}, fr_vote_ok)
        self.assertTrue(ok13, (fk13, msg13))
        # Missing OnVoteCast fails notification_received
        fr_vote_bad = copy.deepcopy(fr_vote_ok)
        fr_vote_bad["flight_recorder"]["scatters_observed"] = ["OnVoteCaseChanged"]
        ok13_b, fk13_b, _ = playtester.evaluate_scenario_checks(vote_chk, {}, {}, fr_vote_bad)
        self.assertFalse(ok13_b)
        self.assertEqual(fk13_b, "notification_received")


class TestFeeScheduleAndOracles(unittest.TestCase):
    def test_contract_fee_schedule_matches_server(self) -> None:
        priv_ex = pp.compute_contract_fees("ItemExchange", "Personal", assignee_id=90000002, price_isk=120000.0)
        self.assertFalse(priv_ex["is_public"])
        self.assertAlmostEqual(priv_ex["broker_fee_isk"], 10000.0)
        self.assertAlmostEqual(priv_ex["deposit_isk"], 0.0)

        pub_auc = pp.compute_contract_fees("Auction", "Public", assignee_id=0, price_isk=200000.0, collateral_isk=600000.0)
        self.assertTrue(pub_auc["is_public"])
        self.assertAlmostEqual(pub_auc["broker_fee_isk"], 10000.0)
        self.assertAlmostEqual(pub_auc["deposit_isk"], 100000.0)

        big_pub_ex = pp.compute_contract_fees("ItemExchange", "Public", assignee_id=0, price_isk=20000000.0)
        self.assertAlmostEqual(big_pub_ex["broker_fee_isk"], 200000.0)
        self.assertAlmostEqual(big_pub_ex["deposit_isk"], 200000.0)

        pub_cour = pp.compute_contract_fees("Courier", "Public", assignee_id=0, price_isk=0.0, collateral_isk=50000000.0)
        self.assertAlmostEqual(pub_cour["broker_fee_isk"], 10000.0)
        self.assertAlmostEqual(pub_cour["deposit_isk"], 500000.0)

        self.assertAlmostEqual(pp.compute_auction_min_next_bid_isk(200000.0), 210000.0)
        self.assertAlmostEqual(pp.compute_auction_min_next_bid_isk(500.0), 600.0)

        with self.assertRaises(ValueError):
            pp.compute_contract_fees("Loan", "Public")
        with self.assertRaises(ValueError):
            pp.compute_contract_fees("Auction", "public")  # ECO-111 case-sensitive closed enum
        with self.assertRaises(ValueError):
            pp.compute_contract_fees("Auction", "Public", price_isk=-1.0)

    def test_dual_wallet_and_collateral_oracle_positive_and_negative_mutations(self) -> None:
        a_before = {
            "isk": 1000000.0,
            "items_by_type": {34: 150},
            "items_by_id": {11: {"type_id": 34, "qty": 150, "singleton": False}},
            "items_by_location": {60003760: {34: 150}, 60003754: {}},
            "plastic_wrap_count": 0,
        }
        b_before = {
            "isk": 500000.0,
            "items_by_type": {},
            "items_by_id": {},
            "items_by_location": {60003760: {}, 60003754: {}},
            "plastic_wrap_count": 0,
        }
        a_after = {
            "isk": 915000.0,  # -10k broker -75k reward
            "items_by_type": {34: 150},
            "items_by_id": {11: {"type_id": 34, "qty": 150, "singleton": False}},
            "items_by_location": {60003760: {}, 60003754: {34: 150}},
            "plastic_wrap_count": 0,
        }
        b_after = {
            "isk": 575000.0,  # +75k reward, collateral returned
            "items_by_type": {},
            "items_by_id": {},
            "items_by_location": {60003760: {}, 60003754: {}},
            "plastic_wrap_count": 0,
        }
        ok_res = pp.verify_dual_wallet_and_collateral_conservation(
            a_before,
            a_after,
            b_before,
            b_after,
            stated_fees_isk=10000.0,
            escrow_delta_isk=0.0,
            expected_a_isk_delta=-85000.0,
            expected_b_isk_delta=+75000.0,
            expected_plastic_wrap_count=0,
            expected_delivery_station_id=60003754,
            expected_delivered_items_by_type={34: 150},
        )
        self.assertTrue(ok_res["ok"], ok_res)

        # Negative mutation 1: Stuck collateral (-200k missing from partner)
        b_stuck = dict(b_after, isk=375000.0)
        res_stuck = pp.verify_dual_wallet_and_collateral_conservation(
            a_before, a_after, b_before, b_stuck, stated_fees_isk=10000.0
        )
        self.assertFalse(res_stuck["ok"])
        self.assertFalse(res_stuck["isk_conserved"])

        # Negative mutation 2: Orphaned Plastic Wrap left behind
        b_wrap = dict(b_after, plastic_wrap_count=1)
        res_wrap = pp.verify_dual_wallet_and_collateral_conservation(
            a_before, a_after, b_before, b_wrap, stated_fees_isk=10000.0, expected_plastic_wrap_count=0
        )
        self.assertFalse(res_wrap["ok"])
        self.assertIn("Plastic Wrap", " ".join(res_wrap["errors"]))

        # Negative mutation 3: Delivered to wrong station
        a_wrong_dest = dict(a_after, items_by_location={60003760: {34: 150}, 60003754: {}})
        res_dest = pp.verify_dual_wallet_and_collateral_conservation(
            a_before,
            a_wrong_dest,
            b_before,
            b_after,
            stated_fees_isk=10000.0,
            expected_delivery_station_id=60003754,
            expected_delivered_items_by_type={34: 150},
        )
        self.assertFalse(res_dest["ok"])
        self.assertIn("60003754", " ".join(res_dest["errors"]))

        # Negative mutation 4: Duplicate itemID owned by both parties
        b_dup_id = dict(b_after, items_by_id={11: {"type_id": 34, "qty": 150, "singleton": False}}, items_by_type={34: 150})
        res_dup = pp.verify_dual_wallet_and_collateral_conservation(
            a_before, a_after, b_before, b_dup_id, stated_fees_isk=10000.0
        )
        self.assertFalse(res_dup["ok"])
        self.assertFalse(res_dup["items_conserved"])

    def test_corp_multidiv_eco109_oracle_catches_duplication_burn_misdirection_and_flag_bugs(self) -> None:
        divs_b = {1000: 200000.0, 1001: 250000.0, 1002: 800000.0, 1003: 0.0, 1004: 0.0, 1005: 0.0, 1006: 0.0}
        iss = {"isk": 1000000.0}
        bp = {"isk": 500000.0}

        # Valid D1 -> D3 cross-division re-bid (300k -> 400k): D1 refunded +300k, D3 debited -400k
        divs_ok = dict(divs_b)
        divs_ok[1000] = 500000.0
        divs_ok[1002] = 400000.0
        ok_res = pp.verify_corp_multi_division_auction_conservation(
            iss,
            iss,
            bp,
            bp,
            divs_b,
            divs_ok,
            escrow_before_isk=400000.0,  # 100k deposit + 300k bid
            escrow_after_isk=500000.0,   # 100k deposit + 400k bid
            expected_division_deltas={1000: +300000.0, 1002: -400000.0},
            expected_issuer_isk_delta=0.0,
        )
        self.assertTrue(ok_res["ok"], ok_res)

        # Negative mutation 1: ECO-109 exploit (D1 refunded +300k, D2 clamped 250k -> 0, escrow +100k => 150k minted!)
        divs_eco109 = dict(divs_b)
        divs_eco109[1000] = 500000.0
        divs_eco109[1001] = 0.0
        res_eco109 = pp.verify_corp_multi_division_auction_conservation(
            iss,
            iss,
            bp,
            bp,
            divs_b,
            divs_eco109,
            escrow_before_isk=400000.0,
            escrow_after_isk=500000.0,
        )
        self.assertFalse(res_eco109["ok"])
        self.assertIn("ECO-109 ISK duplication", " ".join(res_eco109["errors"]))

        # Negative mutation 2: ECO-110 bid escrow burn (escrow drops 300k -> 0 without refund!)
        res_burn = pp.verify_corp_multi_division_auction_conservation(
            iss,
            iss,
            bp,
            bp,
            divs_b,
            divs_b,
            escrow_before_isk=400000.0,
            escrow_after_isk=100000.0,
        )
        self.assertFalse(res_burn["ok"])
        self.assertIn("burned/lost", " ".join(res_burn["errors"]))

        # Negative mutation 3: Refund misdirected to D2 instead of originating D1
        divs_misdir = dict(divs_b)
        divs_misdir[1001] = 550000.0
        divs_misdir[1002] = 400000.0
        res_misdir = pp.verify_corp_multi_division_auction_conservation(
            iss,
            iss,
            bp,
            bp,
            divs_b,
            divs_misdir,
            escrow_before_isk=400000.0,
            escrow_after_isk=500000.0,
            expected_division_deltas={1000: +300000.0, 1002: -400000.0},
        )
        self.assertFalse(res_misdir["ok"])
        self.assertIn("division 1000 delta", " ".join(res_misdir["errors"]))

        # Negative mutation 4: Personal wallet leaked during corp bid
        bp_leaked = {"isk": 499000.0}
        res_leak = pp.verify_corp_multi_division_auction_conservation(
            iss,
            iss,
            bp,
            bp_leaked,
            divs_b,
            divs_ok,
            escrow_before_isk=400000.0,
            escrow_after_isk=500000.0,
        )
        self.assertFalse(res_leak["ok"])
        self.assertIn("personal wallet", " ".join(res_leak["errors"]))

        # Negative mutation 5: ECO-112 CorpDeliveries flag 62 missing delivered item
        res_flag = pp.verify_corp_multi_division_auction_conservation(
            iss,
            iss,
            {"isk": 500000.0, "corp_deliveries_by_type": {}},
            {"isk": 500000.0, "corp_deliveries_by_type": {}},
            divs_b,
            divs_ok,
            escrow_before_isk=400000.0,
            escrow_after_isk=500000.0,
            expected_corp_deliveries_delta_by_type={34: 50},
        )
        self.assertFalse(res_flag["ok"])
        self.assertIn("CorpDeliveries", " ".join(res_flag["errors"]))

    def test_corp_governance_oracle_positive_and_negative_mutations(self) -> None:
        base_kwargs: Dict[str, Any] = {
            "founder_char_id": 90000001,
            "partner_char_id": 90000002,
            "founder_isk_before": 20000000.0,
            "founder_isk_after": 13400200.0,  # -1,599,800 reg -5,000,000 seed
            "partner_isk_before": 10000000.0,
            "partner_isk_after": 10000000.0,
            "corp_total_isk_before": 0.0,
            "corp_total_isk_after": 4650000.0,  # +5,000,000 seed -100,000 office -250,000 ad
            "registration_fee_isk": 1599800.0,
            "office_fee_isk": 100000.0,
            "recruitment_ad_fee_isk": 250000.0,
            "corp_id": 98000100,
            "ceo_id": 90000001,
            "member_ids": [90000001, 90000002],
            "office_id": 92000001,
            "office_station_id": 60003760,
            "expected_station_id": 60003760,
            "ad_id": 501,
            "application_id": 601,
            "application_status": "Accepted",
            "partner_corp_id_after": 98000100,
            "initial_total_shares": 1000,
            "shares_by_holder": {98000100: 0, 90000001: 600, 90000002: 400},
            "vote_case_id": 701,
            "vote_ballots": [
                {"characterID": 90000001, "optionID": 1, "weight": 600},
                {"characterID": 90000002, "optionID": 1, "weight": 400},
            ],
            "expected_voter_weights": {90000001: 600, 90000002: 400},
            "expected_voter_options": {90000001: 1, 90000002: 1},
        }
        ok = pp.verify_corp_governance_and_economy(**base_kwargs)
        self.assertTrue(ok["ok"], ok)

        # Negative mutation 1: Share inflation (1050 total shares)
        bad_shares = dict(base_kwargs, shares_by_holder={98000100: 0, 90000001: 650, 90000002: 400})
        res_sh = pp.verify_corp_governance_and_economy(**bad_shares)
        self.assertFalse(res_sh["ok"])
        self.assertFalse(res_sh["shares_conserved"])

        # Negative mutation 2: Duplicate ballot for same voter
        bad_dup_ballot = dict(
            base_kwargs,
            vote_ballots=[
                {"characterID": 90000001, "optionID": 1, "weight": 600},
                {"characterID": 90000001, "optionID": 1, "weight": 600},
                {"characterID": 90000002, "optionID": 1, "weight": 400},
            ],
        )
        res_dup = pp.verify_corp_governance_and_economy(**bad_dup_ballot)
        self.assertFalse(res_dup["ok"])
        self.assertFalse(res_dup["voting_ok"])

        # Negative mutation 3: Partner wallet mutated during corp lifecycle
        bad_partner_isk = dict(base_kwargs, partner_isk_after=9999000.0)
        res_pisk = pp.verify_corp_governance_and_economy(**bad_partner_isk)
        self.assertFalse(res_pisk["ok"])
        self.assertFalse(res_pisk["isk_conserved"])

        # Negative mutation 4: Per-holder shares imbalanced even while total == 1000
        bad_holder_shares = dict(
            base_kwargs,
            shares_by_holder={98000099: 100, 90000001: 500, 90000002: 400},
            expected_shares_by_holder={98000099: 0, 90000001: 600, 90000002: 400},
        )
        res_hsh = pp.verify_corp_governance_and_economy(**bad_holder_shares)
        self.assertFalse(res_hsh["ok"])
        self.assertFalse(res_hsh["shares_conserved"])

    def test_wire_normalizers_and_rowset_helpers(self) -> None:
        # P1-1: Real integer contract status codes 0..9 + rejection of booleans/out-of-range
        self.assertEqual(pp.normalize_contract_status_code(0), pp.CONTRACT_STATUS_OUTSTANDING)
        self.assertEqual(pp.normalize_contract_status_code(1), pp.CONTRACT_STATUS_IN_PROGRESS)
        self.assertEqual(pp.normalize_contract_status_code(4), pp.CONTRACT_STATUS_FINISHED)
        self.assertEqual(pp.normalize_contract_status_code("4"), pp.CONTRACT_STATUS_FINISHED)
        self.assertEqual(pp.normalize_contract_status_code("Completed"), pp.CONTRACT_STATUS_FINISHED)
        self.assertIsNone(pp.normalize_contract_status_code(True))
        self.assertIsNone(pp.normalize_contract_status_code(None))
        self.assertIsNone(pp.normalize_contract_status_code(99))

        # P1-2: Real evomu_bridge.from_pyrep_json hydration of PyRep::Object util.Row args=(header, line)
        raw_pyrep = {
            "$py": "Object",
            "val": {
                "type_name": "util.Row",
                "args": {
                    "$py": "Tuple",
                    "val": [
                        {"$py": "List", "val": [{"$py": "String", "val": "ceoID"}, {"$py": "String", "val": "memberCount"}]},
                        {"$py": "List", "val": [{"$py": "Integer", "val": 90000001}, {"$py": "Integer", "val": 2}]},
                    ],
                },
            },
        }
        hydrated = evomu_bridge.from_pyrep_json(raw_pyrep)
        self.assertIsInstance(hydrated, evomu_bridge.LocalKeyVal)
        self.assertEqual(hydrated["__klass__"], "util.Row")
        self.assertNotIn("ceoID", hydrated)
        flat = pp.normalize_util_row(hydrated)
        self.assertEqual(flat["ceoID"], 90000001)
        self.assertEqual(flat["memberCount"], 2)

        # P2: _extract_rows_from_reply handles LocalRowset, LocalIndexRowset, hydrated util.Row, and empty dict
        rs = evomu_bridge.LocalRowset(["characterID", "name"], [[90000001, "Alpha"], [90000002, "Beta"]])
        self.assertEqual([r["characterID"] for r in pp._extract_rows_from_reply(rs)], [90000001, 90000002])
        irs = evomu_bridge.LocalIndexRowset(
            ["itemID", "typeID"], "itemID", {101: [101, 34], 102: [102, 34]}
        )
        self.assertEqual(sorted(r["itemID"] for r in pp._extract_rows_from_reply(irs)), [101, 102])
        self.assertEqual(pp._extract_rows_from_reply(hydrated), [{"ceoID": 90000001, "memberCount": 2}])
        self.assertEqual(pp._extract_rows_from_reply({}), [])

        # P2: Independent per-party plastic_wrap_count fallback
        snap_a_with_key = {"isk": 100.0, "items_by_type": {34: 10}, "plastic_wrap_count": 1}
        snap_b_no_key = {"isk": 100.0, "items_by_type": {pp.PLASTIC_WRAP_TYPE_ID: 1}}
        res_wraps = pp.verify_dual_wallet_and_collateral_conservation(
            {"isk": 100.0, "items_by_type": {34: 10}},
            snap_a_with_key,
            {"isk": 100.0, "items_by_type": {}},
            snap_b_no_key,
            expected_plastic_wrap_count=2,
        )
        self.assertTrue(res_wraps["ok"], res_wraps)


class TestProbe12EndToEndAndMutations(unittest.TestCase):
    def _run_p12(self, **server_flags: Any) -> Tuple[Dict[str, Any], _StatefulContractsCorpServer]:
        srv = _StatefulContractsCorpServer(partner_in_player_corp=True, **server_flags)
        primary = srv.make_driver(90000001)
        partner = srv.make_driver(90000002)
        res = pp.run_probe_12(primary, partner, allow_gm_courier_travel=True)
        return res, srv

    def test_probe_12_full_lifecycle_passes_with_exact_conservation(self) -> None:
        res, srv = self._run_p12()
        self.assertTrue(res["ok"], res)
        self.assertIsNone(res["failed_phase"])
        self.assertEqual(
            sorted(res["phases"].keys()),
            ["corp_multidiv_auction_eco109", "courier_1jump", "private_item_exchange", "public_auction"],
        )

        # Verify ECO-109 guard recorded exact InsufficientFunds rejection
        eco_phase = res["phases"]["corp_multidiv_auction_eco109"]
        self.assertIn("insufficientfunds", eco_phase["eco109_rejected_error"].lower())

        # Verify exact final wallet balances across personal wallets and all 7 corp divisions:
        # Primary started 20,000,000:
        #   12A Private Exchange: +120,000 - 10,000 broker = +110,000
        #   12B Public Auction:   +500,000 - 10,000 broker = +490,000 (100k deposit refunded)
        #   12C Corp Auction:     +600,000 - 10,000 broker = +590,000 (100k deposit refunded)
        #   12D 1-Jump Courier:   -75,000 reward - 10,000 broker = -85,000
        #   Expected Primary final = 21,105,000.00 ISK
        self.assertEqual(srv.chars[90000001]["balance_c"], pd.isk_to_cents(21105000.0))

        # Partner started 10,000,000:
        #   12A Private Exchange: -120,000
        #   12B Public Auction:   -500,000
        #   12C Corp Auction:     0 (paid from corp Division 3)
        #   12D 1-Jump Courier:   +75,000 (collateral 200k fully returned)
        #   Expected Partner final = 9,455,000.00 ISK
        self.assertEqual(srv.chars[90000002]["balance_c"], pd.isk_to_cents(9455000.0))

        # Partner Corp Divisions:
        #   D1 (1000): 500,000 -> 200,000 -> refunded +300,000 = 500,000.00
        #   D2 (1001): 250,000 -> rejected -> unchanged = 250,000.00
        #   D3 (1002): 800,000 -> -400,000 -> -200,000 buyout = 200,000.00
        divs = srv.corps[98000002]["divisions_c"]
        self.assertEqual(divs[1000], pd.isk_to_cents(500000.0))
        self.assertEqual(divs[1001], pd.isk_to_cents(250000.0))
        self.assertEqual(divs[1002], pd.isk_to_cents(200000.0))

        # Verify courier item (200000014, 150 Tritanium) delivered to Primary at Perimeter (60003754)
        cour_item = srv.items[200000014]
        self.assertEqual(cour_item["ownerID"], 90000001)
        self.assertEqual(cour_item["locationID"], pp.PERIMETER_STATION_ID)
        # Verify zero Plastic Wrap (3468) items remain anywhere in world state
        self.assertEqual(
            [it for it in srv.items.values() if it["typeID"] == pp.PLASTIC_WRAP_TYPE_ID],
            [],
        )
        # Verify corp auction item (200000013, 50 Tritanium) landed in CorpDeliveries (flag 62)
        corp_item = srv.items[200000013]
        self.assertEqual(corp_item["ownerID"], 98000002)
        self.assertEqual(corp_item["flagID"], pp.CORP_DELIVERIES_FLAG_ID)

    def test_probe_12_catches_eco109_multidiv_isk_duplication(self) -> None:
        res, srv = self._run_p12(inject_eco109_bug=True)
        self.assertFalse(res["ok"])
        self.assertEqual(res["failed_phase"], "corp_multidiv_auction_eco109")
        self.assertIn("ECO-109 VIOLATION", res["error"])
        # Confirm partner corpAccountKey was restored cleanly to 1000 in finally
        self.assertEqual(srv.chars[90000002]["corp_account_key"], 1000)

    def test_probe_12_catches_partial_rollback_on_rejected_eco109_bid(self) -> None:
        res, srv = self._run_p12(inject_partial_rollback_on_eco109=True)
        self.assertFalse(res["ok"])
        self.assertEqual(res["failed_phase"], "corp_multidiv_auction_eco109")
        self.assertIn("ECO-109 ISK duplication", res["error"])
        self.assertEqual(srv.chars[90000002]["corp_account_key"], 1000)

    def test_probe_12_catches_wrong_origin_division_refund(self) -> None:
        res, _ = self._run_p12(inject_wrong_origin_refund_div=True)
        self.assertFalse(res["ok"])
        self.assertEqual(res["failed_phase"], "corp_multidiv_auction_eco109")
        self.assertIn("division 1000 delta", res["error"])

    def test_probe_12_catches_eco112_wrong_corp_delivery_flag(self) -> None:
        res, _ = self._run_p12(inject_eco112_wrong_delivery_flag=True)
        self.assertFalse(res["ok"])
        self.assertEqual(res["failed_phase"], "corp_multidiv_auction_eco109")
        self.assertIn("CorpDeliveries", res["error"])

    def test_probe_12_catches_stuck_courier_collateral(self) -> None:
        res, _ = self._run_p12(inject_courier_stuck_collateral=True)
        self.assertFalse(res["ok"])
        self.assertEqual(res["failed_phase"], "courier_1jump")

    def test_probe_12_catches_orphaned_plastic_wrap(self) -> None:
        res, _ = self._run_p12(inject_courier_orphan_wrap=True)
        self.assertFalse(res["ok"])
        self.assertEqual(res["failed_phase"], "courier_1jump")
        self.assertIn("Plastic Wrap", res["error"])

    def test_probe_12_catches_wrong_courier_destination(self) -> None:
        res, _ = self._run_p12(inject_courier_wrong_dest_station=True)
        self.assertFalse(res["ok"])
        self.assertEqual(res["failed_phase"], "courier_1jump")
        self.assertIn(str(pp.PERIMETER_STATION_ID), res["error"])

    def test_probe_12_catches_unrefunded_public_auction_deposit(self) -> None:
        res, _ = self._run_p12(inject_deposit_not_refunded=True)
        self.assertFalse(res["ok"])
        self.assertEqual(res["failed_phase"], "public_auction")

    def test_probe_12_catches_duplicated_exchange_item(self) -> None:
        res, _ = self._run_p12(inject_dup_exchange_item=True)
        self.assertFalse(res["ok"])
        self.assertEqual(res["failed_phase"], "private_item_exchange")
        self.assertIn("duplicated", res["error"])

    def test_probe_12_fails_closed_if_eco109_precondition_not_configured(self) -> None:
        srv = _StatefulContractsCorpServer(partner_in_player_corp=True)
        # Set D2 too high (>= 400k) so the ECO-109 guard cannot vacuously pass!
        srv.corps[98000002]["divisions_c"][1001] = pd.isk_to_cents(500000.0)
        primary = srv.make_driver(90000001)
        partner = srv.make_driver(90000002)
        runner = pp.ContractsProbe12Runner(primary, partner)
        res = runner.run_corp_multidiv_auction_eco109()
        self.assertFalse(res["ok"])
        self.assertIn("Precondition failed", res["error"])

    def test_probe_12_get_contract_real_integer_status_4_and_rejects_non_finished(self) -> None:
        # P1-1: Verify CreateContract returns `[cid]` and GetContract returns real int `4`
        srv = _StatefulContractsCorpServer(partner_in_player_corp=True)
        primary = srv.make_driver(90000001)
        partner = srv.make_driver(90000002)
        runner = pp.ContractsProbe12Runner(primary, partner)
        res = runner.run_private_item_exchange()
        self.assertTrue(res["ok"], res)
        self.assertEqual(res["info_status_code"], pp.CONTRACT_STATUS_FINISHED)
        self.assertIsInstance(res["create_reply"], list)
        raw_info = partner.sm.RemoteSvc("contractProxy").GetContract(res["contract_id"])
        self.assertIs(type(raw_info["status"]), int)
        self.assertEqual(raw_info["status"], pp.CONTRACT_STATUS_FINISHED)

        # Negative: GetContract returning integer 0 (Outstanding) or 1 (InProgress) must fail Phase 12A
        for bad_code in (pp.CONTRACT_STATUS_OUTSTANDING, pp.CONTRACT_STATUS_IN_PROGRESS):
            srv_bad = _StatefulContractsCorpServer(
                partner_in_player_corp=True,
                inject_non_completed_get_contract_status=bad_code,
            )
            r_bad = pp.ContractsProbe12Runner(
                srv_bad.make_driver(90000001), srv_bad.make_driver(90000002)
            ).run_private_item_exchange()
            self.assertFalse(r_bad["ok"])
            self.assertIn("status code 4", r_bad["error"])

    def test_probe_12_clear_timer_fallback_and_session_change_timer_enforcement(self) -> None:
        # P1-3: Default clear_timer_fn=None clears partner timer via PartnerDriver._clear_own_session_timer()
        srv = _StatefulContractsCorpServer(partner_in_player_corp=True, enforce_session_timers=True)
        primary = srv.make_driver(90000001, wire_clear_timer=True)
        partner = srv.make_driver(90000002, wire_clear_timer=True)
        res = pp.ContractsProbe12Runner(primary, partner, clear_timer_fn=None).run_corp_multidiv_auction_eco109()
        self.assertTrue(res["ok"], res)
        self.assertGreaterEqual(srv.timer_clear_calls.count(90000002), 4)

        # P1-3: Also works when ONLY GM primary carries gm_clear_timer_fn (non-GM partner has None)
        srv_gm_only = _StatefulContractsCorpServer(partner_in_player_corp=True, enforce_session_timers=True)
        primary_gm = srv_gm_only.make_driver(90000001, wire_clear_timer=True)
        partner_nongm = srv_gm_only.make_driver(90000002, wire_clear_timer=False)
        res_gm = pp.ContractsProbe12Runner(
            primary_gm, partner_nongm, clear_timer_fn=None
        ).run_corp_multidiv_auction_eco109()
        self.assertTrue(res_gm["ok"], res_gm)
        self.assertGreaterEqual(srv_gm_only.timer_clear_calls.count(90000002), 4)

        # P1-3 negative: Without any timer clearing callback, SetAccountKey hits SessionChangeInProgress
        srv_no_clear = _StatefulContractsCorpServer(partner_in_player_corp=True, enforce_session_timers=True)
        p_no = srv_no_clear.make_driver(90000001, wire_clear_timer=False)
        b_no = srv_no_clear.make_driver(90000002, wire_clear_timer=False)
        with self.assertRaises(ValueError) as ctx:
            pp.ContractsProbe12Runner(p_no, b_no, clear_timer_fn=None).run_corp_multidiv_auction_eco109()
        self.assertIn("SessionChangeInProgress", str(ctx.exception))

    def test_probe_12_p2_guards_explicit_item_id_buyout_and_invbroker_add(self) -> None:
        srv = _StatefulContractsCorpServer(partner_in_player_corp=True)
        primary = srv.make_driver(90000001)
        partner = srv.make_driver(90000002)
        runner = pp.ContractsProbe12Runner(primary, partner)
        with self.assertRaises(RuntimeError):
            runner.run_private_item_exchange(item_id=999999999)

        bad_spec = copy.deepcopy(pp.load_probe_spec(pp.PROBE_12_SPEC_PATH))
        bad_spec["probe_config"]["corp_multidiv_auction_eco109"]["final_buyout_bid_isk"] = 500000.0
        bad_runner = pp.ContractsProbe12Runner(primary, partner, spec=bad_spec)
        res_bad_bo = bad_runner.run_corp_multidiv_auction_eco109()
        self.assertFalse(res_bad_bo["ok"])
        self.assertIn("final_buyout_bid_isk", res_bad_bo["error"])

        srv_bad_add = _StatefulContractsCorpServer(
            partner_in_player_corp=True, inject_bad_invbroker_add_reply=True
        )
        res_bad_add = pp.ContractsProbe12Runner(
            srv_bad_add.make_driver(90000001), srv_bad_add.make_driver(90000002)
        ).run_courier_1jump()
        self.assertFalse(res_bad_add["ok"])
        self.assertIn("Failed to load Plastic Wrap", res_bad_add["error"])

    def test_probe_12_setup_partner_corp_divisions_and_full_run_from_npc_corp(self) -> None:
        # P1-R2-1: Start partner in NPC corp (no pre-populated corp divisions in fake-server memory)
        srv = _StatefulContractsCorpServer(partner_in_player_corp=False)
        primary = srv.make_driver(90000001)
        partner = srv.make_driver(90000002)

        res = pp.run_probe_12(
            primary,
            partner,
            setup_partner_corp=True,
            allow_gm_courier_travel=True,
        )
        self.assertTrue(res["ok"], res)
        self.assertIn("setup_partner_corp_divisions", res["phases"])
        setup_res = res["phases"]["setup_partner_corp_divisions"]
        corp_id = setup_res["corp_id"]
        self.assertGreater(corp_id, 0)
        self.assertEqual(
            {k: pd.isk_to_cents(v) for k, v in setup_res["corp_divisions"].items()},
            {
                1000: pd.isk_to_cents(500000.0),
                1001: pd.isk_to_cents(250000.0),
                1002: pd.isk_to_cents(800000.0),
                1003: 0,
                1004: 0,
                1005: 0,
                1006: 0,
            },
        )

        partner_rpcs = [(svc, m) for cid, svc, m in srv.rpc_log if cid == 90000002]
        self.assertIn(("corpRegistry", "AddCorporation"), partner_rpcs)
        self.assertIn(("account", "GiveCash"), partner_rpcs)
        self.assertGreaterEqual(partner_rpcs.count(("account", "GiveCashFromCorpAccount")), 2)

        # Verify final post-Probe-12 balances:
        #   Partner started 10,000,000 - 1,599,800 reg - 1,550,000 corp seed
        #     - 120,000 exchange - 500,000 auction + 75,000 courier = 6,305,200.00 ISK
        self.assertEqual(srv.chars[90000002]["balance_c"], pd.isk_to_cents(6305200.0))
        final_divs = srv.corps[corp_id]["divisions_c"]
        self.assertEqual(final_divs[1000], pd.isk_to_cents(500000.0))
        self.assertEqual(final_divs[1001], pd.isk_to_cents(250000.0))
        self.assertEqual(final_divs[1002], pd.isk_to_cents(200000.0))

        # Also verify 3-arg division transfer shape `(fromDiv 1..7, toDiv 1..7, Real)` matches wallet_ledger.rs
        rep_3arg = partner.sm.RemoteSvc("account").GiveCashFromCorpAccount(1, 2, 50000.0)
        self.assertEqual(rep_3arg["fromDivisionID"], 1)
        self.assertEqual(rep_3arg["toDivisionID"], 2)
        self.assertEqual(final_divs[1000], pd.isk_to_cents(450000.0))
        self.assertEqual(final_divs[1001], pd.isk_to_cents(300000.0))

        # Negative test: if GiveCashFromCorpAccount fails to credit divisions 1001/1002, setup fails closed
        srv_noop = _StatefulContractsCorpServer(
            partner_in_player_corp=False,
            inject_give_cash_from_corp_noop=True,
        )
        res_noop = pp.ContractsProbe12Runner(
            srv_noop.make_driver(90000001), srv_noop.make_driver(90000002)
        ).setup_partner_corp_divisions()
        self.assertFalse(res_noop["ok"])
        self.assertIn("Corp division seeding failed", res_noop["error"])

    def test_probe_12_courier_gm_travel_fallback_with_nongm_partner(self) -> None:
        # P2-3: Non-GM partner has wire_gm_slash=False & wire_clear_timer=False; GM primary supplies /tr fallback.
        srv = _StatefulContractsCorpServer(partner_in_player_corp=True)
        primary_gm = srv.make_driver(90000001, wire_clear_timer=True, wire_gm_slash=True)
        partner_nongm = srv.make_driver(90000002, wire_clear_timer=False, wire_gm_slash=False)
        res = pp.ContractsProbe12Runner(
            primary_gm, partner_nongm, allow_gm_courier_travel=True
        ).run_courier_1jump()
        self.assertTrue(res["ok"], res)
        self.assertTrue(res["travel_result"].get("used_gm_fallback"))

        # Fail closed when neither driver has GM /tr helper
        srv_no_gm = _StatefulContractsCorpServer(partner_in_player_corp=True)
        p_no_gm = srv_no_gm.make_driver(90000001, wire_clear_timer=True, wire_gm_slash=False)
        b_no_gm = srv_no_gm.make_driver(90000002, wire_clear_timer=False, wire_gm_slash=False)
        res_fail = pp.ContractsProbe12Runner(
            p_no_gm, b_no_gm, allow_gm_courier_travel=True
        ).run_courier_1jump()
        self.assertFalse(res_fail["ok"])
        self.assertIn("Courier 1-jump travel", res_fail["error"])


class TestProbe13EndToEndAndMutations(unittest.TestCase):
    def _run_p13(self, **server_flags: Any) -> Tuple[Dict[str, Any], _StatefulContractsCorpServer]:
        srv = _StatefulContractsCorpServer(partner_in_player_corp=False, **server_flags)
        primary = srv.make_driver(90000001)
        partner = srv.make_driver(90000002)
        res = pp.run_probe_13(primary, partner)
        return res, srv

    def test_probe_13_full_corp_governance_lifecycle_passes(self) -> None:
        res, srv = self._run_p13()
        self.assertTrue(res["ok"], res)
        self.assertIsNone(res["failed_phase"])
        corp_id = res["corp_id"]
        self.assertGreater(corp_id, 0)
        self.assertGreater(res["office_id"], 0)
        self.assertGreater(res["ad_id"], 0)
        self.assertGreater(res["application_id"], 0)
        self.assertGreater(res["vote_case_id"], 0)

        # Verify exact RPC sequence hit all Probe 13 server endpoints
        methods = {(svc, m) for _, svc, m in srv.rpc_log}
        for expected in (
            ("corpRegistry", "AddCorporation"),
            ("account", "GiveCash"),
            ("officeManager", "GetPriceQuote"),
            ("officeManager", "RentOffice"),
            ("officeManager", "GetMyCorporationsOffices"),
            ("corpRecProxy", "CreateRecruitmentAd"),
            ("corpRecProxy", "GetRecruitmentAdsForCorporation"),
            ("corpRegistry", "InsertApplication"),
            ("corpRegistry", "UpdateApplicationOffer"),
            ("corpRegistry", "GetCorporation"),
            ("corpRegistry", "GetMembers"),
            ("corpRegistry", "MoveCompanyShares"),
            ("corpRegistry", "GetSharesByShareholder"),
            ("voteManager", "InsertVoteCase"),
            ("voteManager", "GetVoteCasesByCorporation"),
            ("voteManager", "InsertVote"),
            ("voteManager", "GetVotes"),
        ):
            self.assertIn(expected, methods)

        # Verify final exact wallets:
        # Founder: 20,000,000 - 1,599,800 reg - 5,000,000 seed = 13,400,200.00
        # Partner: unchanged 10,000,000.00
        # Corp D1: 5,000,000 - 100,000 office - 250,000 ad = 4,650,000.00
        self.assertEqual(srv.chars[90000001]["balance_c"], pd.isk_to_cents(13400200.0))
        self.assertEqual(srv.chars[90000002]["balance_c"], pd.isk_to_cents(10000000.0))
        self.assertEqual(srv.corps[corp_id]["divisions_c"][1000], pd.isk_to_cents(4650000.0))
        self.assertEqual(srv.chars[90000002]["corporationID"], corp_id)
        self.assertEqual(res["oracle"]["total_shares"], 1000)
        self.assertEqual(res["oracle"]["total_cast_weight"], 1000)
        # P1-2: Confirm GetCorporation wire shape was hydrated util.Row and GetMembers returned both IDs
        raw_corp = srv.call(90000001, "corpRegistry", "GetCorporation", (corp_id,), {})
        self.assertIsInstance(raw_corp, evomu_bridge.LocalKeyVal)
        self.assertEqual(raw_corp["__klass__"], "util.Row")
        self.assertNotIn("ceoID", raw_corp)
        self.assertEqual(res["phases"]["application_flow"]["member_ids"], [90000001, 90000002])
        # P1-3: Confirm both primary and partner timers were cleared via PartnerDriver fallback
        self.assertIn(90000001, srv.timer_clear_calls)
        self.assertIn(90000002, srv.timer_clear_calls)

    def test_probe_13_fails_closed_when_get_members_omits_partner(self) -> None:
        # P1-2: Must NOT fabricate [primary, partner] from GetCorporation.memberCount == 2!
        res, _ = self._run_p13(inject_missing_member_in_get_members=True)
        self.assertFalse(res["ok"])
        self.assertEqual(res["failed_phase"], "application_flow")
        self.assertIn("Corp membership sync failed", res["error"])

    def test_probe_13_catches_share_inflation_bug(self) -> None:
        res, _ = self._run_p13(inject_corp_share_mint_bug=True)
        self.assertFalse(res["ok"])
        self.assertEqual(res["failed_phase"], "governance_oracle")
        self.assertIn("Share conservation violated", res["error"])

    def test_probe_13_catches_corrupt_ballot_weight(self) -> None:
        res, _ = self._run_p13(inject_wrong_ballot_weight=True)
        self.assertFalse(res["ok"])
        self.assertEqual(res["failed_phase"], "shareholder_vote")
        self.assertIn("InsertVote reply mismatch", res["error"])

    def test_probe_13_catches_corrupt_get_votes_ballot_weight_in_oracle(self) -> None:
        res, _ = self._run_p13(inject_corrupt_get_votes_weight=True)
        self.assertFalse(res["ok"])
        self.assertEqual(res["failed_phase"], "governance_oracle")
        self.assertIn("ballot weight", res["error"])

    def test_probe_13_fails_closed_on_empty_get_votes_without_fabrication(self) -> None:
        res, _ = self._run_p13(inject_empty_votes_query=True)
        self.assertFalse(res["ok"])
        self.assertEqual(res["failed_phase"], "shareholder_vote")
        self.assertIn("returned zero ballots", res["error"])

    def test_probe_13_catches_wrong_recruitment_ad_fee(self) -> None:
        res, _ = self._run_p13(inject_wrong_ad_fee=True)
        self.assertFalse(res["ok"])
        self.assertEqual(res["failed_phase"], "recruitment_ad")


class TestPython39CompatibilityAudit(unittest.TestCase):
    def test_new_python_files_avoid_py310_only_syntax_and_tomllib(self) -> None:
        targets = (
            os.path.join(HERE, "partner_probes_contracts_corp.py"),
            os.path.join(HERE, "test_partner_probes_contracts_corp.py"),
        )
        for path in targets:
            with open(path, "r", encoding="utf-8") as fh:
                src = fh.read()
            tree = ast.parse(src, filename=path)
            has_future_annotations = any(
                isinstance(n, ast.ImportFrom)
                and n.module == "__future__"
                and any(a.name == "annotations" for a in n.names)
                for n in tree.body
            )
            self.assertTrue(has_future_annotations, "%s must import future annotations" % path)
            for node in ast.walk(tree):
                if isinstance(node, ast.Import):
                    for alias in node.names:
                        self.assertNotEqual(alias.name, "tomllib", "tomllib is Python 3.11+ only")
                if isinstance(node, ast.ImportFrom):
                    self.assertNotEqual(node.module, "tomllib", "tomllib is Python 3.11+ only")
                if isinstance(node, ast.Call) and isinstance(node.func, ast.Name) and node.func.id == "zip":
                    for kw in node.keywords:
                        self.assertNotEqual(kw.arg, "strict", "zip(strict=True) is Python 3.10+ only")
                if (
                    isinstance(node, ast.Call)
                    and isinstance(node.func, ast.Name)
                    and node.func.id in ("isinstance", "issubclass")
                    and len(node.args) >= 2
                ):
                    self.assertFalse(
                        isinstance(node.args[1], ast.BinOp) and isinstance(node.args[1].op, ast.BitOr),
                        "PEP 604 runtime type union in isinstance/issubclass is Python 3.10+ only",
                    )


if __name__ == "__main__":
    unittest.main()
