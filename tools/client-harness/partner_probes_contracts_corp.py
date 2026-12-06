#!/usr/bin/python3
# -*- coding: utf-8 -*-
"""Deterministic 2-player Probe 12 (Contracts) & Probe 13 (Corp Governance) runners and oracles.

Implements GH #1241 Probes #12 and #13 cleanly on top of `partner_driver.py` (#1203)
and validates the `#1478` / `ECO-109` corporate multi-division auction re-bid
conservation invariant:

  - Probe 12 (`contracts_exchange_auction_courier_2p`):
      12A. Private Item Exchange (`CreateContract` -> `AcceptContract`):
           dual-wallet + item conservation minus private broker fee (10,000 ISK).
      12B. Public Auction (`CreateContract` -> opening `PlaceBid` -> buyout `PlaceBid`):
           mid-auction escrow conservation, deposit refund to issuer, buyout settlement,
           and item conservation.
      12C. Corporate Multi-Division Auction Re-Bid Conservation (`#1478` / `ECO-109`):
           corp bid from Division 1 (`1000`), insufficient Division 2 (`1001`) self-outbid
           rejected with `InsufficientFunds` (zero ISK minting or division clamping),
           sufficiently funded Division 3 (`1002`) re-bid refunding originating Division 1,
           and same-division buyout delivering to `CorpDeliveries` (flag 62).
      12D. 1-Jump Courier (`CreateContract` -> `AcceptContract` -> Plastic Wrap `3468`
           cargo load + 1-jump Jita `60003760` -> Perimeter `60003754` -> `CompleteContract`):
           collateral escrow + return conservation, reward payout, plastic wrap cleanup,
           and destination hangar delivery verification.

  - Probe 13 (`corp_founding_office_ad_and_shareholder_vote`):
      13A. Found player corporation (`corpRegistry.AddCorporation`, 1,599,800 ISK fee).
      13B. Seed corp Master Wallet (`account.GiveCash`, 0 fee) & rent station office
           (`officeManager.GetPriceQuote` + `officeManager.RentOffice`).
      13C. Post recruitment ad (`corpRecProxy.CreateRecruitmentAd`, 250,000 ISK corp fee).
      13D. Partner applies (`corpRegistry.InsertApplication`) & CEO accepts
           (`corpRegistry.UpdateApplicationOffer`) with membership verification.
      13E. Distribute company shares (`corpRegistry.MoveCompanyShares`, 1,000 conserved),
           create shareholder vote (`voteManager.InsertVoteCase`), and cast weighted
           ballots from both founder and partner (`voteManager.InsertVote`).

Compatibility: strictly macOS `/usr/bin/python3` (Python 3.9.6+) safe.
"""

from __future__ import annotations

import argparse
import json
import math
import os
import sys
from typing import Any, Callable, Dict, List, Optional, Sequence, Tuple

HERE = os.path.dirname(os.path.abspath(__file__))
if HERE not in sys.path:
    sys.path.insert(0, HERE)

import partner_driver as pd  # noqa: E402

PROBES_DIR = os.path.join(HERE, "scenarios", "probes")
PROBE_12_SPEC_PATH = os.path.join(PROBES_DIR, "contracts_exchange_auction_courier_2p.json")
PROBE_13_SPEC_PATH = os.path.join(PROBES_DIR, "corp_founding_office_ad_and_shareholder_vote.json")

JITA_SYSTEM_ID = pd.DEFAULT_JITA_SYSTEM_ID
JITA_STATION_ID = pd.DEFAULT_JITA_STATION_ID
PERIMETER_SYSTEM_ID = 30000144
PERIMETER_STATION_ID = 60003754  # Perimeter II - Moon 1 - Caldari Navy Assembly Plant (1 jump from Jita)

TRITANIUM_TYPE_ID = pd.DEFAULT_TRITANIUM_TYPE_ID
PLASTIC_WRAP_TYPE_ID = 3468
OFFICE_TYPE_ID = 27
CORP_MGMT_SKILL_TYPE_ID = 3363

HANGAR_FLAG_ID = 4
CARGO_FLAG_ID = 5
CORP_DELIVERIES_FLAG_ID = 62

CORP_REGISTRATION_FEE_ISK = 1599800.0
CORP_RECRUITMENT_AD_FEE_ISK = 250000.0
DEFAULT_INITIAL_CORP_SHARES = 1000

CORP_WALLET_ACCOUNT_KEYS: Tuple[int, ...] = (1000, 1001, 1002, 1003, 1004, 1005, 1006)
DEFAULT_TOLERANCE_ISK = 0.01

# Real server `ContractReply.status` integer codes (`contracts_service_ops.rs:518-532`)
CONTRACT_STATUS_OUTSTANDING = 0
CONTRACT_STATUS_IN_PROGRESS = 1
CONTRACT_STATUS_FINISHED_ISSUER = 2
CONTRACT_STATUS_FINISHED_CONTRACTOR = 3
CONTRACT_STATUS_FINISHED = 4  # "Finished" / "Completed"
CONTRACT_STATUS_CANCELLED = 5
CONTRACT_STATUS_REJECTED = 6
CONTRACT_STATUS_FAILED = 7
CONTRACT_STATUS_DELETED = 8
CONTRACT_STATUS_REVERSED = 9

CONTRACT_STATUS_NAME_TO_CODE: Dict[str, int] = {
    "outstanding": CONTRACT_STATUS_OUTSTANDING,
    "inprogress": CONTRACT_STATUS_IN_PROGRESS,
    "finishedissuer": CONTRACT_STATUS_FINISHED_ISSUER,
    "finishedcontractor": CONTRACT_STATUS_FINISHED_CONTRACTOR,
    "finished": CONTRACT_STATUS_FINISHED,
    "completed": CONTRACT_STATUS_FINISHED,
    "cancelled": CONTRACT_STATUS_CANCELLED,
    "rejected": CONTRACT_STATUS_REJECTED,
    "failed": CONTRACT_STATUS_FAILED,
    "deleted": CONTRACT_STATUS_DELETED,
    "reversed": CONTRACT_STATUS_REVERSED,
}


# ---------------------------------------------------------------------------
# Spec Loading & Validation
# ---------------------------------------------------------------------------


def load_probe_spec(path: str) -> Dict[str, Any]:
    """Loads a JSON probe specification from disk."""
    with open(path, "r", encoding="utf-8") as fh:
        data = json.load(fh)
    if not isinstance(data, dict):
        raise ValueError("Probe spec %s must be a JSON object" % (path,))
    return data


def validate_probe_spec(
    spec: Dict[str, Any],
    *,
    run_playtester_validator: bool = True,
) -> Dict[str, Any]:
    """Validates probe spec structure and (optionally) delegates to `playtester.validate_scenario`."""
    if not isinstance(spec, dict):
        raise ValueError("Probe spec must be a JSON object")
    probe_id = str(spec.get("id") or "").strip()
    if not probe_id:
        raise ValueError("Probe spec missing non-empty 'id'")
    probe_num = spec.get("probe_number")
    if isinstance(probe_num, bool) or not isinstance(probe_num, int) or probe_num <= 0:
        raise ValueError("Probe spec %s must declare a positive integer 'probe_number'" % probe_id)
    if not isinstance(spec.get("probe_config"), dict):
        raise ValueError("Probe spec %s must declare a 'probe_config' object" % probe_id)
    steps = spec.get("steps")
    if not isinstance(steps, list) or not steps:
        raise ValueError("Probe spec %s must declare a non-empty 'steps' list" % probe_id)

    validated = dict(spec)
    if run_playtester_validator:
        import playtester  # noqa: E402

        pt_validated = playtester.validate_scenario(spec, source_name=probe_id)
        validated["_playtester_validated"] = pt_validated
    return validated


# ---------------------------------------------------------------------------
# Fee Schedule & Numeric Coercion Helpers (Server-Faithful Integer Cents)
# ---------------------------------------------------------------------------


def _require_int(val: Any, name: str) -> int:
    if val is None or isinstance(val, bool):
        raise ValueError("Invalid integer for %s: %r" % (name, val))
    if isinstance(val, int):
        return int(val)
    if isinstance(val, float) and math.isfinite(val) and val.is_integer():
        return int(val)
    if isinstance(val, str) and val.strip():
        return int(val.strip())
    raise ValueError("Invalid integer for %s: %r" % (name, val))


def _require_finite_float(val: Any, name: str, non_negative: bool = False) -> float:
    if not pd.is_numeric(val):
        raise ValueError("Invalid numeric value for %s: %r" % (name, val))
    out = float(val)
    if non_negative and out < 0.0:
        raise ValueError("Negative value not allowed for %s: %r" % (name, val))
    return out


def compute_contract_fees(
    contract_type: str,
    availability: str,
    assignee_id: int = 0,
    price_isk: float = 0.0,
    collateral_isk: float = 0.0,
) -> Dict[str, Any]:
    """Computes exact EvoMu server contract broker fee and deposit in ISK.

    Matches `crates/eve-server/src/services/contracts_service.rs:949-966`:
      - Private (`availability != "Public"` or `assignee_id != 0`):
          broker_fee = 10,000.00 ISK, deposit = 0.00 ISK
      - Public (`availability == "Public"` and `assignee_id == 0`):
          broker_fee = max(price_eff * 0.01, 10,000.00)
          deposit    = max(max(price_eff, collateral_eff) * 0.01, 100,000.00)
        where for Courier `price_eff = 0.0` (only collateral counts toward deposit)
        and for Auction `collateral_eff = 0.0` (buyout does not inflate deposit).
    """
    ctype = str(contract_type or "").strip()
    if ctype not in ("ItemExchange", "Auction", "Courier"):
        raise ValueError("Unsupported contract_type: %r" % (contract_type,))
    avail = str(availability or "").strip()
    if avail not in ("Public", "Personal", "Corporation", "Alliance"):
        raise ValueError("Unsupported availability: %r" % (availability,))
    assignee = _require_int(assignee_id, "assignee_id")
    price_f = _require_finite_float(price_isk, "price_isk", non_negative=True)
    collat_f = _require_finite_float(collateral_isk, "collateral_isk", non_negative=True)

    eff_price = 0.0 if ctype == "Courier" else price_f
    eff_collat = collat_f if ctype == "Courier" else 0.0
    is_public = (avail == "Public") and (assignee == 0)

    if is_public:
        broker_fee = max(eff_price * 0.01, 10000.0)
        deposit = max(max(eff_price, eff_collat) * 0.01, 100000.0)
    else:
        broker_fee = 10000.0
        deposit = 0.0

    deposit_c = pd.isk_to_cents(deposit)
    total_fee_c = pd.isk_to_cents(broker_fee + deposit)
    broker_c = max(0, total_fee_c - deposit_c)
    return {
        "is_public": is_public,
        "broker_fee_isk": broker_c / 100.0,
        "deposit_isk": deposit_c / 100.0,
        "total_upfront_fee_isk": total_fee_c / 100.0,
    }


def compute_auction_min_next_bid_isk(current_bid_isk: float) -> float:
    """Computes minimum next auction bid matching `contracts_service_ops.rs:971-972`."""
    cur_c = pd.isk_to_cents(_require_finite_float(current_bid_isk, "current_bid_isk", non_negative=True))
    min_inc_c = max(cur_c // 20, 10000)
    return (cur_c + min_inc_c) / 100.0


def _extract_contract_id(reply: Any) -> int:
    """Extracts positive contractID from KeyVal, dict, int, or single-element list/tuple."""
    if isinstance(reply, (list, tuple)) and len(reply) > 0:
        first = reply[0]
        cid = _extract_contract_id(first)
        if cid > 0:
            return cid
    cid = pd.extract_int_id(reply, ("contractID", "id"), default=0)
    if cid > 0:
        return cid
    cids = pd.get_field(reply, "contractIDs", None)
    if isinstance(cids, (list, tuple)) and len(cids) > 0:
        return pd.extract_int_id(cids[0], ("contractID", "id"), default=0)
    return 0


def normalize_contract_status_code(raw_status: Any) -> Optional[int]:
    """Normalizes real server `GetContract` integer status codes (`0..9`) and canonical names."""
    if raw_status is None or isinstance(raw_status, bool):
        return None
    if isinstance(raw_status, int):
        return raw_status if 0 <= raw_status <= 9 else None
    if isinstance(raw_status, str):
        text = raw_status.strip()
        if not text:
            return None
        if text.isdigit():
            val = int(text)
            return val if 0 <= val <= 9 else None
        return CONTRACT_STATUS_NAME_TO_CODE.get(text.lower())
    return None


def _is_util_row_dict(obj: Any) -> bool:
    if not isinstance(obj, dict):
        return False
    args = obj.get("args")
    if not (isinstance(args, (list, tuple)) and len(args) == 2):
        return False
    header, line = args[0], args[1]
    if not (isinstance(header, (list, tuple)) and isinstance(line, (list, tuple))):
        return False
    klass = str(obj.get("__klass__") or obj.get("type_name") or "")
    return klass in ("util.Row", "utillib.Row", "Row") or klass.endswith(".Row")


def normalize_util_row(obj: Any) -> Dict[str, Any]:
    """Hydrates `evomu_bridge` `util.Row` (`args=(header, line)`) or native Row objects into a flat dict."""
    if obj is None:
        return {}
    if _is_util_row_dict(obj):
        header, line = obj["args"][0], obj["args"][1]
        return {str(header[i]): line[i] for i in range(min(len(header), len(line)))}
    if isinstance(obj, dict):
        return dict(obj)
    if hasattr(obj, "header") and hasattr(obj, "line"):
        header = getattr(obj, "header")
        line = getattr(obj, "line")
        if isinstance(header, (list, tuple)) and isinstance(line, (list, tuple)):
            return {str(header[i]): line[i] for i in range(min(len(header), len(line)))}
    raw_args = getattr(obj, "args", None)
    klass = str(getattr(obj, "__klass__", "") or getattr(obj, "type_name", "") or "")
    if (
        (klass in ("util.Row", "utillib.Row", "Row") or klass.endswith(".Row"))
        and isinstance(raw_args, (list, tuple))
        and len(raw_args) == 2
        and isinstance(raw_args[0], (list, tuple))
        and isinstance(raw_args[1], (list, tuple))
    ):
        header, line = raw_args[0], raw_args[1]
        return {str(header[i]): line[i] for i in range(min(len(header), len(line)))}
    if hasattr(obj, "__dict__"):
        return dict(pd.to_json_safe(obj))
    return {}


def _extract_rows_from_reply(reply: Any) -> List[Dict[str, Any]]:
    """Normalizes list/tuple/Rowset/IndexRowset/CRowset/util.Row/dict replies into a list of row dicts."""
    if reply is None:
        return []
    if isinstance(reply, dict):
        if _is_util_row_dict(reply):
            return [normalize_util_row(reply)]
        # Support `evomu_bridge.LocalIndexRowset` (dict subclass keyed by `idName`).
        if hasattr(reply, "idName") and hasattr(reply, "header"):
            idx_rows: List[Dict[str, Any]] = []
            for v in reply.values():
                if isinstance(v, dict):
                    idx_rows.append(normalize_util_row(v))
                elif hasattr(v, "__dict__"):
                    idx_rows.append(normalize_util_row(v))
            return idx_rows
        # Support Rowset-like {header/columns, lines/rows} or wrapped list/dict keys.
        cols = reply.get("header") or reply.get("columns")
        lines = reply.get("lines") if "lines" in reply else reply.get("rows")
        if isinstance(cols, (list, tuple)) and isinstance(lines, (list, tuple)):
            out_rows: List[Dict[str, Any]] = []
            for ln in lines:
                if isinstance(ln, dict):
                    out_rows.append(normalize_util_row(ln))
                elif isinstance(ln, (list, tuple)):
                    out_rows.append({str(cols[i]): ln[i] for i in range(min(len(cols), len(ln)))})
            return out_rows
        # V24 GetVoteCasesByCorporation returns `{2: CRowset(open), 1: CRowset(closed)}`.
        if 2 in reply or "2" in reply:
            combined: List[Dict[str, Any]] = []
            for bucket_key in (2, "2", 1, "1"):
                if bucket_key in reply:
                    combined.extend(_extract_rows_from_reply(reply[bucket_key]))
            return combined
        for k in ("items", "rows", "votes", "cases", "ads", "offices", "open", "ballots", "members"):
            val = reply.get(k)
            if isinstance(val, (list, tuple, dict)) or (hasattr(val, "header") and hasattr(val, "lines")):
                return _extract_rows_from_reply(val)
        if not reply:
            return []
        return [dict(reply)]
    if isinstance(reply, (list, tuple)):
        out: List[Dict[str, Any]] = []
        for entry in reply:
            if isinstance(entry, dict):
                out.append(normalize_util_row(entry))
            elif hasattr(entry, "header") and hasattr(entry, "line"):
                out.append(normalize_util_row(entry))
            elif hasattr(entry, "__dict__"):
                out.append(pd.to_json_safe(entry))
            elif isinstance(entry, (list, tuple)):
                out.append({"_tuple": list(entry)})
        return out
    if hasattr(reply, "header") and hasattr(reply, "lines"):
        cols = list(getattr(reply, "header") or ())
        lines = list(getattr(reply, "lines") or ())
        out_r: List[Dict[str, Any]] = []
        for ln in lines:
            if isinstance(ln, dict):
                out_r.append(normalize_util_row(ln))
            elif isinstance(ln, (list, tuple)):
                out_r.append({str(cols[i]): ln[i] for i in range(min(len(cols), len(ln)))})
        return out_r
    if hasattr(reply, "header") and hasattr(reply, "line"):
        return [normalize_util_row(reply)]
    return []


# ---------------------------------------------------------------------------
# Multi-Location & Corporate Division Economy Snapshot Helpers
# ---------------------------------------------------------------------------


def capture_corp_wallet_divisions(
    sm: Any,
    account_keys: Sequence[int] = CORP_WALLET_ACCOUNT_KEYS,
) -> Dict[int, float]:
    """Queries corporate wallet balances across divisions (`1000..1006`), failing closed."""
    if sm is None:
        raise RuntimeError("ServiceManager is None")
    acct = sm.RemoteSvc("account")
    divisions: Dict[int, float] = {}
    for raw_key in account_keys:
        key = _require_int(raw_key, "account_key")
        bal = acct.GetCashBalance(1, key)
        if not pd.is_numeric(bal):
            raise RuntimeError(
                "account.GetCashBalance(1, %d) returned non-numeric %r" % (key, bal)
            )
        bal_f = _require_finite_float(bal, "corp_division_%d" % key)
        divisions[key] = bal_f
    return divisions


def _coerce_inventory_rows(raw: Any) -> List[Any]:
    """Coerces Rowset/CRowset/IndexRowset/dict/list inventory replies into a list of rows."""
    if raw is None:
        return []
    if isinstance(raw, dict) or (hasattr(raw, "header") and hasattr(raw, "lines")):
        return _extract_rows_from_reply(raw)
    return list(raw)


def _query_location_inventory_rows(
    inv: Any,
    loc_id: int,
    *,
    is_remote_station: bool = False,
) -> List[Any]:
    """Queries inventory rows at `loc_id`, using `ListStationItems` for remote stations."""
    _coerce_rows = _coerce_inventory_rows

    if is_remote_station:
        remote_rows = inv.ListStationItems(loc_id)
        if remote_rows is None:
            raise RuntimeError("invbroker.ListStationItems(%d) returned None" % loc_id)
        return _coerce_rows(remote_rows)
    try:
        _, inv_rows = inv.MachoBindObject(loc_id, ("List", (), {}))
    except Exception as exc:
        if "boundobjectownershipviolation" in str(exc).lower() or "not docked" in str(exc).lower():
            remote_rows = inv.ListStationItems(loc_id)
            if remote_rows is None:
                raise RuntimeError("invbroker.ListStationItems(%d) returned None" % loc_id)
            return _coerce_rows(remote_rows)
        raise
    if inv_rows is None:
        raise RuntimeError("invbroker.MachoBindObject(%d, List) returned None" % loc_id)
    return _coerce_rows(inv_rows)


def capture_multi_location_party_snapshot(
    sm: Any,
    station_ids: Sequence[int],
    ship_id: Optional[int] = None,
    corp_account_keys: Optional[Sequence[int]] = None,
    include_corp_deliveries: bool = False,
    docked_station_id: Optional[int] = None,
) -> Dict[str, Any]:
    """Captures personal ISK, optional corp divisions, and inventories across multiple locations.

    Deduplicates inventory rows by positive `itemID` so multi-location queries never
    double-count items. Uses `invbroker.ListStationItems(loc)` for remote stations
    (where `invbroker.MachoBindObject(loc, ("List", ...))` requires being docked) and
    `invbroker.MachoBindObject(st, ("List", (62,), {}))` when `include_corp_deliveries=True`.
    """
    if sm is None:
        raise RuntimeError("ServiceManager is None")
    bal = sm.RemoteSvc("account").GetCashBalance(0)
    if not pd.is_numeric(bal):
        raise RuntimeError("account.GetCashBalance(0) returned non-numeric %r" % (bal,))
    isk = _require_finite_float(bal, "balance")

    docked_st = _require_int(docked_station_id, "docked_station_id") if docked_station_id is not None else None
    inv = sm.RemoteSvc("invbroker")
    station_list: List[int] = []
    for raw_loc in station_ids or ():
        loc_i = _require_int(raw_loc, "station_id")
        if loc_i > 0 and loc_i not in station_list:
            station_list.append(loc_i)
    locs_to_query: List[int] = list(station_list)
    ship_loc: Optional[int] = None
    if ship_id is not None:
        sh_i = _require_int(ship_id, "ship_id")
        if sh_i > 0:
            ship_loc = sh_i
            if sh_i not in locs_to_query:
                locs_to_query.append(sh_i)

    dedup_rows: List[Any] = []
    seen_item_ids: Dict[int, Any] = {}
    items_by_location: Dict[int, Dict[int, int]] = {}
    plastic_wrap_ids: List[int] = []
    corp_deliveries_rows: List[Any] = []
    seen_corp_del_ids: set = set()

    def _ingest_rows(loc_id: int, loc_rows: List[Any], *, corp_del_only: bool = False) -> None:
        if not corp_del_only:
            items_by_location[loc_id] = pd.summarize_items_by_type(loc_rows)
        for row in loc_rows:
            iid = pd.extract_int_id(row, ("itemID",), default=0)
            tid = pd.extract_int_id(row, ("typeID",), default=0)
            flag_id = pd.extract_int_id(row, ("flagID", "flag"), default=0)
            if flag_id == CORP_DELIVERIES_FLAG_ID or corp_del_only:
                if iid <= 0 or iid not in seen_corp_del_ids:
                    if iid > 0:
                        seen_corp_del_ids.add(iid)
                    corp_deliveries_rows.append(row)
            if iid > 0:
                if iid in seen_item_ids:
                    continue
                seen_item_ids[iid] = row
            dedup_rows.append(row)
            if tid == PLASTIC_WRAP_TYPE_ID and iid > 0 and iid not in plastic_wrap_ids:
                plastic_wrap_ids.append(iid)

    for loc_id in locs_to_query:
        is_remote = (
            docked_st is not None
            and loc_id != docked_st
            and loc_id != ship_loc
        )
        loc_rows = _query_location_inventory_rows(inv, loc_id, is_remote_station=is_remote)
        _ingest_rows(loc_id, loc_rows, corp_del_only=False)

    if include_corp_deliveries:
        cd_targets = [docked_st] if (docked_st is not None and docked_st > 0) else list(station_list)
        for st_id in cd_targets:
            _, cd_rows = inv.MachoBindObject(st_id, ("List", (CORP_DELIVERIES_FLAG_ID,), {}))
            if cd_rows is None:
                raise RuntimeError(
                    "invbroker.MachoBindObject(%d, List(62)) returned None" % st_id
                )
            _ingest_rows(st_id, _coerce_inventory_rows(cd_rows), corp_del_only=True)

    corp_divisions: Dict[int, float] = {}
    corp_total_isk = 0.0
    if corp_account_keys is not None:
        corp_divisions = capture_corp_wallet_divisions(sm, account_keys=corp_account_keys)
        corp_total_c = sum(pd.isk_to_cents(v) for v in corp_divisions.values())
        corp_total_isk = corp_total_c / 100.0

    return {
        "isk": isk,
        "queried_locations": locs_to_query,
        "items_by_type": pd.summarize_items_by_type(dedup_rows),
        "items_by_id": pd.extract_item_ids_by_id(dedup_rows),
        "items_by_location": items_by_location,
        "plastic_wrap_ids": sorted(plastic_wrap_ids),
        "plastic_wrap_count": len(plastic_wrap_ids),
        "corp_deliveries_by_type": pd.summarize_items_by_type(corp_deliveries_rows),
        "corp_divisions": corp_divisions,
        "corp_total_isk": corp_total_isk,
        "raw_item_count": len(dedup_rows),
    }


def _normalize_type_qty_map(raw: Optional[Dict[Any, Any]]) -> Dict[int, int]:
    out: Dict[int, int] = {}
    if not isinstance(raw, dict):
        return out
    for k, v in raw.items():
        tid = _require_int(k, "type_id")
        qty = _require_int(v, "quantity")
        if qty != 0:
            out[tid] = out.get(tid, 0) + qty
    return out


# ---------------------------------------------------------------------------
# Strict Economy & Governance Oracles
# ---------------------------------------------------------------------------


def verify_dual_wallet_and_collateral_conservation(
    party_a_before: Dict[str, Any],
    party_a_after: Dict[str, Any],
    party_b_before: Dict[str, Any],
    party_b_after: Dict[str, Any],
    *,
    stated_fees_isk: float = 0.0,
    escrow_delta_isk: float = 0.0,
    escrowed_items_by_type: Optional[Dict[Any, Any]] = None,
    consumed_items_by_type: Optional[Dict[Any, Any]] = None,
    tolerance_isk: float = DEFAULT_TOLERANCE_ISK,
    expected_a_isk_delta: Optional[float] = None,
    expected_b_isk_delta: Optional[float] = None,
    expected_plastic_wrap_count: Optional[int] = None,
    expected_delivery_station_id: Optional[int] = None,
    expected_delivered_items_by_type: Optional[Dict[Any, Any]] = None,
) -> Dict[str, Any]:
    """Verifies dual-wallet, escrow/collateral, item, plastic-wrap, and delivery conservation.

    Builds directly on `partner_driver.verify_two_party_conservation` by treating
    `stated_fees_isk + escrow_delta_isk` as the accounted net outflow from the two
    personal wallets into fees and active contract escrow (or negative when escrow
    settles back into wallets).
    """
    errors: List[str] = []
    try:
        fees_c = pd.isk_to_cents(stated_fees_isk)
        escrow_c = pd.isk_to_cents(escrow_delta_isk)
        tol_c = max(0, pd.isk_to_cents(tolerance_isk))
        accounted_outflow_isk = (fees_c + escrow_c) / 100.0

        # Plastic wraps (typeID 3468) are transient courier containers created on AcceptContract
        # and removed on CompleteContract; verify their exact expected count separately and
        # exclude them from raw item-type conservation only when explicitly accounted for.
        def _strip_wrap(snap: Dict[str, Any]) -> Dict[str, Any]:
            if expected_plastic_wrap_count is None:
                return snap
            copy_snap = dict(snap)
            raw_types = dict(snap.get("items_by_type") or {})
            raw_types.pop(PLASTIC_WRAP_TYPE_ID, None)
            raw_types.pop(str(PLASTIC_WRAP_TYPE_ID), None)
            copy_snap["items_by_type"] = raw_types
            return copy_snap

        base = pd.verify_two_party_conservation(
            _strip_wrap(party_a_before),
            _strip_wrap(party_a_after),
            _strip_wrap(party_b_before),
            _strip_wrap(party_b_after),
            stated_fees_isk=accounted_outflow_isk,
            escrowed_items_by_type=escrowed_items_by_type,
            consumed_items_by_type=consumed_items_by_type,
            tolerance_isk=tol_c / 100.0,
            expected_a_isk_delta=expected_a_isk_delta,
            expected_b_isk_delta=expected_b_isk_delta,
        )
        errors.extend(base.get("errors") or [])
        isk_ok = bool(base.get("isk_conserved", False))
        items_ok = bool(base.get("items_conserved", False))

        if expected_plastic_wrap_count is not None:
            exp_wraps = _require_int(expected_plastic_wrap_count, "expected_plastic_wrap_count")

            def _party_wrap_count(snap: Dict[str, Any]) -> int:
                if "plastic_wrap_count" in snap and snap["plastic_wrap_count"] is not None:
                    return _require_int(snap["plastic_wrap_count"], "plastic_wrap_count")
                raw_types = snap.get("items_by_type") or {}
                raw_val = raw_types.get(
                    PLASTIC_WRAP_TYPE_ID,
                    raw_types.get(str(PLASTIC_WRAP_TYPE_ID), 0),
                )
                return _require_int(raw_val, "plastic_wrap_count")

            wraps_a = _party_wrap_count(party_a_after)
            wraps_b = _party_wrap_count(party_b_after)
            total_wraps = wraps_a + wraps_b
            if total_wraps != exp_wraps:
                items_ok = False
                errors.append(
                    "Plastic Wrap (3468) count mismatch: actual=%d expected=%d (a=%d, b=%d)"
                    % (total_wraps, exp_wraps, wraps_a, wraps_b)
                )

        if expected_delivery_station_id is not None and expected_delivered_items_by_type:
            dest_st = _require_int(expected_delivery_station_id, "expected_delivery_station_id")
            exp_del = _normalize_type_qty_map(expected_delivered_items_by_type)
            a_locs_before = party_a_before.get("items_by_location") or {}
            a_locs_after = party_a_after.get("items_by_location") or {}
            dest_before = _normalize_type_qty_map(
                a_locs_before.get(dest_st) or a_locs_before.get(str(dest_st)) or {}
            )
            dest_after = _normalize_type_qty_map(
                a_locs_after.get(dest_st) or a_locs_after.get(str(dest_st)) or {}
            )
            for tid, exp_qty in exp_del.items():
                got_delta = dest_after.get(tid, 0) - dest_before.get(tid, 0)
                if got_delta != exp_qty:
                    items_ok = False
                    errors.append(
                        "Courier delivery at station %d for typeID=%d mismatch: delta=%+d expected=%+d"
                        % (dest_st, tid, got_delta, exp_qty)
                    )
    except (ValueError, TypeError, AttributeError) as exc:
        return {
            "ok": False,
            "isk_conserved": False,
            "items_conserved": False,
            "errors": errors + [str(exc)],
        }

    return {
        "ok": bool(isk_ok and items_ok and not errors),
        "isk_conserved": isk_ok,
        "items_conserved": items_ok,
        "isk_before_total": base.get("isk_before_total"),
        "isk_after_total": base.get("isk_after_total"),
        "stated_fees_isk": fees_c / 100.0,
        "escrow_delta_isk": escrow_c / 100.0,
        "isk_discrepancy_isk": base.get("isk_discrepancy_isk"),
        "a_isk_delta": base.get("a_isk_delta"),
        "b_isk_delta": base.get("b_isk_delta"),
        "item_deltas_by_type": base.get("item_deltas_by_type"),
        "errors": errors,
    }


def verify_corp_multi_division_auction_conservation(
    issuer_before: Dict[str, Any],
    issuer_after: Dict[str, Any],
    bidder_personal_before: Dict[str, Any],
    bidder_personal_after: Dict[str, Any],
    corp_divs_before: Dict[int, float],
    corp_divs_after: Dict[int, float],
    *,
    escrow_before_isk: float = 0.0,
    escrow_after_isk: float = 0.0,
    stated_fees_isk: float = 0.0,
    expected_division_deltas: Optional[Dict[int, float]] = None,
    expected_issuer_isk_delta: Optional[float] = None,
    expected_bidder_personal_delta: float = 0.0,
    expected_corp_deliveries_delta_by_type: Optional[Dict[Any, Any]] = None,
    escrowed_items_by_type: Optional[Dict[Any, Any]] = None,
    tolerance_isk: float = DEFAULT_TOLERANCE_ISK,
    forbid_negative_divisions: bool = True,
) -> Dict[str, Any]:
    """Verifies `#1478` / `ECO-109` & `ECO-110` corporate multi-division auction conservation.

    Checks across ALL corporate wallet divisions (`1000..1006`), personal wallets of both
    issuer and corporate bidder, active auction/deposit escrow, and corporate deliveries:
      - `(issuer + bidder_personal + sum(corp_divs) + escrow)_before
         - (issuer + bidder_personal + sum(corp_divs) + escrow)_after == stated_fees`
      - Zero silent clamping / negative division balances.
      - Exact per-division delta matching when `expected_division_deltas` is supplied
        (catching originating-division misdirection and unrefunded outbids).
      - Explicit detection of ISK duplication (`ECO-109`) and escrowed bid burning (`ECO-110`).
      - Optional item conservation + `CorpDeliveries` (flag `62`) delivery verification (`ECO-112`).
    """
    errors: List[str] = []
    isk_ok = True
    items_ok = True
    division_deltas: Dict[int, float] = {}

    try:
        if not isinstance(corp_divs_before, dict) or not isinstance(corp_divs_after, dict):
            raise ValueError("corp_divs_before and corp_divs_after must be dicts")
        if not corp_divs_before or not corp_divs_after:
            raise ValueError("corp_divs_before and corp_divs_after must not be empty")

        tol_c = max(0, pd.isk_to_cents(tolerance_isk))
        iss_b_c = pd.isk_to_cents(issuer_before.get("isk"))
        iss_a_c = pd.isk_to_cents(issuer_after.get("isk"))
        bid_p_b_c = pd.isk_to_cents(bidder_personal_before.get("isk"))
        bid_p_a_c = pd.isk_to_cents(bidder_personal_after.get("isk"))
        esc_b_c = pd.isk_to_cents(escrow_before_isk)
        esc_a_c = pd.isk_to_cents(escrow_after_isk)
        fees_c = pd.isk_to_cents(stated_fees_isk)

        norm_b: Dict[int, int] = {}
        norm_a: Dict[int, int] = {}
        for k, v in corp_divs_before.items():
            ki = _require_int(k, "corp_div_key_before")
            norm_b[ki] = pd.isk_to_cents(v)
        for k, v in corp_divs_after.items():
            ki = _require_int(k, "corp_div_key_after")
            norm_a[ki] = pd.isk_to_cents(v)

        all_keys = sorted(set(norm_b.keys()) | set(norm_a.keys()))
        if set(norm_b.keys()) != set(norm_a.keys()):
            isk_ok = False
            errors.append(
                "Corporate wallet division key set changed: before=%r after=%r"
                % (sorted(norm_b.keys()), sorted(norm_a.keys()))
            )

        for key in all_keys:
            b_c = norm_b.get(key, 0)
            a_c = norm_a.get(key, 0)
            division_deltas[key] = (a_c - b_c) / 100.0
            if forbid_negative_divisions and (b_c < 0 or a_c < 0):
                isk_ok = False
                errors.append(
                    "Negative corporate wallet division balance for key %d (before=%.2f after=%.2f)"
                    % (key, b_c / 100.0, a_c / 100.0)
                )

        corp_tot_b_c = sum(norm_b.values())
        corp_tot_a_c = sum(norm_a.values())

        sys_before_c = iss_b_c + bid_p_b_c + corp_tot_b_c + esc_b_c
        sys_after_c = iss_a_c + bid_p_a_c + corp_tot_a_c + esc_a_c
        discrepancy_c = (sys_before_c - sys_after_c) - fees_c

        if abs(discrepancy_c) > tol_c:
            isk_ok = False
            if discrepancy_c < 0:
                errors.append(
                    "ECO-109 ISK duplication detected across corp multi-division auction: "
                    "minted=%.2f ISK (before=%.2f after=%.2f stated_fees=%.2f)"
                    % (
                        (-discrepancy_c) / 100.0,
                        sys_before_c / 100.0,
                        sys_after_c / 100.0,
                        fees_c / 100.0,
                    )
                )
            else:
                errors.append(
                    "Escrowed ISK burned/lost across corp multi-division auction: "
                    "lost=%.2f ISK (before=%.2f after=%.2f stated_fees=%.2f)"
                    % (
                        discrepancy_c / 100.0,
                        sys_before_c / 100.0,
                        sys_after_c / 100.0,
                        fees_c / 100.0,
                    )
                )

        iss_delta_c = iss_a_c - iss_b_c
        bid_p_delta_c = bid_p_a_c - bid_p_b_c
        exp_bp_c = pd.isk_to_cents(expected_bidder_personal_delta)
        if abs(bid_p_delta_c - exp_bp_c) > tol_c:
            isk_ok = False
            errors.append(
                "Corporate bidder personal wallet unexpectedly mutated: delta=%.2f expected=%.2f"
                % (bid_p_delta_c / 100.0, exp_bp_c / 100.0)
            )

        if expected_issuer_isk_delta is not None:
            exp_iss_c = pd.isk_to_cents(expected_issuer_isk_delta)
            if abs(iss_delta_c - exp_iss_c) > tol_c:
                isk_ok = False
                errors.append(
                    "Issuer ISK delta %.2f != expected %.2f"
                    % (iss_delta_c / 100.0, exp_iss_c / 100.0)
                )

        if expected_division_deltas is not None:
            exp_div_c: Dict[int, int] = {}
            for k, v in expected_division_deltas.items():
                exp_div_c[_require_int(k, "expected_division_key")] = pd.isk_to_cents(v)
            for key in sorted(set(all_keys) | set(exp_div_c.keys())):
                actual_dc = norm_a.get(key, 0) - norm_b.get(key, 0)
                want_dc = exp_div_c.get(key, 0)
                if abs(actual_dc - want_dc) > tol_c:
                    isk_ok = False
                    errors.append(
                        "Corp division %d delta %.2f != expected %.2f (before=%.2f after=%.2f)"
                        % (
                            key,
                            actual_dc / 100.0,
                            want_dc / 100.0,
                            norm_b.get(key, 0) / 100.0,
                            norm_a.get(key, 0) / 100.0,
                        )
                    )

        # Item conservation & CorpDeliveries (flag 62) check if item snapshots or deliveries provided.
        if (
            "items_by_type" in issuer_before
            and "items_by_type" in issuer_after
            and "items_by_type" in bidder_personal_before
            and "items_by_type" in bidder_personal_after
        ):
            item_res = pd.verify_two_party_conservation(
                {"isk": 0.0, "items_by_type": issuer_before.get("items_by_type"), "items_by_id": issuer_before.get("items_by_id")},
                {"isk": 0.0, "items_by_type": issuer_after.get("items_by_type"), "items_by_id": issuer_after.get("items_by_id")},
                {"isk": 0.0, "items_by_type": bidder_personal_before.get("items_by_type"), "items_by_id": bidder_personal_before.get("items_by_id")},
                {"isk": 0.0, "items_by_type": bidder_personal_after.get("items_by_type"), "items_by_id": bidder_personal_after.get("items_by_id")},
                stated_fees_isk=0.0,
                escrowed_items_by_type=escrowed_items_by_type,
            )
            if not item_res.get("items_conserved", False):
                items_ok = False
                errors.extend(item_res.get("errors") or ["Item conservation failed in corp auction"])

        if expected_corp_deliveries_delta_by_type:
            exp_cd = _normalize_type_qty_map(expected_corp_deliveries_delta_by_type)
            cd_before = _normalize_type_qty_map(bidder_personal_before.get("corp_deliveries_by_type"))
            cd_after = _normalize_type_qty_map(bidder_personal_after.get("corp_deliveries_by_type"))
            for tid, want_qty in exp_cd.items():
                got_qty = cd_after.get(tid, 0) - cd_before.get(tid, 0)
                if got_qty != want_qty:
                    items_ok = False
                    errors.append(
                        "CorpDeliveries (flag 62) delta for typeID=%d mismatch: actual=%+d expected=%+d"
                        % (tid, got_qty, want_qty)
                    )
    except (ValueError, TypeError, AttributeError) as exc:
        return {
            "ok": False,
            "isk_conserved": False,
            "items_conserved": False,
            "division_deltas": division_deltas,
            "errors": errors + [str(exc)],
        }

    return {
        "ok": bool(isk_ok and items_ok and not errors),
        "isk_conserved": isk_ok,
        "items_conserved": items_ok,
        "system_isk_before": sys_before_c / 100.0,
        "system_isk_after": sys_after_c / 100.0,
        "stated_fees_isk": fees_c / 100.0,
        "isk_discrepancy_isk": discrepancy_c / 100.0,
        "issuer_isk_delta": iss_delta_c / 100.0,
        "bidder_personal_isk_delta": bid_p_delta_c / 100.0,
        "division_deltas": division_deltas,
        "errors": errors,
    }


def verify_corp_governance_and_economy(
    *,
    founder_char_id: int,
    partner_char_id: int,
    founder_isk_before: float,
    founder_isk_after: float,
    partner_isk_before: float,
    partner_isk_after: float,
    corp_total_isk_before: float,
    corp_total_isk_after: float,
    registration_fee_isk: float,
    office_fee_isk: float,
    recruitment_ad_fee_isk: float,
    corp_id: int,
    ceo_id: int,
    member_ids: Sequence[int],
    office_id: int,
    office_station_id: int,
    expected_station_id: int,
    ad_id: int,
    application_id: int,
    application_status: str,
    partner_corp_id_after: int,
    initial_total_shares: int,
    shares_by_holder: Dict[int, int],
    vote_case_id: int,
    vote_ballots: Sequence[Dict[str, Any]],
    expected_voter_weights: Dict[int, int],
    expected_voter_options: Optional[Dict[int, int]] = None,
    expected_shares_by_holder: Optional[Dict[int, int]] = None,
    tolerance_isk: float = DEFAULT_TOLERANCE_ISK,
) -> Dict[str, Any]:
    """Verifies all Probe 13 economy, membership, office, ad, share, and voting invariants."""
    errors: List[str] = []
    isk_ok = True
    governance_ok = True
    shares_ok = True
    voting_ok = True

    try:
        f_cid = _require_int(founder_char_id, "founder_char_id")
        p_cid = _require_int(partner_char_id, "partner_char_id")
        c_id = _require_int(corp_id, "corp_id")
        ceo = _require_int(ceo_id, "ceo_id")
        off_id = _require_int(office_id, "office_id")
        off_st = _require_int(office_station_id, "office_station_id")
        exp_st = _require_int(expected_station_id, "expected_station_id")
        rec_ad_id = _require_int(ad_id, "ad_id")
        app_id = _require_int(application_id, "application_id")
        p_corp_after = _require_int(partner_corp_id_after, "partner_corp_id_after")
        init_shares = _require_int(initial_total_shares, "initial_total_shares")
        vc_id = _require_int(vote_case_id, "vote_case_id")

        tol_c = max(0, pd.isk_to_cents(tolerance_isk))
        f_b_c = pd.isk_to_cents(founder_isk_before)
        f_a_c = pd.isk_to_cents(founder_isk_after)
        p_b_c = pd.isk_to_cents(partner_isk_before)
        p_a_c = pd.isk_to_cents(partner_isk_after)
        c_b_c = pd.isk_to_cents(corp_total_isk_before)
        c_a_c = pd.isk_to_cents(corp_total_isk_after)
        reg_c = pd.isk_to_cents(registration_fee_isk)
        off_c = pd.isk_to_cents(office_fee_isk)
        ad_c = pd.isk_to_cents(recruitment_ad_fee_isk)

        total_before_c = f_b_c + p_b_c + c_b_c
        total_after_c = f_a_c + p_a_c + c_a_c
        stated_fees_c = reg_c + off_c + ad_c
        isk_disc_c = (total_before_c - total_after_c) - stated_fees_c
        if abs(isk_disc_c) > tol_c:
            isk_ok = False
            errors.append(
                "Corp lifecycle ISK conservation violated: before=%.2f after=%.2f "
                "stated_fees=%.2f (reg=%.2f office=%.2f ad=%.2f) discrepancy=%.2f"
                % (
                    total_before_c / 100.0,
                    total_after_c / 100.0,
                    stated_fees_c / 100.0,
                    reg_c / 100.0,
                    off_c / 100.0,
                    ad_c / 100.0,
                    isk_disc_c / 100.0,
                )
            )
        if abs(p_a_c - p_b_c) > tol_c:
            isk_ok = False
            errors.append(
                "Partner ISK balance unexpectedly changed during corp probe: delta=%.2f"
                % ((p_a_c - p_b_c) / 100.0)
            )
        if c_a_c < 0:
            isk_ok = False
            errors.append("Negative corporation wallet total after probe: %.2f" % (c_a_c / 100.0))

        # Governance checks
        if c_id <= 0:
            governance_ok = False
            errors.append("Invalid founded corporationID=%d" % c_id)
        if ceo != f_cid:
            governance_ok = False
            errors.append("Corp CEO mismatch: ceoID=%d != founder=%d" % (ceo, f_cid))
        norm_members = sorted({_require_int(m, "member_id") for m in (member_ids or ())})
        if f_cid not in norm_members or p_cid not in norm_members:
            governance_ok = False
            errors.append(
                "Expected both founder (%d) and partner (%d) in corp members %r"
                % (f_cid, p_cid, norm_members)
            )
        if off_id <= 0 or off_st != exp_st:
            governance_ok = False
            errors.append(
                "Office rental invalid: office_id=%d station_id=%d expected_station=%d"
                % (off_id, off_st, exp_st)
            )
        if rec_ad_id <= 0:
            governance_ok = False
            errors.append("Invalid recruitment adID=%d" % rec_ad_id)
        if app_id <= 0 or str(application_status).lower() != "accepted":
            governance_ok = False
            errors.append(
                "Corp application not accepted: application_id=%d status=%r"
                % (app_id, application_status)
            )
        if p_corp_after != c_id:
            governance_ok = False
            errors.append(
                "Partner corporationID=%d != founded corp_id=%d after application acceptance"
                % (p_corp_after, c_id)
            )

        # Share conservation check
        total_shares_actual = 0
        normalized_shares: Dict[int, int] = {}
        for raw_holder, raw_cnt in (shares_by_holder or {}).items():
            h_id = _require_int(raw_holder, "shareholder_id")
            cnt = _require_int(raw_cnt, "share_count")
            if cnt < 0:
                shares_ok = False
                errors.append("Negative share count %d for holder %d" % (cnt, h_id))
            normalized_shares[h_id] = cnt
            total_shares_actual += cnt
        if init_shares <= 0 or total_shares_actual != init_shares:
            shares_ok = False
            errors.append(
                "Share conservation violated: total_shares=%d != initial_total=%d (by_holder=%r)"
                % (total_shares_actual, init_shares, shares_by_holder)
            )
        if expected_shares_by_holder is not None:
            exp_share_map: Dict[int, int] = {}
            for raw_h, raw_exp in expected_shares_by_holder.items():
                exp_share_map[_require_int(raw_h, "expected_shareholder_id")] = _require_int(
                    raw_exp, "expected_share_count"
                )
            for h_id, exp_cnt in exp_share_map.items():
                got_cnt = normalized_shares.get(h_id, 0)
                if got_cnt != exp_cnt:
                    shares_ok = False
                    errors.append(
                        "Shareholder %d balance mismatch: actual=%d expected=%d"
                        % (h_id, got_cnt, exp_cnt)
                    )
            for h_id, got_cnt in normalized_shares.items():
                if h_id not in exp_share_map and got_cnt != 0:
                    shares_ok = False
                    errors.append(
                        "Unexpected non-zero shareholding for holder %d: %d" % (h_id, got_cnt)
                    )

        # Shareholder vote checks
        if vc_id <= 0:
            voting_ok = False
            errors.append("Invalid voteCaseID=%d" % vc_id)

        seen_voters: Dict[int, Dict[str, int]] = {}
        total_cast_weight = 0
        for b in vote_ballots or ():
            vid = _require_int(
                pd.get_field(b, "voter_id", pd.get_field(b, "characterID", None)),
                "voter_id",
            )
            opt = _require_int(
                pd.get_field(b, "option_id", pd.get_field(b, "optionID", None)),
                "option_id",
            )
            wt = _require_int(
                pd.get_field(b, "weight", pd.get_field(b, "shares", None)),
                "weight",
            )
            if vid in seen_voters:
                voting_ok = False
                errors.append("Duplicate ballot detected for voter %d on vote case %d" % (vid, vc_id))
                continue
            if wt <= 0:
                voting_ok = False
                errors.append("Non-positive ballot weight %d for voter %d" % (wt, vid))
            seen_voters[vid] = {"option_id": opt, "weight": wt}
            total_cast_weight += wt

        if total_cast_weight > total_shares_actual:
            voting_ok = False
            errors.append(
                "Total cast ballot weight %d exceeds total corporation shares %d"
                % (total_cast_weight, total_shares_actual)
            )

        for raw_vid, raw_exp_wt in (expected_voter_weights or {}).items():
            vid = _require_int(raw_vid, "expected_voter_id")
            exp_wt = _require_int(raw_exp_wt, "expected_voter_weight")
            if vid not in seen_voters:
                voting_ok = False
                errors.append("Missing ballot from expected shareholder %d" % vid)
                continue
            got_wt = seen_voters[vid]["weight"]
            if got_wt != exp_wt:
                voting_ok = False
                errors.append(
                    "Shareholder %d ballot weight %d != expected %d" % (vid, got_wt, exp_wt)
                )
            if expected_voter_options is not None and vid in expected_voter_options:
                exp_opt = _require_int(expected_voter_options[vid], "expected_option_id")
                got_opt = seen_voters[vid]["option_id"]
                if got_opt != exp_opt:
                    voting_ok = False
                    errors.append(
                        "Shareholder %d voted option %d != expected %d" % (vid, got_opt, exp_opt)
                    )
    except (ValueError, TypeError, AttributeError) as exc:
        return {
            "ok": False,
            "isk_conserved": False,
            "governance_ok": False,
            "shares_conserved": False,
            "voting_ok": False,
            "errors": errors + [str(exc)],
        }

    return {
        "ok": bool(isk_ok and governance_ok and shares_ok and voting_ok and not errors),
        "isk_conserved": isk_ok,
        "governance_ok": governance_ok,
        "shares_conserved": shares_ok,
        "voting_ok": voting_ok,
        "isk_before_total": total_before_c / 100.0,
        "isk_after_total": total_after_c / 100.0,
        "stated_fees_isk": stated_fees_c / 100.0,
        "isk_discrepancy_isk": isk_disc_c / 100.0,
        "total_shares": total_shares_actual,
        "total_cast_weight": total_cast_weight,
        "errors": errors,
    }


# ---------------------------------------------------------------------------
# Probe 12 Runner: 2-Player Contracts (ItemExchange, Auction, ECO-109, Courier)
# ---------------------------------------------------------------------------


def _find_matching_item_id(
    snapshot: Dict[str, Any],
    type_id: int,
    min_qty: int,
    exclude_ids: Optional[Sequence[int]] = None,
) -> int:
    """Finds an eligible itemID in `snapshot['items_by_id']` with matching `type_id` and `qty >= min_qty`."""
    excluded = set(exclude_ids or ())
    candidates: List[Tuple[int, int]] = []
    for raw_iid, meta in (snapshot.get("items_by_id") or {}).items():
        iid = _require_int(raw_iid, "item_id")
        if iid in excluded:
            continue
        if int(meta.get("type_id", 0)) != int(type_id):
            continue
        qty = int(meta.get("qty", 0))
        if qty >= int(min_qty):
            candidates.append((qty, iid))
    if not candidates:
        raise RuntimeError(
            "No eligible item with typeID=%d qty>=%d found in snapshot (excluded=%r)"
            % (type_id, min_qty, sorted(excluded))
        )
    # Prefer exact-quantity stack first, then smallest sufficient stack.
    candidates.sort(key=lambda pair: (0 if pair[0] == int(min_qty) else 1, pair[0], pair[1]))
    return candidates[0][1]


def _resolve_offered_item(
    snapshot: Dict[str, Any],
    type_id: int,
    min_qty: int,
    explicit_item_id: Optional[int] = None,
) -> Tuple[int, int]:
    """Resolves `(item_id, qty)` from issuer snapshot, failing with RuntimeError on unknown explicit item_id."""
    items_by_id = snapshot.get("items_by_id") or {}
    if explicit_item_id is not None and int(explicit_item_id) > 0:
        cid = _require_int(explicit_item_id, "item_id")
        if cid not in items_by_id:
            raise RuntimeError(
                "Explicit item_id=%d not found in issuer inventory snapshot (available=%r)"
                % (cid, sorted(items_by_id.keys()))
            )
        return cid, int(items_by_id[cid]["qty"])
    chosen = _find_matching_item_id(snapshot, type_id, min_qty)
    return chosen, int(items_by_id[chosen]["qty"])


def _clear_session_timer_for_char(
    char_id: int,
    *,
    clear_timer_fn: Optional[Callable[[int], None]],
    primary: Optional[pd.PartnerDriver],
    partner: Optional[pd.PartnerDriver],
) -> None:
    """Clears session-change timer via explicit callback or `PartnerDriver._clear_own_session_timer()`."""
    target_id = _require_int(char_id, "char_id")
    if clear_timer_fn is not None:
        clear_timer_fn(target_id)
        return
    matching_drv: Optional[pd.PartnerDriver] = None
    for drv in (primary, partner):
        if drv is not None and drv.char_id == target_id:
            matching_drv = drv
            if getattr(drv, "_gm_clear_timer_fn", None) is not None:
                drv._clear_own_session_timer()
                return
            break
    # Fallback when only the GM driver carries `gm_clear_timer_fn` (e.g. non-GM partner session).
    for drv in (primary, partner):
        gm_fn = getattr(drv, "_gm_clear_timer_fn", None) if drv is not None else None
        if gm_fn is not None:
            gm_fn(target_char_id=target_id)
            return
    if matching_drv is not None:
        matching_drv._clear_own_session_timer()


def _move_driver_to_station_with_gm_fallback(
    driver: pd.PartnerDriver,
    station_id: int,
    *,
    solar_system_id: Optional[int] = None,
    allow_gm_travel: bool = False,
    gm_driver: Optional[pd.PartnerDriver] = None,
    clear_timer_fn: Optional[Callable[[int], None]] = None,
) -> Dict[str, Any]:
    """Moves `driver` to `station_id`, falling back to `gm_driver`'s GM `/tr` helper if needed."""
    target_st = _require_int(station_id, "station_id")
    if target_st <= 0:
        return {"ok": False, "action": "move_to_station", "error": "Invalid station_id=%r" % (station_id,)}
    if getattr(driver, "_gm_slash_fn", None) is not None or not allow_gm_travel:
        return driver.move_to_station(
            target_st,
            solar_system_id=solar_system_id,
            allow_gm_travel=allow_gm_travel,
        )
    gm_slash_fn = getattr(gm_driver, "_gm_slash_fn", None) if gm_driver is not None else None
    if gm_slash_fn is None:
        return driver.move_to_station(
            target_st,
            solar_system_id=solar_system_id,
            allow_gm_travel=allow_gm_travel,
        )
    try:
        sm = driver._require_ready_sm()
        info = sm.RemoteSvc("charMgr").GetCharacterInfo(driver.char_id)
        cur_st = pd.extract_int_id(info, ("stationID", "structureID"), default=0)
        cur_sys = pd.extract_int_id(info, ("solarSystemID",), default=0)
        target_sys = (
            _require_int(solar_system_id, "solar_system_id")
            if solar_system_id is not None
            else _require_int(cur_sys or driver.config.home_solar_system_id, "solar_system_id")
        )
        if cur_st == target_st:
            return {
                "ok": True,
                "action": "move_to_station",
                "station_id": target_st,
                "solar_system_id": cur_sys,
                "already_docked": True,
            }
        if not (cur_sys and target_sys and cur_sys != target_sys):
            return driver.move_to_station(
                target_st,
                solar_system_id=solar_system_id,
                allow_gm_travel=False,
            )
        _clear_session_timer_for_char(
            driver.char_id,
            clear_timer_fn=clear_timer_fn,
            primary=gm_driver,
            partner=driver,
        )
        if cur_st > 0:
            sm.RemoteSvc("stationSvc").Undock()
            _clear_session_timer_for_char(
                driver.char_id,
                clear_timer_fn=clear_timer_fn,
                primary=gm_driver,
                partner=driver,
            )
        tr_res = gm_slash_fn(
            "/tr %d %d" % (driver.char_id, target_st),
            target_char_id=driver.char_id,
        )
        if isinstance(tr_res, dict) and tr_res.get("ok") is False:
            return {
                "ok": False,
                "action": "move_to_station",
                "error": "GM /tr fallback failed: %s" % (tr_res.get("error") or tr_res),
            }
        gm_advance_fn = getattr(gm_driver, "_gm_advance_clock_fn", None)
        if gm_advance_fn is not None:
            gm_advance_fn(12, target_char_id=driver.char_id)
        _clear_session_timer_for_char(
            driver.char_id,
            clear_timer_fn=clear_timer_fn,
            primary=gm_driver,
            partner=driver,
        )
        dock_rep = sm.RemoteSvc("stationSvc").Dock(target_st)
        _clear_session_timer_for_char(
            driver.char_id,
            clear_timer_fn=clear_timer_fn,
            primary=gm_driver,
            partner=driver,
        )
        post_info = sm.RemoteSvc("charMgr").GetCharacterInfo(driver.char_id)
        post_st = pd.extract_int_id(post_info, ("stationID", "structureID"), default=0)
        if post_st != target_st:
            return {
                "ok": False,
                "action": "move_to_station",
                "error": "Expected stationID=%d after Dock, got %r" % (target_st, post_st),
                "server_reply": pd.to_json_safe(dock_rep),
            }
        return {
            "ok": True,
            "action": "move_to_station",
            "station_id": post_st,
            "solar_system_id": pd.extract_int_id(post_info, ("solarSystemID",), default=target_sys),
            "server_reply": pd.to_json_safe(dock_rep),
            "used_gm_fallback": True,
        }
    except Exception as exc:
        return {"ok": False, "action": "move_to_station", "error": str(exc)}


def _get_active_ship_id(driver: pd.PartnerDriver) -> int:
    info = driver.sm.RemoteSvc("charMgr").GetCharacterInfo(driver.char_id)
    ship_id = pd.extract_int_id(info, ("shipID",), default=0)
    if ship_id <= 0:
        raise RuntimeError("Character %d has no active shipID in GetCharacterInfo" % driver.char_id)
    return ship_id


class ContractsProbe12Runner(object):
    """Deterministic 2-player runner for Probe 12 (`contracts_exchange_auction_courier_2p`).

    Operates two `PartnerDriver` sessions (`primary` = issuer, `partner` = acceptor/bidder/courier)
    and verifies conservation across every sub-phase:
      - 12A: Private Item Exchange
      - 12B: Public Auction (`PlaceBid` -> buyout)
      - 12C: Corporate Multi-Division Auction Outbid / Re-bid Conservation (`#1478` / `ECO-109`)
      - 12D: 1-Jump Courier (`AcceptContract` -> Plastic Wrap `3468` transport -> `CompleteContract`)
    """

    def __init__(
        self,
        primary: pd.PartnerDriver,
        partner: pd.PartnerDriver,
        spec: Optional[Dict[str, Any]] = None,
        *,
        clear_timer_fn: Optional[Callable[[int], None]] = None,
        allow_gm_courier_travel: Optional[bool] = None,
        courier_travel_fn: Optional[Callable[[pd.PartnerDriver, int, int], Dict[str, Any]]] = None,
        corp_account_keys: Sequence[int] = CORP_WALLET_ACCOUNT_KEYS,
    ) -> None:
        self.primary = primary
        self.partner = partner
        self.spec = spec if spec is not None else load_probe_spec(PROBE_12_SPEC_PATH)
        self.cfg = dict(self.spec.get("probe_config") or {})
        self.clear_timer_fn = clear_timer_fn
        if allow_gm_courier_travel is None:
            cour_cfg = dict(self.cfg.get("courier_1jump") or {})
            self.allow_gm_courier_travel = bool(cour_cfg.get("allow_gm_courier_travel", False))
        else:
            self.allow_gm_courier_travel = bool(allow_gm_courier_travel)
        self.courier_travel_fn = courier_travel_fn
        self.corp_account_keys = tuple(int(k) for k in corp_account_keys)

    def _clear_timer(self, char_id: int) -> None:
        _clear_session_timer_for_char(
            char_id,
            clear_timer_fn=self.clear_timer_fn,
            primary=self.primary,
            partner=self.partner,
        )

    def _ensure_both_ready(self) -> None:
        for label, drv in (("primary", self.primary), ("partner", self.partner)):
            if drv.sm is None:
                res = drv.ensure_ready()
                if not res.get("ok"):
                    raise RuntimeError("%s ensure_ready failed: %s" % (label, res.get("error")))

    def _create_contract(self, driver: pd.PartnerDriver, payload: Dict[str, Any]) -> Tuple[int, Any]:
        rep = driver.sm.RemoteSvc("contractProxy").CreateContract(payload)
        cid = _extract_contract_id(rep)
        if cid <= 0:
            raise RuntimeError("CreateContract returned invalid contractID: %r" % (rep,))
        return cid, rep

    def setup_partner_corp_divisions(
        self,
        *,
        corp_name: Optional[str] = None,
        corp_ticker: Optional[str] = None,
        corp_description: str = "Probe 12C ECO-109 Partner Trading Corporation",
        corp_url: str = "https://evomu.local/probe12c",
        tax_rate: float = 0.05,
        expected_registration_fee_isk: float = CORP_REGISTRATION_FEE_ISK,
    ) -> Dict[str, Any]:
        """Founds partner's player corp and seeds divisions 1000/1001/1002 via real server RPCs.

        Against the real server, `account.GiveCash` hardcodes `corp.credit_division(1, amount)`
        (`wallet_serverops.rs:1710-1711`) and can ONLY credit division `1000`. Therefore this
        helper:
          1. Founds the player corporation via `corpRegistry.AddCorporation` (`1000..1006=0`).
          2. Donates total treasury ISK (`1,550,000` ISK) into division `1000` via `account.GiveCash`.
          3. Transfers `250,000` ISK to division `1001` and `800,000` ISK to division `1002` via
             `account.GiveCashFromCorpAccount`, leaving `1000=500,000`, `1001=250,000`,
             `1002=800,000`, and `1003..1006=0`.
        """
        self._ensure_both_ready()
        c_cfg = dict(self.cfg.get("corp_multidiv_auction_eco109") or {})
        div1_key = _require_int(c_cfg.get("division_1_key", 1000), "division_1_key")
        div2_key = _require_int(c_cfg.get("division_2_key", 1001), "division_2_key")
        div3_key = _require_int(c_cfg.get("division_3_key", 1002), "division_3_key")
        if div1_key != 1000:
            raise ValueError("account.GiveCash only credits division 1000, got division_1_key=%d" % div1_key)
        if len({div1_key, div2_key, div3_key}) != 3 or any(
            k not in self.corp_account_keys for k in (div1_key, div2_key, div3_key)
        ):
            raise ValueError(
                "Invalid division keys (%d, %d, %d) for corp_account_keys=%r"
                % (div1_key, div2_key, div3_key, self.corp_account_keys)
            )

        div1_isk = _require_finite_float(c_cfg.get("division_1_initial_isk", 500000.0), "division_1_initial_isk", non_negative=True)
        div2_isk = _require_finite_float(c_cfg.get("division_2_initial_isk", 250000.0), "division_2_initial_isk", non_negative=True)
        div3_isk = _require_finite_float(c_cfg.get("division_3_initial_isk", 800000.0), "division_3_initial_isk", non_negative=True)
        reg_fee_isk = _require_finite_float(expected_registration_fee_isk, "expected_registration_fee_isk", non_negative=True)
        rate = _require_finite_float(tax_rate, "tax_rate", non_negative=True)

        div1_c = pd.isk_to_cents(div1_isk)
        div2_c = pd.isk_to_cents(div2_isk)
        div3_c = pd.isk_to_cents(div3_isk)
        total_seed_c = div1_c + div2_c + div3_c
        total_seed_isk = total_seed_c / 100.0
        reg_fee_c = pd.isk_to_cents(reg_fee_isk)

        acct = self.partner.sm.RemoteSvc("account")
        partner_isk_before = _require_finite_float(acct.GetCashBalance(0), "partner_isk_before")

        self._clear_timer(self.partner.char_id)
        c_name = str(corp_name or ("Probe 12 Partner Corp %d" % self.partner.char_id)).strip()
        c_ticker = str(corp_ticker or ("P12%02d" % (self.partner.char_id % 100))).strip()
        add_rep = self.partner.sm.RemoteSvc("corpRegistry").AddCorporation(
            c_name, c_ticker, corp_description, corp_url, rate
        )
        corp_id = pd.extract_int_id(add_rep, ("corporationID", "corpID", "id"), default=0)
        if corp_id <= 0:
            return {
                "ok": False,
                "phase": "setup_partner_corp_divisions",
                "error": "AddCorporation returned invalid corporationID: %r" % (add_rep,),
            }
        self._clear_timer(self.partner.char_id)

        partner_isk_after_found = _require_finite_float(acct.GetCashBalance(0), "partner_isk_after_found")
        reg_debit_c = pd.isk_to_cents(partner_isk_before) - pd.isk_to_cents(partner_isk_after_found)
        if abs(reg_debit_c - reg_fee_c) > 1:
            return {
                "ok": False,
                "phase": "setup_partner_corp_divisions",
                "corp_id": corp_id,
                "error": "AddCorporation registration fee debit %.2f != expected %.2f"
                % (reg_debit_c / 100.0, reg_fee_isk),
            }

        if total_seed_c > 0:
            acct.GiveCash(corp_id, total_seed_isk, "Probe 12C ECO-109 corp treasury seed")
        for dest_key, dest_c in ((div2_key, div2_c), (div3_key, div3_c)):
            if dest_c > 0:
                acct.GiveCashFromCorpAccount(
                    corp_id,
                    dest_c / 100.0,
                    div1_key,
                    dest_key,
                    "Probe 12C ECO-109 division %d seed" % dest_key,
                )

        divs = capture_corp_wallet_divisions(self.partner.sm, account_keys=self.corp_account_keys)
        partner_isk_after = _require_finite_float(acct.GetCashBalance(0), "partner_isk_after")
        expected_divs_c: Dict[int, int] = {k: 0 for k in self.corp_account_keys}
        expected_divs_c[div1_key] = div1_c
        expected_divs_c[div2_key] = div2_c
        expected_divs_c[div3_key] = div3_c

        mismatches: List[str] = []
        for k in self.corp_account_keys:
            got_c = pd.isk_to_cents(divs.get(k, 0.0))
            want_c = expected_divs_c[k]
            if abs(got_c - want_c) > 1:
                mismatches.append("division %d=%.2f != expected %.2f" % (k, got_c / 100.0, want_c / 100.0))

        seed_debit_c = pd.isk_to_cents(partner_isk_after_found) - pd.isk_to_cents(partner_isk_after)
        corp_sum_c = sum(pd.isk_to_cents(v) for v in divs.values())
        if abs(seed_debit_c - total_seed_c) > 1 or abs(corp_sum_c - total_seed_c) > 1:
            mismatches.append(
                "treasury seed conservation mismatch (personal_debit=%.2f corp_sum=%.2f expected=%.2f)"
                % (seed_debit_c / 100.0, corp_sum_c / 100.0, total_seed_isk)
            )

        if mismatches:
            return {
                "ok": False,
                "phase": "setup_partner_corp_divisions",
                "corp_id": corp_id,
                "corp_divisions": divs,
                "error": "Corp division seeding failed: %s" % "; ".join(mismatches),
            }

        return {
            "ok": True,
            "phase": "setup_partner_corp_divisions",
            "corp_id": corp_id,
            "registration_fee_isk": reg_debit_c / 100.0,
            "total_treasury_seeded_isk": total_seed_isk,
            "corp_divisions": divs,
            "partner_isk_before": partner_isk_before,
            "partner_isk_after": partner_isk_after,
            "add_corporation_reply": pd.to_json_safe(add_rep),
            "error": None,
        }

    def run_private_item_exchange(self, item_id: Optional[int] = None) -> Dict[str, Any]:
        """Executes Phase 12A: private ItemExchange creation, acceptance, and conservation oracle."""
        self._ensure_both_ready()
        ex_cfg = dict(self.cfg.get("private_exchange") or {})
        start_st = _require_int(self.cfg.get("start_station_id", JITA_STATION_ID), "start_station_id")
        type_id = _require_int(self.cfg.get("item_type_id", TRITANIUM_TYPE_ID), "item_type_id")
        price_isk = _require_finite_float(ex_cfg.get("price_isk", 120000.0), "price_isk", non_negative=True)
        reward_isk = _require_finite_float(ex_cfg.get("reward_isk", 0.0), "reward_isk", non_negative=True)
        qty = _require_int(ex_cfg.get("quantity", 250), "quantity")

        fees = compute_contract_fees(
            "ItemExchange",
            "Personal",
            assignee_id=self.partner.char_id,
            price_isk=price_isk,
        )
        a_before = capture_multi_location_party_snapshot(self.primary.sm, [start_st])
        b_before = capture_multi_location_party_snapshot(self.partner.sm, [start_st])

        chosen_item_id, offered_qty = _resolve_offered_item(
            a_before, type_id, qty, explicit_item_id=item_id
        )

        payload = {
            "type": "ItemExchange",
            "availability": "Personal",
            "assigneeID": self.partner.char_id,
            "startStationID": start_st,
            "endStationID": start_st,
            "price": price_isk,
            "reward": reward_isk,
            "collateral": 0.0,
            "title": "Probe 12A Private Item Exchange",
            "itemList": [chosen_item_id],
            "forCorp": False,
        }
        cid, create_rep = self._create_contract(self.primary, payload)

        # Verify mid-state escrow before partner accepts
        a_mid = capture_multi_location_party_snapshot(self.primary.sm, [start_st])
        b_mid = capture_multi_location_party_snapshot(self.partner.sm, [start_st])
        mid_cons = verify_dual_wallet_and_collateral_conservation(
            a_before,
            a_mid,
            b_before,
            b_mid,
            stated_fees_isk=fees["broker_fee_isk"],
            escrow_delta_isk=reward_isk,
            escrowed_items_by_type={type_id: offered_qty},
            expected_a_isk_delta=-(fees["broker_fee_isk"] + reward_isk),
            expected_b_isk_delta=0.0,
        )
        if not mid_cons["ok"]:
            return {
                "ok": False,
                "phase": "private_item_exchange",
                "contract_id": cid,
                "error": "Mid-escrow conservation failed: %s" % "; ".join(mid_cons["errors"]),
                "mid_conservation": mid_cons,
            }

        accept_res = self.partner.contract_accept(cid, for_corp=False, station_id=start_st)
        if not accept_res.get("ok"):
            return {
                "ok": False,
                "phase": "private_item_exchange",
                "contract_id": cid,
                "error": "Partner AcceptContract failed: %s" % accept_res.get("error"),
                "accept_result": accept_res,
            }
        accept_rep = accept_res.get("server_reply") or {}
        accept_status = str(pd.get_field(accept_rep, "status", "") or "")
        if accept_status != "Completed":
            return {
                "ok": False,
                "phase": "private_item_exchange",
                "contract_id": cid,
                "error": "Expected Completed status from AcceptContract, got %r" % (accept_status,),
                "accept_result": accept_res,
            }

        info_res = self.partner.contract_get_info(cid)
        raw_info_status = pd.get_field(info_res.get("server_reply"), "status", None)
        info_status_code = normalize_contract_status_code(raw_info_status)
        if not info_res.get("ok") or info_status_code != CONTRACT_STATUS_FINISHED:
            return {
                "ok": False,
                "phase": "private_item_exchange",
                "contract_id": cid,
                "error": (
                    "Expected GetContract status code %d (Finished/Completed) after AcceptContract, got %r"
                    % (CONTRACT_STATUS_FINISHED, raw_info_status)
                ),
                "info_result": info_res,
            }

        a_after = capture_multi_location_party_snapshot(self.primary.sm, [start_st])
        b_after = capture_multi_location_party_snapshot(self.partner.sm, [start_st])
        final_cons = verify_dual_wallet_and_collateral_conservation(
            a_before,
            a_after,
            b_before,
            b_after,
            stated_fees_isk=fees["broker_fee_isk"],
            escrow_delta_isk=0.0,
            expected_a_isk_delta=price_isk - reward_isk - fees["broker_fee_isk"],
            expected_b_isk_delta=reward_isk - price_isk,
        )
        b_item_gain = b_after["items_by_type"].get(type_id, 0) - b_before["items_by_type"].get(type_id, 0)
        if b_item_gain != offered_qty:
            final_cons["ok"] = False
            final_cons["items_conserved"] = False
            final_cons["errors"].append(
                "Partner received %d of typeID=%d != expected %d" % (b_item_gain, type_id, offered_qty)
            )

        return {
            "ok": bool(final_cons["ok"]),
            "phase": "private_item_exchange",
            "contract_id": cid,
            "item_id": chosen_item_id,
            "offered_qty": offered_qty,
            "fees": fees,
            "create_reply": pd.to_json_safe(create_rep),
            "accept_result": accept_res,
            "info_status_code": info_status_code,
            "mid_conservation": mid_cons,
            "conservation": final_cons,
            "error": None if final_cons["ok"] else "; ".join(final_cons["errors"]),
        }

    def run_public_auction_buyout(self, item_id: Optional[int] = None) -> Dict[str, Any]:
        """Executes Phase 12B: public Auction opening PlaceBid -> buyout PlaceBid + deposit refund."""
        self._ensure_both_ready()
        auc_cfg = dict(self.cfg.get("public_auction") or {})
        start_st = _require_int(self.cfg.get("start_station_id", JITA_STATION_ID), "start_station_id")
        type_id = _require_int(self.cfg.get("item_type_id", TRITANIUM_TYPE_ID), "item_type_id")
        start_bid = _require_finite_float(auc_cfg.get("starting_bid_isk", 200000.0), "starting_bid_isk", non_negative=True)
        open_bid = _require_finite_float(auc_cfg.get("opening_bid_isk", 250000.0), "opening_bid_isk", non_negative=True)
        buyout_isk = _require_finite_float(auc_cfg.get("buyout_isk", 500000.0), "buyout_isk", non_negative=True)
        qty = _require_int(auc_cfg.get("quantity", 100), "quantity")

        fees = compute_contract_fees("Auction", "Public", assignee_id=0, price_isk=start_bid)
        a_before = capture_multi_location_party_snapshot(self.primary.sm, [start_st])
        b_before = capture_multi_location_party_snapshot(self.partner.sm, [start_st])

        chosen_item_id, offered_qty = _resolve_offered_item(
            a_before, type_id, qty, explicit_item_id=item_id
        )

        payload = {
            "type": "Auction",
            "availability": "Public",
            "assigneeID": 0,
            "startStationID": start_st,
            "endStationID": start_st,
            "price": start_bid,
            "reward": 0.0,
            "collateral": buyout_isk,
            "title": "Probe 12B Public Auction Buyout",
            "itemList": [chosen_item_id],
            "forCorp": False,
        }
        cid, create_rep = self._create_contract(self.primary, payload)

        # Opening bid
        bid1_res = self.partner.contract_place_bid(cid, open_bid, for_corp=False, station_id=start_st)
        if not bid1_res.get("ok"):
            return {
                "ok": False,
                "phase": "public_auction",
                "contract_id": cid,
                "error": "Opening PlaceBid failed: %s" % bid1_res.get("error"),
                "bid1_result": bid1_res,
            }

        a_mid = capture_multi_location_party_snapshot(self.primary.sm, [start_st])
        b_mid = capture_multi_location_party_snapshot(self.partner.sm, [start_st])
        mid_cons = verify_dual_wallet_and_collateral_conservation(
            a_before,
            a_mid,
            b_before,
            b_mid,
            stated_fees_isk=fees["broker_fee_isk"],
            escrow_delta_isk=fees["deposit_isk"] + open_bid,
            escrowed_items_by_type={type_id: offered_qty},
            expected_a_isk_delta=-(fees["broker_fee_isk"] + fees["deposit_isk"]),
            expected_b_isk_delta=-open_bid,
        )
        if not mid_cons["ok"]:
            return {
                "ok": False,
                "phase": "public_auction",
                "contract_id": cid,
                "error": "Mid-auction escrow conservation failed: %s" % "; ".join(mid_cons["errors"]),
                "mid_conservation": mid_cons,
            }

        # Buyout bid
        bid2_res = self.partner.contract_place_bid(cid, buyout_isk, for_corp=False, station_id=start_st)
        if not bid2_res.get("ok"):
            return {
                "ok": False,
                "phase": "public_auction",
                "contract_id": cid,
                "error": "Buyout PlaceBid failed: %s" % bid2_res.get("error"),
                "bid2_result": bid2_res,
            }

        rep2 = bid2_res.get("server_reply") or {}
        if not bool(pd.get_field(rep2, "boughtOut", False)) or str(pd.get_field(rep2, "status", "")) != "Completed":
            return {
                "ok": False,
                "phase": "public_auction",
                "contract_id": cid,
                "error": "Expected boughtOut=True and status=Completed, got %r" % (rep2,),
                "bid2_result": bid2_res,
            }

        a_after = capture_multi_location_party_snapshot(self.primary.sm, [start_st])
        b_after = capture_multi_location_party_snapshot(self.partner.sm, [start_st])
        final_cons = verify_dual_wallet_and_collateral_conservation(
            a_before,
            a_after,
            b_before,
            b_after,
            stated_fees_isk=fees["broker_fee_isk"],
            escrow_delta_isk=0.0,
            expected_a_isk_delta=buyout_isk - fees["broker_fee_isk"],
            expected_b_isk_delta=-buyout_isk,
        )
        b_item_gain = b_after["items_by_type"].get(type_id, 0) - b_before["items_by_type"].get(type_id, 0)
        if b_item_gain != offered_qty:
            final_cons["ok"] = False
            final_cons["items_conserved"] = False
            final_cons["errors"].append(
                "Auction winner received %d of typeID=%d != expected %d" % (b_item_gain, type_id, offered_qty)
            )

        return {
            "ok": bool(final_cons["ok"]),
            "phase": "public_auction",
            "contract_id": cid,
            "item_id": chosen_item_id,
            "offered_qty": offered_qty,
            "fees": fees,
            "create_reply": pd.to_json_safe(create_rep),
            "bid1_result": bid1_res,
            "bid2_result": bid2_res,
            "mid_conservation": mid_cons,
            "conservation": final_cons,
            "error": None if final_cons["ok"] else "; ".join(final_cons["errors"]),
        }

    def run_corp_multidiv_auction_eco109(self, item_id: Optional[int] = None) -> Dict[str, Any]:
        """Executes Phase 12C: `#1478` / `ECO-109` corp multi-division auction conservation check.

        Verifies:
          1. Bid 1 from Corp Division 1 (`1000`) escrows exact amount.
          2. Self-outbid attempt from Corp Division 2 (`1001`) holding `< rebid_isk`
             (while `div2 + prev_bid >= rebid_isk`) FAILS CLOSED with `InsufficientFunds`,
             leaving all 7 divisions, personal wallets, and escrow untouched (zero ISK minting).
          3. Valid cross-division re-bid from sufficiently funded Division 3 (`1002`)
             atomically refunds originating Division 1 (`1000`) and debits Division 3 (`1002`).
          4. Same-division buyout from Division 3 (`1002`) reuses Division 3's own escrow,
             refunds issuer deposit, settles buyout, and delivers item to `CorpDeliveries` (62).
        """
        self._ensure_both_ready()
        c_cfg = dict(self.cfg.get("corp_multidiv_auction_eco109") or {})
        start_st = _require_int(self.cfg.get("start_station_id", JITA_STATION_ID), "start_station_id")
        type_id = _require_int(self.cfg.get("item_type_id", TRITANIUM_TYPE_ID), "item_type_id")

        start_bid = _require_finite_float(c_cfg.get("starting_bid_isk", 200000.0), "starting_bid_isk", non_negative=True)
        buyout_isk = _require_finite_float(c_cfg.get("buyout_isk", 600000.0), "buyout_isk", non_negative=True)
        qty = _require_int(c_cfg.get("quantity", 50), "quantity")
        div1_key = _require_int(c_cfg.get("division_1_key", 1000), "division_1_key")
        div2_key = _require_int(c_cfg.get("division_2_key", 1001), "division_2_key")
        div3_key = _require_int(c_cfg.get("division_3_key", 1002), "division_3_key")
        first_bid = _require_finite_float(c_cfg.get("first_corp_bid_isk", 300000.0), "first_corp_bid_isk", non_negative=True)
        insuff_rebid = _require_finite_float(c_cfg.get("insufficient_rebid_isk", 400000.0), "insufficient_rebid_isk", non_negative=True)
        valid_rebid = _require_finite_float(c_cfg.get("valid_cross_div_rebid_isk", 400000.0), "valid_cross_div_rebid_isk", non_negative=True)
        final_buyout = _require_finite_float(c_cfg.get("final_buyout_bid_isk", buyout_isk), "final_buyout_bid_isk", non_negative=True)
        expected_err_code = str(c_cfg.get("expected_rejection_code") or "InsufficientFunds")

        if pd.isk_to_cents(buyout_isk) <= 0 or pd.isk_to_cents(final_buyout) < pd.isk_to_cents(buyout_isk):
            return {
                "ok": False,
                "phase": "corp_multidiv_auction_eco109",
                "error": (
                    "Precondition failed: final_buyout_bid_isk %.2f must be >= positive buyout_isk %.2f"
                    % (final_buyout, buyout_isk)
                ),
            }

        fees = compute_contract_fees("Auction", "Public", assignee_id=0, price_isk=start_bid)

        a0 = capture_multi_location_party_snapshot(self.primary.sm, [start_st])
        b0 = capture_multi_location_party_snapshot(
            self.partner.sm,
            [start_st],
            corp_account_keys=self.corp_account_keys,
            include_corp_deliveries=True,
        )
        divs0 = dict(b0["corp_divisions"])

        # Precondition verification: never allow the ECO-109 negative test to pass vacuously.
        d1_bal_c = pd.isk_to_cents(divs0.get(div1_key, 0.0))
        d2_bal_c = pd.isk_to_cents(divs0.get(div2_key, 0.0))
        d3_bal_c = pd.isk_to_cents(divs0.get(div3_key, 0.0))
        first_bid_c = pd.isk_to_cents(first_bid)
        insuff_c = pd.isk_to_cents(insuff_rebid)
        valid_c = pd.isk_to_cents(valid_rebid)
        buyout_c = pd.isk_to_cents(final_buyout)
        if d1_bal_c < first_bid_c:
            return {
                "ok": False,
                "phase": "corp_multidiv_auction_eco109",
                "error": "Precondition failed: Division %d balance %.2f < first_bid %.2f"
                % (div1_key, d1_bal_c / 100.0, first_bid_c / 100.0),
            }
        if not (d2_bal_c < insuff_c and (d2_bal_c + first_bid_c) >= insuff_c):
            return {
                "ok": False,
                "phase": "corp_multidiv_auction_eco109",
                "error": (
                    "Precondition failed for ECO-109 guard: Division %d balance %.2f must satisfy "
                    "bal < %.2f and bal + prev_bid (%.2f) >= %.2f"
                    % (div2_key, d2_bal_c / 100.0, insuff_c / 100.0, first_bid_c / 100.0, insuff_c / 100.0)
                ),
            }
        if d3_bal_c < max(valid_c, buyout_c):
            return {
                "ok": False,
                "phase": "corp_multidiv_auction_eco109",
                "error": "Precondition failed: Division %d balance %.2f < required %.2f"
                % (div3_key, d3_bal_c / 100.0, max(valid_c, buyout_c) / 100.0),
            }

        chosen_item_id, offered_qty = _resolve_offered_item(
            a0, type_id, qty, explicit_item_id=item_id
        )

        payload = {
            "type": "Auction",
            "availability": "Public",
            "assigneeID": 0,
            "startStationID": start_st,
            "endStationID": start_st,
            "price": start_bid,
            "reward": 0.0,
            "collateral": buyout_isk,
            "title": "Probe 12C Corp Multi-Division Auction (ECO-109)",
            "itemList": [chosen_item_id],
            "forCorp": False,
        }
        cid, create_rep = self._create_contract(self.primary, payload)

        switched_account_key = False
        try:
            # Step 1: Bid from Division 1 (1000)
            self._clear_timer(self.partner.char_id)
            self.partner.sm.RemoteSvc("corpRegistry").SetAccountKey(div1_key)
            switched_account_key = True
            bid1_res = self.partner.contract_place_bid(cid, first_bid, for_corp=True, station_id=start_st)
            if not bid1_res.get("ok"):
                return {
                    "ok": False,
                    "phase": "corp_multidiv_auction_eco109",
                    "contract_id": cid,
                    "error": "Division %d opening corp PlaceBid failed: %s" % (div1_key, bid1_res.get("error")),
                    "bid1_result": bid1_res,
                }

            a1 = capture_multi_location_party_snapshot(self.primary.sm, [start_st])
            b1 = capture_multi_location_party_snapshot(
                self.partner.sm, [start_st], corp_account_keys=self.corp_account_keys, include_corp_deliveries=True
            )
            step1_cons = verify_corp_multi_division_auction_conservation(
                a0,
                a1,
                b0,
                b1,
                divs0,
                b1["corp_divisions"],
                escrow_before_isk=0.0,
                escrow_after_isk=fees["deposit_isk"] + first_bid,
                stated_fees_isk=fees["broker_fee_isk"],
                expected_division_deltas={div1_key: -first_bid},
                expected_issuer_isk_delta=-(fees["broker_fee_isk"] + fees["deposit_isk"]),
                escrowed_items_by_type={type_id: offered_qty},
            )
            if not step1_cons["ok"]:
                return {
                    "ok": False,
                    "phase": "corp_multidiv_auction_eco109",
                    "contract_id": cid,
                    "error": "Step 1 (D1 bid) conservation failed: %s" % "; ".join(step1_cons["errors"]),
                    "step1_conservation": step1_cons,
                }

            # Step 2: ECO-109 Negative Check — Switch to Division 2 (1001) and attempt insufficient re-bid.
            self._clear_timer(self.partner.char_id)
            self.partner.sm.RemoteSvc("corpRegistry").SetAccountKey(div2_key)
            eco109_res = self.partner.contract_place_bid(cid, insuff_rebid, for_corp=True, station_id=start_st)
            if eco109_res.get("ok"):
                return {
                    "ok": False,
                    "phase": "corp_multidiv_auction_eco109",
                    "contract_id": cid,
                    "error": (
                        "ECO-109 VIOLATION: insufficient cross-division re-bid from division %d "
                        "succeeded instead of failing with %s"
                        % (div2_key, expected_err_code)
                    ),
                    "eco109_result": eco109_res,
                }
            err_text = str(eco109_res.get("error") or "")
            if expected_err_code.lower() not in err_text.lower():
                return {
                    "ok": False,
                    "phase": "corp_multidiv_auction_eco109",
                    "contract_id": cid,
                    "error": "Expected %s rejection on ECO-109 re-bid, got %r" % (expected_err_code, err_text),
                    "eco109_result": eco109_res,
                }

            a2 = capture_multi_location_party_snapshot(self.primary.sm, [start_st])
            b2 = capture_multi_location_party_snapshot(
                self.partner.sm, [start_st], corp_account_keys=self.corp_account_keys, include_corp_deliveries=True
            )
            step2_cons = verify_corp_multi_division_auction_conservation(
                a1,
                a2,
                b1,
                b2,
                b1["corp_divisions"],
                b2["corp_divisions"],
                escrow_before_isk=fees["deposit_isk"] + first_bid,
                escrow_after_isk=fees["deposit_isk"] + first_bid,
                stated_fees_isk=0.0,
                expected_division_deltas={},
                expected_issuer_isk_delta=0.0,
            )
            if not step2_cons["ok"]:
                return {
                    "ok": False,
                    "phase": "corp_multidiv_auction_eco109",
                    "contract_id": cid,
                    "error": "Step 2 (ECO-109 rejected re-bid) conservation failed: %s" % "; ".join(step2_cons["errors"]),
                    "step2_conservation": step2_cons,
                }

            # Step 3: Valid cross-division re-bid from Division 3 (1002) -> must refund originating Division 1 (1000).
            self._clear_timer(self.partner.char_id)
            self.partner.sm.RemoteSvc("corpRegistry").SetAccountKey(div3_key)
            bid3_res = self.partner.contract_place_bid(cid, valid_rebid, for_corp=True, station_id=start_st)
            if not bid3_res.get("ok"):
                return {
                    "ok": False,
                    "phase": "corp_multidiv_auction_eco109",
                    "contract_id": cid,
                    "error": "Division %d valid cross-division PlaceBid failed: %s" % (div3_key, bid3_res.get("error")),
                    "bid3_result": bid3_res,
                }

            a3 = capture_multi_location_party_snapshot(self.primary.sm, [start_st])
            b3 = capture_multi_location_party_snapshot(
                self.partner.sm, [start_st], corp_account_keys=self.corp_account_keys, include_corp_deliveries=True
            )
            step3_cons = verify_corp_multi_division_auction_conservation(
                a2,
                a3,
                b2,
                b3,
                b2["corp_divisions"],
                b3["corp_divisions"],
                escrow_before_isk=fees["deposit_isk"] + first_bid,
                escrow_after_isk=fees["deposit_isk"] + valid_rebid,
                stated_fees_isk=0.0,
                expected_division_deltas={div1_key: +first_bid, div3_key: -valid_rebid},
                expected_issuer_isk_delta=0.0,
            )
            if not step3_cons["ok"]:
                return {
                    "ok": False,
                    "phase": "corp_multidiv_auction_eco109",
                    "contract_id": cid,
                    "error": "Step 3 (D1->D3 re-bid refund origin) conservation failed: %s" % "; ".join(step3_cons["errors"]),
                    "step3_conservation": step3_cons,
                }

            # Step 4: Same-division buyout from Division 3 (1002) -> reuses D3 escrow, delivers to CorpDeliveries (62).
            bid4_res = self.partner.contract_place_bid(cid, final_buyout, for_corp=True, station_id=start_st)
            if not bid4_res.get("ok"):
                return {
                    "ok": False,
                    "phase": "corp_multidiv_auction_eco109",
                    "contract_id": cid,
                    "error": "Division %d buyout PlaceBid failed: %s" % (div3_key, bid4_res.get("error")),
                    "bid4_result": bid4_res,
                }
            rep4 = bid4_res.get("server_reply") or {}
            if not bool(pd.get_field(rep4, "boughtOut", False)) or str(pd.get_field(rep4, "status", "")) != "Completed":
                return {
                    "ok": False,
                    "phase": "corp_multidiv_auction_eco109",
                    "contract_id": cid,
                    "error": "Expected corp auction buyout Completed, got %r" % (rep4,),
                    "bid4_result": bid4_res,
                }

            a4 = capture_multi_location_party_snapshot(self.primary.sm, [start_st])
            b4 = capture_multi_location_party_snapshot(
                self.partner.sm, [start_st], corp_account_keys=self.corp_account_keys, include_corp_deliveries=True
            )
            final_cons = verify_corp_multi_division_auction_conservation(
                a0,
                a4,
                b0,
                b4,
                divs0,
                b4["corp_divisions"],
                escrow_before_isk=0.0,
                escrow_after_isk=0.0,
                stated_fees_isk=fees["broker_fee_isk"],
                expected_division_deltas={div3_key: -buyout_isk},
                expected_issuer_isk_delta=buyout_isk - fees["broker_fee_isk"],
                expected_corp_deliveries_delta_by_type={type_id: offered_qty},
            )
        finally:
            if switched_account_key:
                try:
                    self._clear_timer(self.partner.char_id)
                    self.partner.sm.RemoteSvc("corpRegistry").SetAccountKey(div1_key)
                except Exception:
                    pass

        return {
            "ok": bool(final_cons["ok"]),
            "phase": "corp_multidiv_auction_eco109",
            "contract_id": cid,
            "item_id": chosen_item_id,
            "offered_qty": offered_qty,
            "fees": fees,
            "create_reply": pd.to_json_safe(create_rep),
            "eco109_rejected_error": err_text,
            "step1_conservation": step1_cons,
            "step2_conservation": step2_cons,
            "step3_conservation": step3_cons,
            "conservation": final_cons,
            "error": None if final_cons["ok"] else "; ".join(final_cons["errors"]),
        }

    def run_courier_1jump(self, item_id: Optional[int] = None) -> Dict[str, Any]:
        """Executes Phase 12D: 1-jump Courier contract with plastic wrap cargo transport and collateral conservation."""
        self._ensure_both_ready()
        cour_cfg = dict(self.cfg.get("courier_1jump") or {})
        start_st = _require_int(
            cour_cfg.get("start_station_id", self.cfg.get("start_station_id", JITA_STATION_ID)),
            "start_station_id",
        )
        end_st = _require_int(
            cour_cfg.get("end_station_id", self.cfg.get("dest_station_id", PERIMETER_STATION_ID)),
            "end_station_id",
        )
        end_sys = _require_int(
            cour_cfg.get("end_system_id", self.cfg.get("dest_system_id", PERIMETER_SYSTEM_ID)),
            "end_system_id",
        )
        type_id = _require_int(self.cfg.get("item_type_id", TRITANIUM_TYPE_ID), "item_type_id")
        reward_isk = _require_finite_float(cour_cfg.get("reward_isk", 75000.0), "reward_isk", non_negative=True)
        collateral_isk = _require_finite_float(cour_cfg.get("collateral_isk", 200000.0), "collateral_isk", non_negative=True)
        qty = _require_int(cour_cfg.get("quantity", 150), "quantity")
        num_days = _require_int(cour_cfg.get("num_days", 1), "num_days")

        if start_st == end_st:
            raise ValueError("1-jump Courier requires distinct start_station_id and end_station_id")

        fees = compute_contract_fees(
            "Courier",
            "Personal",
            assignee_id=self.partner.char_id,
            price_isk=0.0,
            collateral_isk=collateral_isk,
        )
        stations = [start_st, end_st]
        partner_ship_id = _get_active_ship_id(self.partner)

        a_before = capture_multi_location_party_snapshot(
            self.primary.sm, stations, docked_station_id=start_st
        )
        b_before = capture_multi_location_party_snapshot(
            self.partner.sm, stations, ship_id=partner_ship_id, docked_station_id=start_st
        )

        chosen_item_id, offered_qty = _resolve_offered_item(
            a_before, type_id, qty, explicit_item_id=item_id
        )

        payload = {
            "type": "Courier",
            "availability": "Personal",
            "assigneeID": self.partner.char_id,
            "startStationID": start_st,
            "endStationID": end_st,
            "price": 0.0,
            "reward": reward_isk,
            "collateral": collateral_isk,
            "numDays": num_days,
            "title": "Probe 12D 1-Jump Courier Jita -> Perimeter",
            "itemList": [chosen_item_id],
            "forCorp": False,
        }
        cid, create_rep = self._create_contract(self.primary, payload)

        # Partner accepts courier at start_st -> collateral escrowed, Plastic Wrap (3468) created
        accept_res = self.partner.contract_accept(cid, for_corp=False, station_id=start_st)
        if not accept_res.get("ok"):
            return {
                "ok": False,
                "phase": "courier_1jump",
                "contract_id": cid,
                "error": "Courier AcceptContract failed: %s" % accept_res.get("error"),
                "accept_result": accept_res,
            }
        accept_rep = accept_res.get("server_reply") or {}
        if str(pd.get_field(accept_rep, "status", "")) != "InProgress":
            return {
                "ok": False,
                "phase": "courier_1jump",
                "contract_id": cid,
                "error": "Expected InProgress status after Courier AcceptContract, got %r" % (accept_rep,),
                "accept_result": accept_res,
            }
        wrap_id = pd.extract_int_id(accept_rep, ("courierPackageID", "plasticWrapID", "wrapID"), default=0)

        a_mid = capture_multi_location_party_snapshot(
            self.primary.sm, stations, docked_station_id=start_st
        )
        b_mid = capture_multi_location_party_snapshot(
            self.partner.sm, stations, ship_id=partner_ship_id, docked_station_id=start_st
        )
        if wrap_id <= 0 and b_mid["plastic_wrap_ids"]:
            wrap_id = b_mid["plastic_wrap_ids"][0]
        if wrap_id <= 0:
            return {
                "ok": False,
                "phase": "courier_1jump",
                "contract_id": cid,
                "error": "Courier AcceptContract did not produce a Plastic Wrap (typeID 3468)",
                "accept_result": accept_res,
            }

        mid_cons = verify_dual_wallet_and_collateral_conservation(
            a_before,
            a_mid,
            b_before,
            b_mid,
            stated_fees_isk=fees["broker_fee_isk"],
            escrow_delta_isk=reward_isk + collateral_isk,
            escrowed_items_by_type={type_id: offered_qty},
            expected_a_isk_delta=-(fees["broker_fee_isk"] + reward_isk),
            expected_b_isk_delta=-collateral_isk,
            expected_plastic_wrap_count=1,
        )
        if not mid_cons["ok"]:
            return {
                "ok": False,
                "phase": "courier_1jump",
                "contract_id": cid,
                "plastic_wrap_id": wrap_id,
                "error": "Courier mid-flight conservation failed: %s" % "; ".join(mid_cons["errors"]),
                "mid_conservation": mid_cons,
            }

        # Load Plastic Wrap (3468) into partner's active ship cargo (flagID = 5)
        add_rep = self.partner.sm.RemoteSvc("invbroker").MachoBindObject(
            partner_ship_id,
            ("Add", (wrap_id, start_st, CARGO_FLAG_ID), {}),
        )
        add_inner = (
            add_rep[1]
            if isinstance(add_rep, (list, tuple)) and len(add_rep) >= 2
            else add_rep
        )
        added_id = pd.extract_int_id(add_inner, ("itemID", "id"), default=0)
        if added_id <= 0:
            return {
                "ok": False,
                "phase": "courier_1jump",
                "contract_id": cid,
                "plastic_wrap_id": wrap_id,
                "error": (
                    "Failed to load Plastic Wrap %d into ship %d cargo: Add returned %r"
                    % (wrap_id, partner_ship_id, add_rep)
                ),
            }

        # Transport 1 jump from start_st (Jita) to end_st (Perimeter)
        if self.courier_travel_fn is not None:
            travel_res = self.courier_travel_fn(self.partner, end_st, end_sys)
        else:
            travel_res = _move_driver_to_station_with_gm_fallback(
                self.partner,
                end_st,
                solar_system_id=end_sys,
                allow_gm_travel=self.allow_gm_courier_travel,
                gm_driver=self.primary,
                clear_timer_fn=self.clear_timer_fn,
            )
        if not isinstance(travel_res, dict) or not travel_res.get("ok"):
            return {
                "ok": False,
                "phase": "courier_1jump",
                "contract_id": cid,
                "plastic_wrap_id": wrap_id,
                "error": "Courier 1-jump travel to %d failed: %r" % (end_st, travel_res),
                "travel_result": travel_res,
            }

        # Complete courier contract at destination station
        comp_res = self.partner.contract_complete(cid, station_id=end_st)
        if not comp_res.get("ok"):
            return {
                "ok": False,
                "phase": "courier_1jump",
                "contract_id": cid,
                "plastic_wrap_id": wrap_id,
                "error": "Courier CompleteContract failed: %s" % comp_res.get("error"),
                "complete_result": comp_res,
            }
        comp_rep = comp_res.get("server_reply") or {}
        if str(pd.get_field(comp_rep, "status", "")) != "Completed":
            return {
                "ok": False,
                "phase": "courier_1jump",
                "contract_id": cid,
                "plastic_wrap_id": wrap_id,
                "error": "Expected Completed status after CompleteContract, got %r" % (comp_rep,),
                "complete_result": comp_res,
            }
        payout_isk = pd.get_field(comp_rep, "totalPayoutISK", None)
        if payout_isk is not None and pd.is_numeric(payout_isk):
            if abs(pd.isk_to_cents(payout_isk) - pd.isk_to_cents(collateral_isk + reward_isk)) > 1:
                return {
                    "ok": False,
                    "phase": "courier_1jump",
                    "contract_id": cid,
                    "plastic_wrap_id": wrap_id,
                    "error": "totalPayoutISK %.2f != expected collateral+reward %.2f"
                    % (float(payout_isk), collateral_isk + reward_isk),
                    "complete_result": comp_res,
                }

        a_after = capture_multi_location_party_snapshot(
            self.primary.sm, stations, docked_station_id=start_st
        )
        b_after = capture_multi_location_party_snapshot(
            self.partner.sm, stations, ship_id=partner_ship_id, docked_station_id=end_st
        )
        final_cons = verify_dual_wallet_and_collateral_conservation(
            a_before,
            a_after,
            b_before,
            b_after,
            stated_fees_isk=fees["broker_fee_isk"],
            escrow_delta_isk=0.0,
            expected_a_isk_delta=-(fees["broker_fee_isk"] + reward_isk),
            expected_b_isk_delta=+reward_isk,
            expected_plastic_wrap_count=0,
            expected_delivery_station_id=end_st,
            expected_delivered_items_by_type={type_id: offered_qty},
        )

        return {
            "ok": bool(final_cons["ok"]),
            "phase": "courier_1jump",
            "contract_id": cid,
            "item_id": chosen_item_id,
            "offered_qty": offered_qty,
            "plastic_wrap_id": wrap_id,
            "start_station_id": start_st,
            "end_station_id": end_st,
            "fees": fees,
            "create_reply": pd.to_json_safe(create_rep),
            "accept_result": accept_res,
            "travel_result": travel_res,
            "complete_result": comp_res,
            "mid_conservation": mid_cons,
            "conservation": final_cons,
            "error": None if final_cons["ok"] else "; ".join(final_cons["errors"]),
        }

    def run_all(
        self,
        *,
        include_corp_multidiv: bool = True,
        setup_partner_corp: bool = False,
    ) -> Dict[str, Any]:
        """Runs all Probe 12 phases in deterministic order and fails closed on the first violation."""
        results: Dict[str, Any] = {}
        phases: List[Tuple[str, Callable[[], Dict[str, Any]]]] = []
        if include_corp_multidiv and setup_partner_corp:
            phases.append(("setup_partner_corp_divisions", self.setup_partner_corp_divisions))
        phases.extend([
            ("private_item_exchange", self.run_private_item_exchange),
            ("public_auction", self.run_public_auction_buyout),
        ])
        if include_corp_multidiv:
            phases.append(("corp_multidiv_auction_eco109", self.run_corp_multidiv_auction_eco109))
        phases.append(("courier_1jump", self.run_courier_1jump))

        for name, fn in phases:
            res = fn()
            results[name] = res
            if not res.get("ok"):
                return {
                    "ok": False,
                    "probe_id": self.spec.get("id", "contracts_exchange_auction_courier_2p"),
                    "failed_phase": name,
                    "error": res.get("error"),
                    "phases": results,
                }

        return {
            "ok": True,
            "probe_id": self.spec.get("id", "contracts_exchange_auction_courier_2p"),
            "failed_phase": None,
            "error": None,
            "phases": results,
        }


# ---------------------------------------------------------------------------
# Probe 13 Runner: Corp Founding, Office Rent, Recruitment Ad, App & Vote
# ---------------------------------------------------------------------------


class CorpGovernanceProbe13Runner(object):
    """Deterministic 2-player runner for Probe 13 (`corp_founding_office_ad_and_shareholder_vote`)."""

    def __init__(
        self,
        primary: pd.PartnerDriver,
        partner: pd.PartnerDriver,
        spec: Optional[Dict[str, Any]] = None,
        *,
        clear_timer_fn: Optional[Callable[[int], None]] = None,
        corp_account_keys: Sequence[int] = CORP_WALLET_ACCOUNT_KEYS,
    ) -> None:
        self.primary = primary
        self.partner = partner
        self.spec = spec if spec is not None else load_probe_spec(PROBE_13_SPEC_PATH)
        self.cfg = dict(self.spec.get("probe_config") or {})
        self.clear_timer_fn = clear_timer_fn
        self.corp_account_keys = tuple(int(k) for k in corp_account_keys)

    def _clear_timer(self, char_id: int) -> None:
        _clear_session_timer_for_char(
            char_id,
            clear_timer_fn=self.clear_timer_fn,
            primary=self.primary,
            partner=self.partner,
        )

    def _ensure_both_ready(self) -> None:
        for label, drv in (("primary", self.primary), ("partner", self.partner)):
            if drv.sm is None:
                res = drv.ensure_ready()
                if not res.get("ok"):
                    raise RuntimeError("%s ensure_ready failed: %s" % (label, res.get("error")))

    def _read_corp_total_isk(self) -> Tuple[Dict[int, float], float]:
        divs = capture_corp_wallet_divisions(self.primary.sm, account_keys=self.corp_account_keys)
        total_c = sum(pd.isk_to_cents(v) for v in divs.values())
        return divs, total_c / 100.0

    def _read_personal_isk(self, driver: pd.PartnerDriver) -> float:
        bal = driver.sm.RemoteSvc("account").GetCashBalance(0)
        return _require_finite_float(bal, "personal_isk")

    def run_all(self) -> Dict[str, Any]:
        """Executes Probe 13 end-to-end and runs the strict governance + economy oracle."""
        self._ensure_both_ready()
        station_id = _require_int(self.cfg.get("station_id", JITA_STATION_ID), "station_id")
        corp_name = str(self.cfg.get("corp_name") or "Probe Governance Syndicate")
        corp_ticker = str(self.cfg.get("corp_ticker") or "PGS13")
        corp_desc = str(self.cfg.get("corp_description") or "Probe 13 governance corp")
        corp_url = str(self.cfg.get("corp_url") or "https://evomu.local/pgs13")
        tax_rate = _require_finite_float(self.cfg.get("tax_rate", 0.05), "tax_rate", non_negative=True)
        expected_reg_fee = _require_finite_float(
            self.cfg.get("expected_registration_fee_isk", CORP_REGISTRATION_FEE_ISK),
            "expected_registration_fee_isk",
            non_negative=True,
        )
        treasury_seed_isk = _require_finite_float(
            self.cfg.get("treasury_seed_isk", 5000000.0), "treasury_seed_isk", non_negative=True
        )
        ad_cfg = dict(self.cfg.get("recruitment_ad") or {})
        ad_title = str(ad_cfg.get("title") or "PGS13 Pilots Wanted")
        ad_desc = str(ad_cfg.get("description") or "Probe 13 recruitment ad")
        ad_type_mask = _require_int(ad_cfg.get("type_mask", 7), "type_mask")
        ad_days = _require_int(ad_cfg.get("days", 14), "days")
        ad_lang_mask = _require_int(ad_cfg.get("lang_mask", 0), "lang_mask")
        expected_ad_fee = _require_finite_float(
            ad_cfg.get("expected_fee_isk", CORP_RECRUITMENT_AD_FEE_ISK),
            "expected_ad_fee",
            non_negative=True,
        )
        app_msg = str(self.cfg.get("application_message") or "o7 applying from Probe 13 partner driver")
        shares_cfg = dict(self.cfg.get("shares") or {})
        initial_total_shares = _require_int(
            shares_cfg.get("initial_total", DEFAULT_INITIAL_CORP_SHARES), "initial_total"
        )
        founder_grant = _require_int(shares_cfg.get("founder_grant", 600), "founder_grant")
        partner_grant = _require_int(shares_cfg.get("partner_grant", 400), "partner_grant")

        vote_cfg = dict(self.cfg.get("vote") or {})
        vote_type = _require_int(vote_cfg.get("vote_type", 2), "vote_type")
        vote_title = str(vote_cfg.get("title") or "Ratify Probe 13 Governance Charter")
        vote_desc = str(vote_cfg.get("description") or "Shareholder governance ballot verification")
        raw_options = vote_cfg.get("options") or [[1, "Approve Charter", 1], [2, "Reject Charter", 0]]
        vote_options = [tuple(opt) if isinstance(opt, list) else opt for opt in raw_options]
        founder_opt = _require_int(vote_cfg.get("founder_option_id", 1), "founder_option_id")
        partner_opt = _require_int(vote_cfg.get("partner_option_id", 1), "partner_option_id")

        phases: Dict[str, Any] = {}
        founder_isk_0 = self._read_personal_isk(self.primary)
        partner_isk_0 = self._read_personal_isk(self.partner)

        # Phase 13A: Found Player Corporation (`corpRegistry.AddCorporation`)
        self._clear_timer(self.primary.char_id)
        add_corp_rep = self.primary.sm.RemoteSvc("corpRegistry").AddCorporation(
            corp_name, corp_ticker, corp_desc, corp_url, tax_rate
        )
        corp_id = pd.extract_int_id(add_corp_rep, ("corporationID", "corpID", "id"), default=0)
        if corp_id <= 0:
            return {
                "ok": False,
                "probe_id": self.spec.get("id", "corp_founding_office_ad_and_shareholder_vote"),
                "failed_phase": "corp_founding",
                "error": "AddCorporation returned invalid corporationID: %r" % (add_corp_rep,),
                "phases": phases,
            }
        founder_isk_after_found = self._read_personal_isk(self.primary)
        actual_reg_debit_c = pd.isk_to_cents(founder_isk_0) - pd.isk_to_cents(founder_isk_after_found)
        if abs(actual_reg_debit_c - pd.isk_to_cents(expected_reg_fee)) > 1:
            return {
                "ok": False,
                "probe_id": self.spec.get("id", "corp_founding_office_ad_and_shareholder_vote"),
                "failed_phase": "corp_founding",
                "error": "AddCorporation registration fee debit %.2f != expected %.2f"
                % (actual_reg_debit_c / 100.0, expected_reg_fee),
                "phases": phases,
            }
        corp_divs_0, corp_total_0 = self._read_corp_total_isk()
        phases["corp_founding"] = {
            "ok": True,
            "corp_id": corp_id,
            "registration_fee_isk": actual_reg_debit_c / 100.0,
            "reply": pd.to_json_safe(add_corp_rep),
        }

        # Phase 13B: Fund Corp Master Wallet + Rent Station Office (`officeManager.RentOffice`)
        self.primary.sm.RemoteSvc("account").GiveCash(corp_id, treasury_seed_isk, "Probe 13 corp treasury seed")
        founder_isk_after_seed = self._read_personal_isk(self.primary)
        corp_divs_after_seed, corp_total_after_seed = self._read_corp_total_isk()
        seed_f_delta_c = pd.isk_to_cents(founder_isk_after_seed) - pd.isk_to_cents(founder_isk_after_found)
        seed_c_delta_c = pd.isk_to_cents(corp_total_after_seed) - pd.isk_to_cents(corp_total_0)
        if abs(seed_f_delta_c + seed_c_delta_c) > 1 or abs(seed_c_delta_c - pd.isk_to_cents(treasury_seed_isk)) > 1:
            return {
                "ok": False,
                "probe_id": self.spec.get("id", "corp_founding_office_ad_and_shareholder_vote"),
                "failed_phase": "office_rent",
                "error": "Corp treasury seed conservation failed (founder_delta=%.2f corp_delta=%.2f expected=%.2f)"
                % (seed_f_delta_c / 100.0, seed_c_delta_c / 100.0, treasury_seed_isk),
                "phases": phases,
            }

        office_mgr = self.primary.sm.RemoteSvc("officeManager")
        quote_raw = office_mgr.GetPriceQuote(station_id)
        office_quote = _require_finite_float(quote_raw, "office_price_quote", non_negative=True)
        rent_rep = office_mgr.RentOffice(station_id)
        office_id = pd.extract_int_id(rent_rep, ("officeID", "officeFolderID", "id"), default=0)
        office_st = pd.extract_int_id(rent_rep, ("stationID",), default=0)
        rent_cost_raw = pd.get_field(rent_rep, "cost", office_quote)
        office_fee_isk = _require_finite_float(rent_cost_raw, "office_cost", non_negative=True)
        corp_divs_after_office, corp_total_after_office = self._read_corp_total_isk()
        actual_office_debit_c = pd.isk_to_cents(corp_total_after_seed) - pd.isk_to_cents(corp_total_after_office)
        if office_id <= 0 or office_st != station_id or abs(actual_office_debit_c - pd.isk_to_cents(office_fee_isk)) > 1:
            return {
                "ok": False,
                "probe_id": self.spec.get("id", "corp_founding_office_ad_and_shareholder_vote"),
                "failed_phase": "office_rent",
                "error": "RentOffice verification failed: office_id=%d station_id=%d expected_station=%d debit=%.2f expected_cost=%.2f"
                % (office_id, office_st, station_id, actual_office_debit_c / 100.0, office_fee_isk),
                "phases": phases,
            }
        offices_rep = office_mgr.GetMyCorporationsOffices()
        office_rows = _extract_rows_from_reply(offices_rep)
        if not any(
            pd.extract_int_id(r, ("officeID", "officeFolderID", "itemID"), default=0) == office_id
            for r in office_rows
        ):
            return {
                "ok": False,
                "probe_id": self.spec.get("id", "corp_founding_office_ad_and_shareholder_vote"),
                "failed_phase": "office_rent",
                "error": "Rented office %d not present in GetMyCorporationsOffices()" % office_id,
                "phases": phases,
            }
        phases["office_rent"] = {
            "ok": True,
            "office_id": office_id,
            "station_id": office_st,
            "office_fee_isk": office_fee_isk,
            "reply": pd.to_json_safe(rent_rep),
        }

        # Phase 13C: Post Recruitment Ad (`corpRecProxy.CreateRecruitmentAd`)
        rec_proxy = self.primary.sm.RemoteSvc("corpRecProxy")
        ad_rep = rec_proxy.CreateRecruitmentAd(ad_title, ad_desc, ad_type_mask, ad_days, ad_lang_mask)
        ad_id = pd.extract_int_id(ad_rep, ("adID", "id"), default=0)
        corp_divs_after_ad, corp_total_after_ad = self._read_corp_total_isk()
        actual_ad_debit_c = pd.isk_to_cents(corp_total_after_office) - pd.isk_to_cents(corp_total_after_ad)
        if ad_id <= 0 or abs(actual_ad_debit_c - pd.isk_to_cents(expected_ad_fee)) > 1:
            return {
                "ok": False,
                "probe_id": self.spec.get("id", "corp_founding_office_ad_and_shareholder_vote"),
                "failed_phase": "recruitment_ad",
                "error": "CreateRecruitmentAd verification failed: ad_id=%d debit=%.2f expected=%.2f"
                % (ad_id, actual_ad_debit_c / 100.0, expected_ad_fee),
                "phases": phases,
            }
        ads_rep = rec_proxy.GetRecruitmentAdsForCorporation(corp_id)
        ad_rows = _extract_rows_from_reply(ads_rep)
        if not any(pd.extract_int_id(r, ("adID", "id"), default=0) == ad_id for r in ad_rows):
            return {
                "ok": False,
                "probe_id": self.spec.get("id", "corp_founding_office_ad_and_shareholder_vote"),
                "failed_phase": "recruitment_ad",
                "error": "Posted recruitment ad %d not returned by GetRecruitmentAdsForCorporation(%d)"
                % (ad_id, corp_id),
                "phases": phases,
            }
        phases["recruitment_ad"] = {
            "ok": True,
            "ad_id": ad_id,
            "ad_fee_isk": actual_ad_debit_c / 100.0,
            "reply": pd.to_json_safe(ad_rep),
        }

        # Phase 13D: Partner Applies (`InsertApplication`) & CEO Accepts (`UpdateApplicationOffer`)
        self._clear_timer(self.partner.char_id)
        apply_res = self.partner.corp_apply(corp_id, message=app_msg)
        if not apply_res.get("ok"):
            return {
                "ok": False,
                "probe_id": self.spec.get("id", "corp_founding_office_ad_and_shareholder_vote"),
                "failed_phase": "application_flow",
                "error": "Partner InsertApplication failed: %s" % apply_res.get("error"),
                "phases": phases,
            }
        app_id = _require_int(apply_res.get("application_id"), "application_id")
        self._clear_timer(self.partner.char_id)
        self._clear_timer(self.primary.char_id)
        accept_app_res = self.primary.corp_respond_application(app_id, action="Accepted")
        if not accept_app_res.get("ok"):
            return {
                "ok": False,
                "probe_id": self.spec.get("id", "corp_founding_office_ad_and_shareholder_vote"),
                "failed_phase": "application_flow",
                "error": "CEO UpdateApplicationOffer('Accepted') failed: %s" % accept_app_res.get("error"),
                "phases": phases,
            }
        app_status = str(pd.get_field(accept_app_res.get("server_reply"), "status", "") or "")
        partner_info = self.partner.sm.RemoteSvc("charMgr").GetCharacterInfo(self.partner.char_id)
        partner_corp_after = pd.extract_int_id(partner_info, ("corporationID", "corpID"), default=0)
        corp_info_raw = self.primary.sm.RemoteSvc("corpRegistry").GetCorporation(corp_id)
        corp_info = normalize_util_row(corp_info_raw)
        ceo_id = pd.extract_int_id(corp_info, ("ceoID",), default=0)
        member_count = pd.extract_int_id(corp_info, ("memberCount",), default=0)

        # Query real server member roster (`corpRegistry.GetMembers`) rather than synthesizing IDs.
        members_rep = self.primary.sm.RemoteSvc("corpRegistry").GetMembers(corp_id)
        member_rows = _extract_rows_from_reply(members_rep)
        member_ids = sorted(
            {
                pd.extract_int_id(r, ("characterID", "charID", "id"), default=0)
                for r in member_rows
            }
            - {0}
        )

        phases["application_flow"] = {
            "ok": (
                app_status.lower() == "accepted"
                and partner_corp_after == corp_id
                and ceo_id == self.primary.char_id
                and self.primary.char_id in member_ids
                and self.partner.char_id in member_ids
                and member_count == len(member_ids)
                and member_count >= 2
            ),
            "application_id": app_id,
            "status": app_status,
            "partner_corp_id_after": partner_corp_after,
            "ceo_id": ceo_id,
            "member_count": member_count,
            "member_ids": member_ids,
        }
        if not phases["application_flow"]["ok"]:
            return {
                "ok": False,
                "probe_id": self.spec.get("id", "corp_founding_office_ad_and_shareholder_vote"),
                "failed_phase": "application_flow",
                "error": (
                    "Corp membership sync failed after UpdateApplicationOffer: "
                    "status=%r partner_corp=%d expected=%d ceo=%d member_count=%d members=%r"
                    % (app_status, partner_corp_after, corp_id, ceo_id, member_count, member_ids)
                ),
                "phases": phases,
            }

        # Phase 13E: Distribute Shares (`MoveCompanyShares`) & Run Shareholder Vote
        corp_reg = self.primary.sm.RemoteSvc("corpRegistry")
        partner_corp_reg = self.partner.sm.RemoteSvc("corpRegistry")
        corp_reg.MoveCompanyShares(corp_id, self.primary.char_id, founder_grant)
        corp_reg.MoveCompanyShares(corp_id, self.partner.char_id, partner_grant)

        # Query real server shareholdings for corp treasury, founder, and partner (never fabricate).
        shares_by_holder: Dict[int, int] = {
            corp_id: 0,
            self.primary.char_id: 0,
            self.partner.char_id: 0,
        }
        for query_reg, query_arg, expected_holder in (
            (corp_reg, True, corp_id),
            (corp_reg, False, self.primary.char_id),
            (partner_corp_reg, False, self.partner.char_id),
        ):
            sh_rep = query_reg.GetSharesByShareholder(query_arg)
            if sh_rep is None:
                return {
                    "ok": False,
                    "probe_id": self.spec.get("id", "corp_founding_office_ad_and_shareholder_vote"),
                    "failed_phase": "shareholder_vote",
                    "error": "GetSharesByShareholder(%r) returned None for holder %d"
                    % (query_arg, expected_holder),
                    "phases": phases,
                }
            for r in _extract_rows_from_reply(sh_rep):
                row_corp = pd.extract_int_id(r, ("corporationID", "corpID"), default=corp_id)
                if row_corp != corp_id:
                    continue
                hid = pd.extract_int_id(r, ("shareholderID", "ownerID", "characterID"), default=expected_holder)
                cnt = pd.extract_int_id(r, ("shares", "shareCount", "quantity"), default=0)
                if hid > 0:
                    shares_by_holder[hid] = cnt

        vote_mgr_primary = self.primary.sm.RemoteSvc("voteManager")
        vote_mgr_partner = self.partner.sm.RemoteSvc("voteManager")
        vc_rep = vote_mgr_primary.InsertVoteCase(corp_id, vote_title, vote_desc, vote_type, vote_options)
        vote_case_id = pd.extract_int_id(vc_rep, ("voteCaseID", "caseID", "id"), default=0)
        if vote_case_id <= 0:
            return {
                "ok": False,
                "probe_id": self.spec.get("id", "corp_founding_office_ad_and_shareholder_vote"),
                "failed_phase": "shareholder_vote",
                "error": "InsertVoteCase returned invalid voteCaseID: %r" % (vc_rep,),
                "phases": phases,
            }

        cases_rep = vote_mgr_primary.GetVoteCasesByCorporation(corp_id)
        case_rows = _extract_rows_from_reply(cases_rep)
        if not any(
            pd.extract_int_id(r, ("voteCaseID", "caseID", "id"), default=0) == vote_case_id
            for r in case_rows
        ):
            return {
                "ok": False,
                "probe_id": self.spec.get("id", "corp_founding_office_ad_and_shareholder_vote"),
                "failed_phase": "shareholder_vote",
                "error": "Inserted vote case %d not present in GetVoteCasesByCorporation(%d)"
                % (vote_case_id, corp_id),
                "phases": phases,
            }

        founder_vote_rep = vote_mgr_primary.InsertVote(corp_id, vote_case_id, founder_opt)
        partner_vote_rep = vote_mgr_partner.InsertVote(corp_id, vote_case_id, partner_opt)
        for voter_label, v_rep, exp_wt in (
            ("founder", founder_vote_rep, founder_grant),
            ("partner", partner_vote_rep, partner_grant),
        ):
            rep_vc = pd.extract_int_id(v_rep, ("voteCaseID", "caseID"), default=0)
            rep_wt = pd.extract_int_id(v_rep, ("weight", "shares"), default=0)
            if rep_vc != vote_case_id or rep_wt != exp_wt:
                return {
                    "ok": False,
                    "probe_id": self.spec.get("id", "corp_founding_office_ad_and_shareholder_vote"),
                    "failed_phase": "shareholder_vote",
                    "error": (
                        "InsertVote reply mismatch for %s: voteCaseID=%d (expected %d) weight=%d (expected %d)"
                        % (voter_label, rep_vc, vote_case_id, rep_wt, exp_wt)
                    ),
                    "phases": phases,
                }

        votes_rep = vote_mgr_primary.GetVotes(corp_id, vote_case_id)
        ballot_rows = _extract_rows_from_reply(votes_rep)
        if not ballot_rows:
            return {
                "ok": False,
                "probe_id": self.spec.get("id", "corp_founding_office_ad_and_shareholder_vote"),
                "failed_phase": "shareholder_vote",
                "error": "voteManager.GetVotes(%d, %d) returned zero ballots after InsertVote"
                % (corp_id, vote_case_id),
                "phases": phases,
            }

        phases["shareholder_vote"] = {
            "ok": True,
            "vote_case_id": vote_case_id,
            "shares_by_holder": shares_by_holder,
            "founder_vote": pd.to_json_safe(founder_vote_rep),
            "partner_vote": pd.to_json_safe(partner_vote_rep),
            "ballots": pd.to_json_safe(ballot_rows),
        }

        founder_isk_final = self._read_personal_isk(self.primary)
        partner_isk_final = self._read_personal_isk(self.partner)
        corp_divs_final, corp_total_final = self._read_corp_total_isk()

        oracle = verify_corp_governance_and_economy(
            founder_char_id=self.primary.char_id,
            partner_char_id=self.partner.char_id,
            founder_isk_before=founder_isk_0,
            founder_isk_after=founder_isk_final,
            partner_isk_before=partner_isk_0,
            partner_isk_after=partner_isk_final,
            corp_total_isk_before=corp_total_0,
            corp_total_isk_after=corp_total_final,
            registration_fee_isk=expected_reg_fee,
            office_fee_isk=office_fee_isk,
            recruitment_ad_fee_isk=expected_ad_fee,
            corp_id=corp_id,
            ceo_id=ceo_id,
            member_ids=member_ids,
            office_id=office_id,
            office_station_id=office_st,
            expected_station_id=station_id,
            ad_id=ad_id,
            application_id=app_id,
            application_status=app_status,
            partner_corp_id_after=partner_corp_after,
            initial_total_shares=initial_total_shares,
            shares_by_holder=shares_by_holder,
            vote_case_id=vote_case_id,
            vote_ballots=ballot_rows,
            expected_voter_weights={
                self.primary.char_id: founder_grant,
                self.partner.char_id: partner_grant,
            },
            expected_voter_options={
                self.primary.char_id: founder_opt,
                self.partner.char_id: partner_opt,
            },
            expected_shares_by_holder={
                corp_id: initial_total_shares - founder_grant - partner_grant,
                self.primary.char_id: founder_grant,
                self.partner.char_id: partner_grant,
            },
        )

        return {
            "ok": bool(oracle["ok"]),
            "probe_id": self.spec.get("id", "corp_founding_office_ad_and_shareholder_vote"),
            "failed_phase": None if oracle["ok"] else "governance_oracle",
            "corp_id": corp_id,
            "office_id": office_id,
            "ad_id": ad_id,
            "application_id": app_id,
            "vote_case_id": vote_case_id,
            "corp_divisions_after": corp_divs_final,
            "phases": phases,
            "oracle": oracle,
            "error": None if oracle["ok"] else "; ".join(oracle["errors"]),
        }


# ---------------------------------------------------------------------------
# Convenience Functional Entrypoints & CLI
# ---------------------------------------------------------------------------


def run_probe_12(
    primary: pd.PartnerDriver,
    partner: pd.PartnerDriver,
    *,
    spec: Optional[Dict[str, Any]] = None,
    include_corp_multidiv: bool = True,
    setup_partner_corp: bool = False,
    clear_timer_fn: Optional[Callable[[int], None]] = None,
    allow_gm_courier_travel: Optional[bool] = None,
    courier_travel_fn: Optional[Callable[[pd.PartnerDriver, int, int], Dict[str, Any]]] = None,
) -> Dict[str, Any]:
    """Convenience wrapper executing Probe 12 via `ContractsProbe12Runner`."""
    runner = ContractsProbe12Runner(
        primary,
        partner,
        spec=spec,
        clear_timer_fn=clear_timer_fn,
        allow_gm_courier_travel=allow_gm_courier_travel,
        courier_travel_fn=courier_travel_fn,
    )
    return runner.run_all(
        include_corp_multidiv=include_corp_multidiv,
        setup_partner_corp=setup_partner_corp,
    )


def run_probe_13(
    primary: pd.PartnerDriver,
    partner: pd.PartnerDriver,
    *,
    spec: Optional[Dict[str, Any]] = None,
    clear_timer_fn: Optional[Callable[[int], None]] = None,
) -> Dict[str, Any]:
    """Convenience wrapper executing Probe 13 via `CorpGovernanceProbe13Runner`."""
    runner = CorpGovernanceProbe13Runner(
        primary,
        partner,
        spec=spec,
        clear_timer_fn=clear_timer_fn,
    )
    return runner.run_all()


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = argparse.ArgumentParser(
        description="Validate or execute Probe 12 (Contracts) and Probe 13 (Corp Governance) specs."
    )
    parser.add_argument(
        "--probe",
        choices=("12", "13", "all"),
        default="all",
        help="Which probe spec to validate.",
    )
    parser.add_argument(
        "--validate-only",
        "--validate-specs-only",
        dest="validate_only",
        action="store_true",
        help="Load and statically validate the declarative probe JSON specs.",
    )
    args = parser.parse_args(argv)
    targets: List[Tuple[str, str]] = []
    if args.probe in ("12", "all"):
        targets.append(("probe_12", PROBE_12_SPEC_PATH))
    if args.probe in ("13", "all"):
        targets.append(("probe_13", PROBE_13_SPEC_PATH))

    summary: Dict[str, Any] = {}
    for key, path in targets:
        spec = load_probe_spec(path)
        validated = validate_probe_spec(spec, run_playtester_validator=True)
        summary[key] = {
            "id": validated["id"],
            "probe_number": validated["probe_number"],
            "steps": len(validated["steps"]),
            "valid": True,
        }

    if args.validate_only:
        print(json.dumps({"ok": True, "validated": summary}, indent=2))
        return 0

    print(
        json.dumps(
            {
                "ok": True,
                "message": "Probe specs valid. Pass live PartnerDriver sessions via run_probe_12()/run_probe_13().",
                "validated": summary,
            },
            indent=2,
        )
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
