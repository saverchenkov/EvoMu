#!/usr/bin/python3
# -*- coding: utf-8 -*-
"""Scripted second-player partner protocol driver for EvoMu multi-party testing.

Drives a real, concurrent second account over `client-bridge/evomu_bridge.py`
(or an injected fake bridge in unit tests) for multi-party trade, fleet,
contracts, duels, corporation membership, mail, chat, market, ISK transfers,
bounties, and grid/station presence.

Key guarantees:
  1. Never swallows exceptions or returns hollow `ok: True` answers.
  2. Every partner response includes the raw JSON-safe `server_reply` and the
     `notifications` received by the partner during the step.
  3. Supports strict two-party ISK + item conservation checks across both
     characters (accounting for explicitly stated fees, taxes, and escrow).
  4. Defaults to a normal player account (`ROLE_PLAYER_DEFAULT`) in generated
     server TOML configuration so permission checks remain real; a GM partner
     is an explicit opt-in (`is_gm=True`).
"""

from __future__ import annotations

from dataclasses import dataclass
from decimal import Decimal, ROUND_HALF_UP
import json
import math
import os
import sys
import threading
import time
from typing import Any, Callable, Dict, Iterable, List, Optional, Sequence, Tuple, Union
import zlib

HERE = os.path.dirname(os.path.abspath(__file__))
REPO_ROOT = os.path.abspath(os.path.join(HERE, "..", ".."))
BRIDGE_DIR = os.path.join(REPO_ROOT, "client-bridge")
if BRIDGE_DIR not in sys.path:
    sys.path.insert(0, BRIDGE_DIR)

DEFAULT_JITA_SYSTEM_ID = 30000142
DEFAULT_JITA_STATION_ID = 60003760
DEFAULT_FORGE_REGION_ID = 10000002
DEFAULT_TRITANIUM_TYPE_ID = 34


@dataclass(frozen=True)
class PartnerAccountSpec:
    """Server configuration specification for the scripted partner account."""

    username: str = "other"
    password: str = "other-secret"
    character_name: str = "Rival Pilot"
    character_id: int = 90000002
    bloodline_id: int = 1
    gender: int = 0
    ancestry_id: int = 11
    school_id: int = 18
    solar_system_id: int = DEFAULT_JITA_SYSTEM_ID
    station_id: int = DEFAULT_JITA_STATION_ID
    initial_balance_isk: int = 50000000
    initial_balance_plex: int = 50000
    is_gm: bool = False


def default_partner_account_spec(gm_partner: bool = False) -> PartnerAccountSpec:
    """Returns the default normal-player partner spec, or explicit GM partner spec."""
    if gm_partner:
        return PartnerAccountSpec(
            username="partner_gm",
            password="partner-gm-secret",
            character_name="Partner GM",
            character_id=90000004,
            is_gm=True,
        )
    return PartnerAccountSpec()


def format_partner_server_config_toml(spec: Optional[PartnerAccountSpec] = None) -> str:
    """Formats the TOML account block for `evomu_harness.toml`.

    By default emits a normal `[[player_accounts]]` entry so permission checks
    are real. Only emits `[[admin_accounts]]` when `spec.is_gm` is explicitly True.
    """
    cfg = spec or default_partner_account_spec(gm_partner=False)
    if cfg.is_gm:
        return (
            "[[admin_accounts]]\n"
            "username = %s\n"
            "password_token = %s\n"
            "character_id = %d\n"
            "character_name = %s\n"
            % (
                json.dumps(cfg.username),
                json.dumps(cfg.password),
                int(cfg.character_id),
                json.dumps(cfg.character_name),
            )
        )
    return (
        "[[player_accounts]]\n"
        "username = %s\n"
        "password_token = %s\n"
        "[player_accounts.starter_character]\n"
        "name = %s\n"
        "bloodline_id = %d\n"
        "gender = %d\n"
        "ancestry_id = %d\n"
        "school_id = %d\n"
        "solar_system_id = %d\n"
        "station_id = %d\n"
        "initial_balance_isk = %d\n"
        "initial_balance_plex = %d\n"
        % (
            json.dumps(cfg.username),
            json.dumps(cfg.password),
            json.dumps(cfg.character_name),
            int(cfg.bloodline_id),
            int(cfg.gender),
            int(cfg.ancestry_id),
            int(cfg.school_id),
            int(cfg.solar_system_id),
            int(cfg.station_id),
            int(cfg.initial_balance_isk),
            int(cfg.initial_balance_plex),
        )
    )


@dataclass
class PartnerConfig:
    """Runtime connection and timing configuration for `PartnerDriver`."""

    host: str = "127.0.0.1"
    bridge_port: int = 26002
    username: str = "other"
    password: str = "other-secret"
    character_id: Optional[int] = None
    is_gm: bool = False
    rpc_timeout: float = 30.0
    event_wait_timeout: float = 1.5
    poll_interval: float = 0.05
    home_solar_system_id: int = DEFAULT_JITA_SYSTEM_ID
    home_station_id: int = DEFAULT_JITA_STATION_ID


def to_json_safe(value: Any) -> Any:
    """Recursively converts bridge Python objects (`LocalKeyVal`, `bytes`, etc.) to JSON-safe values."""
    if value is None or isinstance(value, (bool, int, float, str)):
        return value
    if isinstance(value, (bytes, bytearray)):
        try:
            return bytes(value).decode("utf-8")
        except UnicodeDecodeError:
            return {"__bytes_hex__": bytes(value).hex()}
    if isinstance(value, dict):
        out: Dict[str, Any] = {}
        for k, v in value.items():
            out[str(k)] = to_json_safe(v)
        return out
    if isinstance(value, (list, tuple)):
        return [to_json_safe(x) for x in value]
    if isinstance(value, (set, frozenset)):
        return [to_json_safe(x) for x in sorted(value, key=lambda item: repr(item))]
    if hasattr(value, "__dict__"):
        return {
            str(k): to_json_safe(v)
            for k, v in vars(value).items()
            if not str(k).startswith("_")
        }
    return repr(value)


def get_field(obj: Any, key: str, default: Any = None) -> Any:
    """Reads `key` from a dict/KeyVal or object attribute without swallowing real errors."""
    if obj is None:
        return default
    if isinstance(obj, dict):
        if key in obj:
            return obj[key]
        return default
    if hasattr(obj, key):
        val = getattr(obj, key)
        if val is not None:
            return val
    return default


def extract_int_id(
    obj: Any,
    keys: Tuple[str, ...] = (
        "characterID",
        "charID",
        "tradeContainerID",
        "tradeID",
        "fleetID",
        "contractID",
        "applicationID",
        "orderID",
        "messageID",
        "mailID",
        "id",
    ),
    default: int = 0,
) -> int:
    """Extracts an integer ID from a raw int or KeyVal/dict/object while rejecting booleans."""
    if isinstance(obj, bool):
        return default
    if isinstance(obj, int):
        return int(obj)
    for k in keys:
        val = get_field(obj, k, None)
        if isinstance(val, bool) or val is None:
            continue
        if isinstance(val, int):
            return int(val)
        if isinstance(val, str) and val.strip().isdigit():
            return int(val.strip())
    return default


def extract_bound_id(val: Any) -> Optional[int]:
    """Normalizes int, `N=<node>:<boundID>`, or SubStruct tuple/list to integer `bound_id`."""
    if val is None or isinstance(val, bool):
        return None
    if isinstance(val, int):
        return int(val) if val >= 0 else None
    if isinstance(val, (tuple, list)):
        if len(val) >= 1:
            return extract_bound_id(val[0])
        return None
    if isinstance(val, (bytes, bytearray)):
        text = bytes(val).decode("ascii", "replace")
    elif isinstance(val, str):
        text = val
    else:
        return None
    text = text.strip()
    if not text:
        return None
    if ":" in text:
        prefix, tail = text.rsplit(":", 1)
        if not prefix.strip():
            return None
        text = tail.strip()
    if text and text.isdigit():
        return int(text)
    return None


def is_numeric(val: Any) -> bool:
    """Returns True only for finite real numbers (excluding `bool` and `None`)."""
    if val is None or isinstance(val, bool):
        return False
    if isinstance(val, Decimal):
        return val.is_finite()
    if isinstance(val, (int, float)):
        return math.isfinite(float(val))
    return False


def isk_to_cents(amount: Any) -> int:
    """Converts finite ISK value to integer `IskCents` via `Decimal`; rejects bool, None, NaN, inf."""
    if not is_numeric(amount):
        raise ValueError("Invalid non-numeric ISK value: %r" % (amount,))
    dec = amount if isinstance(amount, Decimal) else Decimal(str(amount))
    return int((dec * Decimal("100")).quantize(Decimal("1"), rounding=ROUND_HALF_UP))


def _coerce_int(val: Any, field_name: str = "value") -> int:
    """Converts non-bool integer/string/integral-float/Decimal to `int`, failing closed on None/bool/non-numeric."""
    if val is None:
        raise TypeError("Missing/None integer for %s" % field_name)
    if isinstance(val, bool):
        raise TypeError("Boolean not allowed for integer %s: %r" % (field_name, val))
    if isinstance(val, int):
        return int(val)
    if isinstance(val, float):
        if not math.isfinite(val) or not val.is_integer():
            raise ValueError("Non-integer float for %s: %r" % (field_name, val))
        return int(val)
    if isinstance(val, Decimal):
        if not val.is_finite() or val != val.to_integral_value():
            raise ValueError("Non-integer Decimal for %s: %r" % (field_name, val))
        return int(val)
    if isinstance(val, str):
        return int(val.strip())
    raise TypeError("Invalid integer for %s: %r" % (field_name, val))


def _coerce_float(val: Any, field_name: str = "value", non_negative: bool = False) -> float:
    """Converts finite non-bool real number/numeric string to `float`, failing closed on invalid input."""
    if val is None:
        raise TypeError("Missing/None float for %s" % field_name)
    if isinstance(val, bool):
        raise TypeError("Boolean not allowed for float %s: %r" % (field_name, val))
    if isinstance(val, (int, float, Decimal)):
        out = float(val)
    elif isinstance(val, str):
        out = float(val.strip())
    else:
        raise TypeError("Invalid float for %s: %r" % (field_name, val))
    if not math.isfinite(out):
        raise ValueError("Non-finite float for %s: %r" % (field_name, val))
    if non_negative and out < 0.0:
        raise ValueError("Negative float not allowed for %s: %r" % (field_name, val))
    return out


def _matches_channel_token(node: Any, chan: str, chan_base: str) -> bool:
    if isinstance(node, str):
        return node == chan or (bool(chan_base) and node.split("@", 1)[0] == chan_base)
    if isinstance(node, dict):
        for k, v in node.items():
            if _matches_channel_token(k, chan, chan_base) or _matches_channel_token(v, chan, chan_base):
                return True
        return False
    if isinstance(node, (list, tuple)):
        if len(node) == 2 and isinstance(node[0], str) and isinstance(node[1], (str, int)) and not isinstance(node[1], bool):
            joined = "%s:%s" % (node[0], node[1])
            if joined == chan or (bool(chan_base) and joined.split("@", 1)[0] == chan_base):
                return True
        return any(_matches_channel_token(item, chan, chan_base) for item in node)
    return False


def _chat_notification_matches_channel(
    ev_name: str,
    ev_args: Any,
    channel_id: str,
    require_attributed: bool = False,
) -> bool:
    """Matches chat notifications against `channel_id` while separating zero-arg server events."""
    chan = str(channel_id or "").strip()
    if not chan:
        return False
    chan_base = chan.split("@", 1)[0]
    args_list = list(ev_args) if isinstance(ev_args, (list, tuple)) else ([] if ev_args is None else [ev_args])
    if not args_list:
        if require_attributed:
            return False
        return ev_name == "OnClientEvent_ChatMessageSent"
    return _matches_channel_token(to_json_safe(args_list), chan, chan_base)


def decompress_mail_body(raw_body: Any) -> str:
    """Decodes `mailMgr.GetBody` reply (zlib-compressed bytes or UTF-8 str)."""
    if raw_body is None:
        raise ValueError("mailMgr.GetBody returned None")
    if isinstance(raw_body, (bytes, bytearray)):
        raw_bytes = bytes(raw_body)
        if not raw_bytes:
            return ""
        try:
            return zlib.decompress(raw_bytes).decode("utf-8", "strict")
        except zlib.error:
            try:
                return raw_bytes.decode("utf-8", "strict")
            except UnicodeDecodeError as exc:
                raise ValueError("mailMgr.GetBody returned corrupt non-zlib bytes") from exc
    if isinstance(raw_body, str):
        return raw_body
    raise ValueError("mailMgr.GetBody returned unsupported type %s" % type(raw_body).__name__)


def _slim_item_id(slim: Any) -> Optional[int]:
    if slim is None:
        return None
    item_id = get_field(slim, "itemID", None)
    if item_id is None and isinstance(slim, dict) and isinstance(slim.get("args"), dict):
        item_id = slim["args"].get("itemID")
    if isinstance(item_id, bool) or item_id is None:
        return None
    if isinstance(item_id, int):
        return int(item_id)
    return None


def destiny_update_contains_ball(update_entry: Any, target_ball_id: int) -> bool:
    """Inspects a DoDestinyUpdate action tuple to determine if it references `target_ball_id`."""
    if not isinstance(target_ball_id, int) or isinstance(target_ball_id, bool) or target_ball_id <= 0:
        return False
    if not isinstance(update_entry, (tuple, list)) or len(update_entry) < 2:
        return False
    body = update_entry[1]
    if not isinstance(body, (tuple, list)) or len(body) < 2:
        return False
    action_name, action_args = body[0], body[1]
    if action_name == "SetState":
        kv = (
            action_args[0]
            if (isinstance(action_args, (tuple, list)) and len(action_args) > 0)
            else action_args
        )
        ego = get_field(kv, "ego", None)
        if ego == target_ball_id:
            return True
        slims = get_field(kv, "slims", None) or []
        for slim in slims:
            if _slim_item_id(slim) == target_ball_id:
                return True
        dmg = get_field(kv, "damageState", None) or {}
        if isinstance(dmg, dict) and (target_ball_id in dmg or str(target_ball_id) in dmg):
            return True
    elif action_name in ("AddBalls2", "AddBalls"):
        chunk = (
            action_args[0]
            if (isinstance(action_args, (tuple, list)) and len(action_args) > 0)
            else action_args
        )
        if isinstance(chunk, (tuple, list)) and len(chunk) >= 2:
            extra_data = chunk[1]
            if isinstance(extra_data, (tuple, list)):
                for item in extra_data:
                    slim = item[0] if isinstance(item, (tuple, list)) and len(item) > 0 else item
                    if _slim_item_id(slim) == target_ball_id:
                        return True
            if len(chunk) >= 3 and isinstance(chunk[2], dict) and target_ball_id in chunk[2]:
                return True
    elif action_name == "AddBall":
        if isinstance(action_args, (tuple, list)) and len(action_args) > 0:
            extra = action_args[0]
            slim = extra[0] if isinstance(extra, (tuple, list)) and len(extra) > 0 else extra
            if _slim_item_id(slim) == target_ball_id:
                return True
    elif action_name in ("RemoveBall", "RemoveBalls"):
        return False
    elif isinstance(action_args, (tuple, list)) and len(action_args) > 0:
        if not isinstance(action_args[0], bool) and action_args[0] == target_ball_id:
            return True
    return False


def summarize_items_by_type(items: Sequence[Any]) -> Dict[int, int]:
    """Aggregates logical item quantities by `typeID`, handling EVE singleton (-1/-2) rows."""
    totals: Dict[int, int] = {}
    for row in items or ():
        tid = extract_int_id(row, ("typeID",), default=0)
        if tid <= 0:
            continue
        stacksize = get_field(row, "stacksize", None)
        if is_numeric(stacksize) and int(stacksize) > 0:
            logical_qty = int(stacksize)
        else:
            raw_qty = get_field(row, "quantity", 0)
            if not is_numeric(raw_qty):
                continue
            q_int = int(raw_qty)
            if q_int in (-1, -2):
                logical_qty = 1
            elif q_int > 0:
                logical_qty = q_int
            else:
                logical_qty = 0
        if logical_qty > 0:
            totals[tid] = totals.get(tid, 0) + logical_qty
    return totals


def extract_item_ids_by_id(items: Sequence[Any]) -> Dict[int, Dict[str, Any]]:
    """Maps positive `itemID` -> `{type_id, qty, singleton}` for duplication detection."""
    by_id: Dict[int, Dict[str, Any]] = {}
    for row in items or ():
        iid = extract_int_id(row, ("itemID",), default=0)
        tid = extract_int_id(row, ("typeID",), default=0)
        if iid <= 0 or tid <= 0:
            continue
        raw_qty = get_field(row, "quantity", 0)
        q_int = int(raw_qty) if is_numeric(raw_qty) else 0
        singleton = q_int < 0 or bool(get_field(row, "singleton", False))
        stacksize = get_field(row, "stacksize", None)
        if is_numeric(stacksize) and int(stacksize) > 0:
            logical_qty = int(stacksize)
        elif q_int in (-1, -2):
            logical_qty = 1
        else:
            logical_qty = max(0, q_int)
        by_id[iid] = {"type_id": tid, "qty": logical_qty, "singleton": singleton}
    return by_id


def capture_party_inventory_and_wallet(
    sm: Any,
    station_id: Optional[int] = None,
    ship_id: Optional[int] = None,
) -> Dict[str, Any]:
    """Queries live wallet balance and hangar/ship inventory rows from a session's ServiceManager."""
    bal = sm.RemoteSvc("account").GetCashBalance(0)
    if not is_numeric(bal):
        raise RuntimeError("account.GetCashBalance(0) returned non-numeric %r" % (bal,))
    isk = _coerce_float(bal, "balance")
    st_id = _coerce_int(station_id, "station_id") if station_id is not None else 0
    sh_id = _coerce_int(ship_id, "ship_id") if ship_id is not None else 0
    loc_id = st_id if st_id > 0 else (sh_id if sh_id > 0 else 0)
    rows: List[Any] = []
    if loc_id > 0:
        _, inv_rows = sm.RemoteSvc("invbroker").MachoBindObject(loc_id, ("List", (), {}))
        if inv_rows is None:
            raise RuntimeError("invbroker.MachoBindObject(%d, List) returned None" % loc_id)
        rows = list(inv_rows)
    return {
        "isk": isk,
        "location_id": loc_id,
        "items_by_type": summarize_items_by_type(rows),
        "items_by_id": extract_item_ids_by_id(rows),
        "raw_item_count": len(rows),
    }


def _normalize_type_qty_map(raw_map: Optional[Dict[Any, Any]]) -> Dict[int, int]:
    out: Dict[int, int] = {}
    if not isinstance(raw_map, dict):
        return out
    for k, v in raw_map.items():
        tid = _coerce_int(k, "type_id")
        qty = _coerce_int(v, "quantity")
        if qty != 0:
            out[tid] = out.get(tid, 0) + qty
    return out


def verify_two_party_conservation(
    party_a_before: Dict[str, Any],
    party_a_after: Dict[str, Any],
    party_b_before: Dict[str, Any],
    party_b_after: Dict[str, Any],
    stated_fees_isk: float = 0.0,
    escrowed_items_by_type: Optional[Dict[Any, Any]] = None,
    consumed_items_by_type: Optional[Dict[Any, Any]] = None,
    tolerance_isk: float = 0.01,
    expected_a_isk_delta: Optional[float] = None,
    expected_b_isk_delta: Optional[float] = None,
) -> Dict[str, Any]:
    """Checks ISK and item conservation across both characters for a two-player action.

    ISK invariant:
      `(a_before + b_before) - (a_after + b_after) == stated_fees_isk` (within `tolerance_isk`).
    Item invariant (for every typeID):
      `(a_qty_before + b_qty_before) - escrowed - consumed == (a_qty_after + b_qty_after)`.
    Also verifies no positive `itemID` appears owned simultaneously in both post-action snapshots.
    """
    errors: List[str] = []
    try:
        a_b_c = isk_to_cents(party_a_before.get("isk"))
        a_a_c = isk_to_cents(party_a_after.get("isk"))
        b_b_c = isk_to_cents(party_b_before.get("isk"))
        b_a_c = isk_to_cents(party_b_after.get("isk"))
        fees_c = isk_to_cents(stated_fees_isk)
        tol_c = max(0, isk_to_cents(tolerance_isk))

        total_before_c = a_b_c + b_b_c
        total_after_c = a_a_c + b_a_c
        # `(before - after) - fees` should be zero; positive discrepancy means ISK was lost/excess fee,
        # negative discrepancy means ISK was created out of thin air.
        isk_discrepancy_c = (total_before_c - total_after_c) - fees_c
        isk_conserved = abs(isk_discrepancy_c) <= tol_c
        if not isk_conserved:
            errors.append(
                "ISK conservation violated: before=%.2f after=%.2f stated_fees=%.2f discrepancy=%.2f"
                % (
                    total_before_c / 100.0,
                    total_after_c / 100.0,
                    fees_c / 100.0,
                    isk_discrepancy_c / 100.0,
                )
            )

        a_delta_c = a_a_c - a_b_c
        b_delta_c = b_a_c - b_b_c
        if expected_a_isk_delta is not None:
            exp_a_c = isk_to_cents(expected_a_isk_delta)
            if abs(a_delta_c - exp_a_c) > tol_c:
                isk_conserved = False
                errors.append(
                    "Party A ISK delta %.2f != expected %.2f" % (a_delta_c / 100.0, exp_a_c / 100.0)
                )
        if expected_b_isk_delta is not None:
            exp_b_c = isk_to_cents(expected_b_isk_delta)
            if abs(b_delta_c - exp_b_c) > tol_c:
                isk_conserved = False
                errors.append(
                    "Party B ISK delta %.2f != expected %.2f" % (b_delta_c / 100.0, exp_b_c / 100.0)
                )

        a_it_b = _normalize_type_qty_map(party_a_before.get("items_by_type"))
        a_it_a = _normalize_type_qty_map(party_a_after.get("items_by_type"))
        b_it_b = _normalize_type_qty_map(party_b_before.get("items_by_type"))
        b_it_a = _normalize_type_qty_map(party_b_after.get("items_by_type"))
        esc_it = _normalize_type_qty_map(escrowed_items_by_type)
        con_it = _normalize_type_qty_map(consumed_items_by_type)

        all_tids = sorted(
            set(a_it_b.keys())
            | set(a_it_a.keys())
            | set(b_it_b.keys())
            | set(b_it_a.keys())
            | set(esc_it.keys())
            | set(con_it.keys())
        )
        items_conserved = True
        item_deltas_by_type: Dict[int, Dict[str, int]] = {}
        for tid in all_tids:
            tot_b = a_it_b.get(tid, 0) + b_it_b.get(tid, 0)
            tot_a = a_it_a.get(tid, 0) + b_it_a.get(tid, 0)
            expected_a = tot_b - esc_it.get(tid, 0) - con_it.get(tid, 0)
            disc = tot_a - expected_a
            item_deltas_by_type[tid] = {
                "before_total": tot_b,
                "after_total": tot_a,
                "expected_after_total": expected_a,
                "a_delta": a_it_a.get(tid, 0) - a_it_b.get(tid, 0),
                "b_delta": b_it_a.get(tid, 0) - b_it_b.get(tid, 0),
                "discrepancy": disc,
            }
            if disc != 0:
                items_conserved = False
                kind = "duplicated" if disc > 0 else "lost"
                errors.append(
                    "Item typeID=%d %s (before=%d expected_after=%d actual_after=%d diff=%+d)"
                    % (tid, kind, tot_b, expected_a, tot_a, disc)
                )

        a_ids_after = party_a_after.get("items_by_id") or {}
        b_ids_after = party_b_after.get("items_by_id") or {}
        if isinstance(a_ids_after, dict) and isinstance(b_ids_after, dict):
            a_id_set = set(_coerce_int(k, "items_by_id key") for k in a_ids_after.keys())
            b_id_set = set(_coerce_int(k, "items_by_id key") for k in b_ids_after.keys())
            overlap_ids = sorted(a_id_set & b_id_set)
            if overlap_ids:
                items_conserved = False
                errors.append("Duplicate itemID(s) owned by both parties after action: %r" % overlap_ids)
    except (ValueError, TypeError, AttributeError) as exc:
        return {
            "ok": False,
            "isk_conserved": False,
            "items_conserved": False,
            "errors": errors + [str(exc)],
        }

    return {
        "ok": bool(isk_conserved and items_conserved and not errors),
        "isk_conserved": isk_conserved,
        "items_conserved": items_conserved,
        "isk_before_total": total_before_c / 100.0,
        "isk_after_total": total_after_c / 100.0,
        "stated_fees_isk": fees_c / 100.0,
        "isk_discrepancy_isk": isk_discrepancy_c / 100.0,
        "a_isk_delta": a_delta_c / 100.0,
        "b_isk_delta": b_delta_c / 100.0,
        "item_deltas_by_type": item_deltas_by_type,
        "errors": errors,
    }


class PartnerServiceManager(object):
    """Thread-safe ServiceManager shim for the scripted partner client.

    Compatible with `evomu_bridge.install_service_manager_hook` and fake bridges.
    Captures all `ScatterEvent` notifications and maintains structured tracking
    for pending invites, trades, duels, corp applications, chat messages, and
    destiny updates.
    """

    def __init__(self, logger: Any = None) -> None:
        self.services: Dict[str, Any] = {}
        self.events: List[Tuple[str, Tuple[Any, ...]]] = []
        self.logger = logger
        self._lock = threading.RLock()
        self._event_cond = threading.Condition(self._lock)
        self.pending_fleet_invites: Dict[int, Dict[str, Any]] = {}
        self.pending_trade_sessions: Dict[int, Dict[str, Any]] = {}
        self.trade_sessions_by_id: Dict[int, Dict[str, Any]] = {}
        self.closed_trade_ids: set = set()
        self.pending_duel_challenges: Dict[int, Dict[str, Any]] = {}
        self.corp_applications: Dict[int, Dict[str, Any]] = {}
        self.chat_messages_received: List[Dict[str, Any]] = []
        self.mail_notifications: List[Dict[str, Any]] = []
        self.destiny_updates: List[Tuple[Any, ...]] = []

    def ScatterEvent(self, event_name: str, *args: Any) -> None:
        with self._event_cond:
            self.events.append((event_name, args))
            self._track_event_locked(event_name, args)
            self._event_cond.notify_all()
        if self.logger is not None:
            try:
                self.logger.info("ScatterEvent %s args=%.600r" % (event_name, args))
            except Exception:
                pass

    def _track_event_locked(self, event_name: str, args: Tuple[Any, ...]) -> None:
        ts = time.time()
        if event_name == "OnFleetInvite" and len(args) >= 2:
            fid = int(args[0]) if is_numeric(args[0]) else 0
            inviter = int(args[1]) if is_numeric(args[1]) else 0
            if fid > 0:
                self.pending_fleet_invites[fid] = {
                    "fleet_id": fid,
                    "inviter_id": inviter,
                    "msg_name": to_json_safe(args[2]) if len(args) > 2 else None,
                    "msg_dict": to_json_safe(args[3]) if len(args) > 3 else None,
                    "ts": ts,
                }
        elif event_name == "OnFleetDisbanded":
            self.pending_fleet_invites.clear()
        elif event_name == "OnTradeInitiate" and len(args) >= 2:
            from_cid = int(args[0]) if is_numeric(args[0]) else 0
            bound_id = extract_bound_id(args[1])
            entry = {
                "from_char_id": from_cid,
                "bound_id": bound_id,
                "trade_id": None,
                "trade_items": to_json_safe(args[2]) if len(args) > 2 else [],
                "ts": ts,
            }
            if bound_id is not None:
                self.pending_trade_sessions[bound_id] = entry
        elif event_name in ("OnTradeComplete", "OnTradeCancel") and len(args) >= 1:
            cid = int(args[0]) if is_numeric(args[0]) else 0
            if cid > 0:
                self.closed_trade_ids.add(cid)
            self.evict_trade_session_locked(trade_id=cid)
        elif event_name == "OnDuelChallenge" and len(args) >= 1:
            from_cid = int(args[0]) if is_numeric(args[0]) else 0
            if from_cid > 0:
                self.pending_duel_challenges[from_cid] = {
                    "challenger_id": from_cid,
                    "corp_id": int(args[1]) if len(args) > 1 and is_numeric(args[1]) else None,
                    "alliance_id": int(args[2]) if len(args) > 2 and is_numeric(args[2]) else None,
                    "expiry_time": int(args[3]) if len(args) > 3 and is_numeric(args[3]) else 0,
                    "ts": ts,
                }
        elif event_name == "OnCrimewatchEngagementCreated" and len(args) >= 1:
            other_cid = int(args[0]) if is_numeric(args[0]) else 0
            self.pending_duel_challenges.pop(other_cid, None)
        elif event_name == "OnCorporationApplicationChanged" and len(args) >= 3:
            corp_id = int(args[0]) if is_numeric(args[0]) else 0
            app_id = int(args[2]) if is_numeric(args[2]) else 0
            new_app = to_json_safe(args[3]) if len(args) > 3 else None
            if app_id > 0:
                self.corp_applications[app_id] = {
                    "corp_id": corp_id,
                    "applicant_id": int(args[1]) if is_numeric(args[1]) else 0,
                    "application_id": app_id,
                    "application": new_app,
                    "ts": ts,
                }
        elif event_name in ("OnClientEvent_ChatMessageSent", "OnChannelJoined", "OnLSC"):
            self.chat_messages_received.append(
                {"event": event_name, "args": to_json_safe(list(args)), "ts": ts}
            )
        elif event_name == "OnMailSent":
            self.mail_notifications.append(
                {
                    "message_id": int(args[0]) if len(args) > 0 and is_numeric(args[0]) else 0,
                    "sender_id": int(args[1]) if len(args) > 1 and is_numeric(args[1]) else 0,
                    "title": to_json_safe(args[6]) if len(args) > 6 else None,
                    "args": to_json_safe(list(args)),
                    "ts": ts,
                }
            )
        elif event_name == "DoDestinyUpdate":
            self.destiny_updates.append(args)

    def record_trade_bound_id(self, bound_id: Optional[int], trade_id: int) -> None:
        if trade_id <= 0:
            return
        with self._lock:
            if trade_id in self.closed_trade_ids:
                if bound_id is not None:
                    self.pending_trade_sessions.pop(bound_id, None)
                return
            if bound_id is not None:
                entry = self.pending_trade_sessions.setdefault(
                    bound_id,
                    {
                        "from_char_id": 0,
                        "bound_id": bound_id,
                        "trade_id": trade_id,
                        "trade_items": [],
                        "ts": time.time(),
                    },
                )
                entry["trade_id"] = trade_id
            self.trade_sessions_by_id[trade_id] = {
                "trade_id": trade_id,
                "bound_id": bound_id,
                "ts": time.time(),
            }

    def evict_trade_session_locked(
        self, trade_id: int = 0, bound_id: Optional[int] = None
    ) -> None:
        if trade_id > 0:
            self.trade_sessions_by_id.pop(trade_id, None)
            for bid in list(self.pending_trade_sessions.keys()):
                if self.pending_trade_sessions[bid].get("trade_id") == trade_id:
                    self.pending_trade_sessions.pop(bid, None)
        if bound_id is not None:
            meta = self.pending_trade_sessions.pop(bound_id, None)
            if isinstance(meta, dict):
                mtid = meta.get("trade_id")
                if mtid:
                    self.trade_sessions_by_id.pop(mtid, None)

    def evict_trade_session(
        self, trade_id: int = 0, bound_id: Optional[int] = None
    ) -> None:
        with self._lock:
            if trade_id > 0:
                self.closed_trade_ids.add(trade_id)
            self.evict_trade_session_locked(trade_id=trade_id, bound_id=bound_id)

    def mark_cursor(self) -> int:
        with self._lock:
            return len(self.events)

    def events_since(self, cursor: int) -> List[Tuple[str, Tuple[Any, ...]]]:
        with self._lock:
            return list(self.events[cursor:])

    def serialized_events_since(self, cursor: int) -> List[Dict[str, Any]]:
        return [
            {"event": ev_name, "args": to_json_safe(list(ev_args))}
            for ev_name, ev_args in self.events_since(cursor)
        ]

    def wait_for_event(
        self,
        cursor: int,
        event_names: Union[str, Sequence[str]],
        timeout: float = 1.0,
        predicate: Optional[Callable[[str, Tuple[Any, ...]], bool]] = None,
    ) -> Optional[Tuple[str, Tuple[Any, ...]]]:
        wanted = (event_names,) if isinstance(event_names, str) else tuple(event_names)
        wait_s = _coerce_float(timeout, "timeout", non_negative=True)
        deadline = time.time() + wait_s
        with self._event_cond:
            while True:
                for ev_name, ev_args in self.events[cursor:]:
                    if ev_name in wanted and (predicate is None or predicate(ev_name, ev_args)):
                        return (ev_name, ev_args)
                rem = deadline - time.time()
                if rem <= 0:
                    return None
                self._event_cond.wait(timeout=rem)


class PartnerDriver(object):
    """Real protocol-level second-player driver backed by `evomu_bridge` (or injected fake bridge)."""

    def __init__(
        self,
        config: Optional[PartnerConfig] = None,
        logger: Any = None,
        bridge_installer: Optional[Callable[..., Any]] = None,
        sm: Optional[Any] = None,
        bridge: Optional[Any] = None,
        gm_clear_timer_fn: Optional[Callable[..., Any]] = None,
        gm_advance_clock_fn: Optional[Callable[..., Any]] = None,
        gm_slash_fn: Optional[Callable[..., Any]] = None,
        sleep_fn: Optional[Callable[[float], None]] = None,
        allow_injected_sm: bool = False,
    ) -> None:
        self.config = config or PartnerConfig()
        self.logger = logger
        self._bridge_installer = bridge_installer
        self.sm: Optional[Any] = sm
        self.bridge: Optional[Any] = bridge
        self.char_id: int = (
            _coerce_int(self.config.character_id, "character_id")
            if self.config.character_id is not None
            else 90000002
        )
        self.authenticated: bool = False
        self._gm_clear_timer_fn = gm_clear_timer_fn
        self._gm_advance_clock_fn = gm_advance_clock_fn
        self._gm_slash_fn = gm_slash_fn
        self._sleep = sleep_fn or time.sleep
        self._allow_injected_sm = bool(allow_injected_sm)
        self._trade_proxies: Dict[int, Any] = {}
        self._last_exception: Optional[BaseException] = None
        self._last_error_payload: Optional[Dict[str, Any]] = None
        self._chat_incoming_cursor: int = 0
        self._lock = threading.RLock()

    def _log(self, msg: str) -> None:
        if self.logger is not None:
            try:
                self.logger.info(msg)
            except Exception:
                pass

    def _ensure_sm(self) -> PartnerServiceManager:
        if self.sm is None or not hasattr(self.sm, "events"):
            self.sm = PartnerServiceManager(self.logger)
        return self.sm

    def _mark_cursor(self) -> int:
        if self.sm is not None and hasattr(self.sm, "mark_cursor"):
            return int(self.sm.mark_cursor())
        if self.sm is not None and hasattr(self.sm, "events"):
            return len(self.sm.events)
        return 0

    def _collect_notifications(self, cursor: int) -> List[Dict[str, Any]]:
        if self.sm is not None and hasattr(self.sm, "serialized_events_since"):
            return self.sm.serialized_events_since(cursor)
        if self.sm is not None and hasattr(self.sm, "events"):
            return [
                {"event": ev[0], "args": to_json_safe(list(ev[1]))}
                for ev in list(self.sm.events[cursor:])
            ]
        return []

    def _raw_events_since(self, cursor: int) -> List[Tuple[str, Tuple[Any, ...]]]:
        if self.sm is not None and hasattr(self.sm, "events_since"):
            return self.sm.events_since(cursor)
        if self.sm is not None and hasattr(self.sm, "events"):
            return list(self.sm.events[cursor:])
        return []

    def _wait_for_notifications(
        self,
        cursor: int,
        event_names: Sequence[str],
        timeout: Optional[float] = None,
        predicate: Optional[Callable[[str, Tuple[Any, ...]], bool]] = None,
    ) -> Optional[Tuple[str, Tuple[Any, ...]]]:
        wait_s = _coerce_float(
            self.config.event_wait_timeout if timeout is None else timeout,
            "wait_timeout",
            non_negative=True,
        )
        if self.sm is not None and hasattr(self.sm, "wait_for_event"):
            return self.sm.wait_for_event(cursor, event_names, timeout=wait_s, predicate=predicate)
        deadline = time.time() + wait_s
        wanted = tuple(event_names)
        while True:
            for ev_name, ev_args in self._raw_events_since(cursor):
                if ev_name in wanted and (predicate is None or predicate(ev_name, ev_args)):
                    return (ev_name, ev_args)
            if time.time() >= deadline:
                return None
            self._sleep(min(self.config.poll_interval, max(0.01, deadline - time.time())))

    def _ok(
        self,
        command: str,
        cursor: int,
        server_reply: Any = None,
        **extra: Any,
    ) -> Dict[str, Any]:
        out: Dict[str, Any] = {
            "ok": True,
            "command": command,
            "char_id": self.char_id,
            "server_reply": to_json_safe(server_reply),
            "notifications": self._collect_notifications(cursor),
        }
        out.update(extra)
        return out

    def _fail(
        self,
        command: str,
        cursor: int,
        error: Union[str, BaseException],
        server_reply: Any = None,
        **extra: Any,
    ) -> Dict[str, Any]:
        if isinstance(error, BaseException):
            self._last_exception = error
            err_msg = "%s: %s" % (type(error).__name__, error)
            err_type = type(error).__name__
        else:
            err_msg = str(error)
            err_type = extra.pop("error_type", "PartnerAssertionError")
        out: Dict[str, Any] = {
            "ok": False,
            "command": command,
            "char_id": self.char_id,
            "error": err_msg,
            "error_type": err_type,
            "server_reply": to_json_safe(server_reply),
            "notifications": self._collect_notifications(cursor),
        }
        out.update(extra)
        self._last_error_payload = dict(out)
        return out

    def _install_bridge(self) -> Any:
        # Installing a real bridge always restores real session/auth checks in `_require_ready_sm`.
        self._allow_injected_sm = False
        sm = self._ensure_sm()
        port = _coerce_int(self.config.bridge_port, "bridge_port")
        if self._bridge_installer is not None:
            return self._bridge_installer(sm, host=self.config.host, port=port)
        import evomu_bridge  # noqa: E402

        evomu_bridge.DEFAULT_RPC_TIMEOUT = _coerce_float(
            self.config.rpc_timeout, "rpc_timeout", non_negative=True
        )
        return evomu_bridge.install_service_manager_hook(
            sm, host=self.config.host, port=port
        )

    def _require_ready_sm(self) -> Any:
        if self._allow_injected_sm and self.sm is not None:
            return self.sm
        if (
            self.sm is None
            or self.bridge is None
            or not getattr(self.bridge, "connected", False)
            or not self.authenticated
        ):
            res = self.ensure_ready()
            if not res.get("ok"):
                if self._last_exception is not None:
                    raise self._last_exception
                raise RuntimeError(res.get("error", "Partner session is not connected"))
        return self.sm

    def _clear_own_session_timer(self) -> None:
        if self._gm_clear_timer_fn is not None:
            self._gm_clear_timer_fn(target_char_id=self.char_id)

    def _advance_own_clock(self, secs: int) -> None:
        if self._gm_advance_clock_fn is not None:
            self._gm_advance_clock_fn(_coerce_int(secs, "secs"), target_char_id=self.char_id)

    def _bound_proxy(self, service_name: str, bound_id: int) -> Any:
        if self.bridge is not None and hasattr(self.bridge, "call_remote"):
            import evomu_bridge  # noqa: E402

            return evomu_bridge.RemoteServiceShim(self.bridge, service_name, bound_id=bound_id)
        raise RuntimeError("Bridge does not support bound_id call_remote for %s" % service_name)

    def _resolve_station_id(self, explicit_station_id: Optional[int] = None) -> int:
        if explicit_station_id is not None:
            st_exp = _coerce_int(explicit_station_id, "station_id")
            if st_exp > 0:
                return st_exp
        try:
            info = self.sm.RemoteSvc("charMgr").GetCharacterInfo(self.char_id)
            st = extract_int_id(info, ("stationID", "structureID"), default=0)
            if st > 0:
                return st
        except Exception:
            pass
        return _coerce_int(self.config.home_station_id, "home_station_id")

    def _snapshot_own_economy(self, station_id: Optional[int] = None) -> Dict[str, Any]:
        st_id = self._resolve_station_id(station_id)
        return capture_party_inventory_and_wallet(self.sm, station_id=st_id)

    def _run_conserved_action(
        self,
        command: str,
        cursor: int,
        action_fn: Callable[[], Any],
        station_id: Optional[int] = None,
        party_a_before: Optional[Dict[str, Any]] = None,
        party_a_after: Optional[Dict[str, Any]] = None,
        fees_isk: float = 0.0,
        escrowed_items_by_type: Optional[Dict[Any, Any]] = None,
        consumed_items_by_type: Optional[Dict[Any, Any]] = None,
        expected_a_isk_delta: Optional[float] = None,
        expected_b_isk_delta: Optional[float] = None,
        extra_fn: Optional[Callable[[Any, Dict[str, Any], Dict[str, Any]], Dict[str, Any]]] = None,
    ) -> Dict[str, Any]:
        """Executes `action_fn` wrapped in partner ISK/item snapshots and optional two-party conservation checks."""
        try:
            self._require_ready_sm()
            b_before = self._snapshot_own_economy(station_id=station_id)
            rep = action_fn()
            b_after = self._snapshot_own_economy(station_id=station_id)
            if expected_b_isk_delta is not None:
                actual_b_delta_c = isk_to_cents(b_after["isk"]) - isk_to_cents(b_before["isk"])
                exp_b_c = isk_to_cents(expected_b_isk_delta)
                if abs(actual_b_delta_c - exp_b_c) > 1:
                    return self._fail(
                        command,
                        cursor,
                        "Partner wallet delta %.2f != expected %.2f"
                        % (actual_b_delta_c / 100.0, exp_b_c / 100.0),
                        server_reply=rep,
                        b_before=b_before,
                        b_after=b_after,
                    )
            conservation = None
            if party_a_before is not None and party_a_after is not None:
                conservation = verify_two_party_conservation(
                    party_a_before,
                    party_a_after,
                    b_before,
                    b_after,
                    stated_fees_isk=_coerce_float(0.0 if fees_isk is None else fees_isk, "fees_isk"),
                    escrowed_items_by_type=escrowed_items_by_type,
                    consumed_items_by_type=consumed_items_by_type,
                    expected_a_isk_delta=expected_a_isk_delta,
                    expected_b_isk_delta=expected_b_isk_delta,
                )
                if not conservation.get("ok"):
                    return self._fail(
                        command,
                        cursor,
                        "; ".join(conservation.get("errors") or ["conservation check failed"]),
                        server_reply=rep,
                        b_before=b_before,
                        b_after=b_after,
                        conservation=conservation,
                    )
            extra = extra_fn(rep, b_before, b_after) if extra_fn is not None else {}
            return self._ok(
                command,
                cursor,
                server_reply=rep,
                b_before=b_before,
                b_after=b_after,
                conservation=conservation,
                **extra,
            )
        except Exception as exc:
            return self._fail(command, cursor, exc)

    def _clear_connection_bound_state(self) -> None:
        self._trade_proxies.clear()
        # Advance the chat watermark past already-seen events instead of rewinding to 0,
        # because `_ensure_sm()` keeps `self.sm.events` across reconnects.
        self._chat_incoming_cursor = self._mark_cursor()
        if isinstance(self.sm, PartnerServiceManager):
            with self.sm._lock:
                self.sm.pending_trade_sessions.clear()
                self.sm.trade_sessions_by_id.clear()
                self.sm.closed_trade_ids.clear()

    def _close_bridge_quietly(self) -> None:
        if self.bridge is not None:
            try:
                self.bridge.close()
            except Exception:
                pass
            self.bridge = None
        self.authenticated = False
        self._clear_connection_bound_state()

    def ensure_ready(self, force: bool = False, propagate_exceptions: bool = False) -> Dict[str, Any]:
        """Connects, authenticates, and selects the partner character."""
        with self._lock:
            self._last_exception = None
            self._last_error_payload = None
            cursor = self._mark_cursor()
            if not force and self.bridge is not None and getattr(self.bridge, "connected", False) and self.authenticated:
                return self._ok(
                    "ensure_ready",
                    cursor,
                    server_reply={"char_id": self.char_id, "already_connected": True},
                    char2_id=self.char_id,
                )
            self._close_bridge_quietly()
            self._allow_injected_sm = False
            try:
                self.bridge = self._install_bridge()
                login_res = self.sm.RemoteSvc("authentication").Login(
                    self.config.username, self.config.password
                )
                chars = self.sm.RemoteSvc("charUnboundMgr").GetCharactersToSelect()
                if not chars:
                    self._close_bridge_quietly()
                    msg = "GetCharactersToSelect returned no characters for %r" % (self.config.username,)
                    fail_res = self._fail("ensure_ready", cursor, msg, server_reply=login_res)
                    self._last_exception = RuntimeError(msg)
                    if propagate_exceptions:
                        raise self._last_exception
                    return fail_res
                chosen_id = 0
                if self.config.character_id is not None:
                    req_cid = _coerce_int(self.config.character_id, "character_id")
                    for ch in chars:
                        cid = extract_int_id(ch, ("characterID", "charID", "id"), default=0)
                        if cid == req_cid:
                            chosen_id = cid
                            break
                    if chosen_id <= 0:
                        self._close_bridge_quietly()
                        msg = "Requested character_id=%d not found in GetCharactersToSelect() for %r" % (
                            req_cid,
                            self.config.username,
                        )
                        fail_res = self._fail("ensure_ready", cursor, msg, server_reply=chars)
                        self._last_exception = RuntimeError(msg)
                        if propagate_exceptions:
                            raise self._last_exception
                        return fail_res
                else:
                    chosen_id = extract_int_id(chars[0], ("characterID", "charID", "id"), default=0)
                if chosen_id <= 0:
                    self._close_bridge_quietly()
                    msg = "Selected character has invalid characterID in %r" % (to_json_safe(chars),)
                    fail_res = self._fail("ensure_ready", cursor, msg, server_reply=chars)
                    self._last_exception = RuntimeError(msg)
                    if propagate_exceptions:
                        raise self._last_exception
                    return fail_res
                self.char_id = chosen_id
                sel_res = self.sm.RemoteSvc("charUnboundMgr").SelectCharacterID(self.char_id)
                self.authenticated = True
                self._log("Partner ready char_id=%d user=%s" % (self.char_id, self.config.username))
                return self._ok(
                    "ensure_ready",
                    cursor,
                    server_reply=sel_res,
                    char2_id=self.char_id,
                    login_reply=to_json_safe(login_res),
                )
            except Exception as exc:
                self._close_bridge_quietly()
                fail_res = self._fail("ensure_ready", cursor, exc)
                if propagate_exceptions:
                    raise
                return fail_res

    def disconnect(self) -> Dict[str, Any]:
        """Disconnects the partner bridge socket cleanly (also supports mid-trade disconnect)."""
        with self._lock:
            cursor = self._mark_cursor()
            close_exc: Optional[Exception] = None
            try:
                if self.bridge is not None:
                    try:
                        self.bridge.close()
                    except Exception as exc:
                        close_exc = exc
            finally:
                self.bridge = None
                self.authenticated = False
                self._clear_connection_bound_state()
            if close_exc is not None:
                return self._fail("disconnect", cursor, close_exc)
            return self._ok("disconnect", cursor, server_reply={"disconnected": True}, disconnected=True)

    def reconnect(self) -> Dict[str, Any]:
        """Forces a fresh disconnect + reconnect + character selection."""
        return self.ensure_ready(force=True)

    def close(self) -> None:
        """Closes the underlying bridge connection during harness teardown."""
        with self._lock:
            try:
                if self.bridge is not None:
                    try:
                        self.bridge.close()
                    except Exception:
                        pass
            finally:
                self.bridge = None
                self.authenticated = False
                self._clear_connection_bound_state()

    def get_state(
        self,
        station_id: Optional[int] = None,
        include_ship_cargo: bool = False,
    ) -> Dict[str, Any]:
        """Queries and returns full partner state: location, ship, wallet, items, fleet, invites, trades, mail, chat."""
        cursor = self._mark_cursor()
        try:
            st_in = _coerce_int(station_id, "station_id") if station_id is not None else 0
            sm = self._require_ready_sm()
            char_info = sm.RemoteSvc("charMgr").GetCharacterInfo(self.char_id)
            if char_info is None:
                return self._fail("get_state", cursor, "charMgr.GetCharacterInfo returned None")
            cash = sm.RemoteSvc("account").GetCashBalance(0)
            if not is_numeric(cash):
                return self._fail(
                    "get_state",
                    cursor,
                    "account.GetCashBalance(0) returned non-numeric %r" % (cash,),
                    server_reply=char_info,
                )

            cur_station_id = extract_int_id(char_info, ("stationID",), default=0)
            cur_structure_id = extract_int_id(char_info, ("structureID",), default=0)
            cur_system_id = extract_int_id(char_info, ("solarSystemID",), default=0)
            cur_ship_id = extract_int_id(char_info, ("shipID",), default=0)
            cur_corp_id = extract_int_id(char_info, ("corporationID",), default=0)
            dock_id = st_in if st_in > 0 else (cur_station_id or cur_structure_id or 0)

            hangar_items: List[Any] = []
            if dock_id > 0:
                _, raw_items = sm.RemoteSvc("invbroker").MachoBindObject(dock_id, ("List", (), {}))
                if raw_items is None:
                    return self._fail(
                        "get_state",
                        cursor,
                        "invbroker.MachoBindObject(%d, List) returned None" % dock_id,
                    )
                hangar_items = list(raw_items)

            ship_items: List[Any] = []
            if (include_ship_cargo or dock_id <= 0) and cur_ship_id > 0:
                _, raw_ship_items = sm.RemoteSvc("invbroker").MachoBindObject(
                    cur_ship_id, ("List", (), {})
                )
                if raw_ship_items is not None:
                    ship_items = list(raw_ship_items)

            fleet_id_raw = sm.RemoteSvc("fleetObjectHandler").GetFleetID()
            fleet_id = int(fleet_id_raw) if is_numeric(fleet_id_raw) and int(fleet_id_raw) > 0 else None
            fleet_state = None
            if fleet_id is not None:
                fleet_state = sm.RemoteSvc("fleetMgr").GetInitState()

            mail_sync = sm.RemoteSvc("mailMgr").SyncMail()
            unread_mails = self._extract_unread_mails(mail_sync)

            corp_apps = sm.RemoteSvc("corpRegistry").GetMyApplications()

            tracked = self._collect_tracked_state()
            state = {
                "char_id": self.char_id,
                "location": {
                    "solar_system_id": cur_system_id,
                    "station_id": cur_station_id or None,
                    "structure_id": cur_structure_id or None,
                    "docked": bool(cur_station_id or cur_structure_id),
                },
                "ship": {
                    "ship_id": cur_ship_id or None,
                    "ship_type_id": extract_int_id(char_info, ("shipTypeID",), default=0) or None,
                    "ship_name": get_field(char_info, "shipName", ""),
                },
                "corporation_id": cur_corp_id or None,
                "wallet_isk": _coerce_float(cash, "cash"),
                "items": {
                    "location_id": dock_id or None,
                    "hangar_rows": to_json_safe(hangar_items),
                    "hangar_by_type": summarize_items_by_type(hangar_items),
                    "ship_cargo_rows": to_json_safe(ship_items),
                    "ship_cargo_by_type": summarize_items_by_type(ship_items),
                },
                "fleet": {
                    "fleet_id": fleet_id,
                    "init_state": to_json_safe(fleet_state),
                },
                "pending_invitations": {
                    "fleet_invites": tracked["fleet_invites"],
                    "duel_challenges": tracked["duel_challenges"],
                    "corp_applications": to_json_safe(corp_apps),
                    "corp_app_notifications": tracked["corp_applications"],
                },
                "pending_trade_sessions": tracked["trade_sessions"],
                "unread_mail": unread_mails,
                "chat_messages_received": tracked["chat_messages"],
            }
            return self._ok("get_state", cursor, server_reply=char_info, state=state)
        except Exception as exc:
            return self._fail("get_state", cursor, exc)

    def _collect_tracked_state(self) -> Dict[str, Any]:
        if isinstance(self.sm, PartnerServiceManager):
            with self.sm._lock:
                return {
                    "fleet_invites": to_json_safe(list(self.sm.pending_fleet_invites.values())),
                    "duel_challenges": to_json_safe(list(self.sm.pending_duel_challenges.values())),
                    "corp_applications": to_json_safe(list(self.sm.corp_applications.values())),
                    "trade_sessions": to_json_safe(list(self.sm.pending_trade_sessions.values())),
                    "chat_messages": to_json_safe(list(self.sm.chat_messages_received)),
                }
        return {
            "fleet_invites": [],
            "duel_challenges": [],
            "corp_applications": [],
            "trade_sessions": [],
            "chat_messages": [],
        }

    def _extract_unread_mails(self, mail_sync: Any) -> List[Dict[str, Any]]:
        unread: List[Dict[str, Any]] = []
        new_mail = get_field(mail_sync, "newMail", None)
        if isinstance(new_mail, (list, tuple)):
            for row in new_mail:
                if not get_field(row, "read", False):
                    unread.append(to_json_safe(row))
        return unread

    # ------------------------------------------------------------------
    # Space / Station Movement & Presence
    # ------------------------------------------------------------------

    def undock(self, solar_system_id: Optional[int] = None) -> Dict[str, Any]:
        cursor = self._mark_cursor()
        try:
            sm = self._require_ready_sm()
            self._clear_own_session_timer()
            rep = sm.RemoteSvc("ship").Undock()
            return self._ok("undock", cursor, server_reply=rep)
        except Exception as exc:
            return self._fail("undock", cursor, exc)

    def move_to_station(
        self,
        station_id: int,
        solar_system_id: Optional[int] = None,
        allow_gm_travel: bool = False,
    ) -> Dict[str, Any]:
        """Moves partner to `station_id` (undocking/warping/docking in-system, or GM `/tr` if allowed)."""
        cursor = self._mark_cursor()
        try:
            target_st = _coerce_int(station_id, "station_id")
            if target_st <= 0:
                return self._fail("move_to_station", cursor, "Invalid target station_id=%r" % (station_id,))
            sm = self._require_ready_sm()
            info = sm.RemoteSvc("charMgr").GetCharacterInfo(self.char_id)
            cur_st = extract_int_id(info, ("stationID", "structureID"), default=0)
            cur_sys = extract_int_id(info, ("solarSystemID",), default=0)
            target_sys = (
                _coerce_int(solar_system_id, "solar_system_id")
                if solar_system_id is not None
                else _coerce_int(cur_sys or self.config.home_solar_system_id, "solar_system_id")
            )
            if cur_st == target_st:
                return self._ok(
                    "move_to_station",
                    cursor,
                    server_reply=info,
                    station_id=target_st,
                    solar_system_id=cur_sys,
                    already_docked=True,
                )
            if cur_sys and target_sys and cur_sys != target_sys:
                if not allow_gm_travel or self._gm_slash_fn is None:
                    return self._fail(
                        "move_to_station",
                        cursor,
                        "Cross-system travel from %d to %d requires allow_gm_travel=True with GM helper"
                        % (cur_sys, target_sys),
                        server_reply=info,
                    )
                if cur_st > 0:
                    self._clear_own_session_timer()
                    sm.RemoteSvc("stationSvc").Undock()
                self._clear_own_session_timer()
                self._gm_slash_fn("/tr %d %d" % (self.char_id, target_st), target_char_id=self.char_id)
                self._advance_own_clock(12)
                self._clear_own_session_timer()
            else:
                if cur_st > 0:
                    self._clear_own_session_timer()
                    sm.RemoteSvc("stationSvc").Undock()
                    self._clear_own_session_timer()
                b_nav, _ = sm.RemoteSvc("beyonce").MachoBindObject(target_sys, None)
                self._warp_best_effort(b_nav, target_st, warp_range=0.0)
                self._clear_own_session_timer()
            dock_rep = sm.RemoteSvc("stationSvc").Dock(target_st)
            self._clear_own_session_timer()
            post_info = sm.RemoteSvc("charMgr").GetCharacterInfo(self.char_id)
            post_st = extract_int_id(post_info, ("stationID", "structureID"), default=0)
            if post_st != target_st:
                return self._fail(
                    "move_to_station",
                    cursor,
                    "Expected stationID=%d after Dock, got %r" % (target_st, post_st),
                    server_reply=dock_rep,
                )
            return self._ok(
                "move_to_station",
                cursor,
                server_reply=dock_rep,
                station_id=post_st,
                solar_system_id=extract_int_id(post_info, ("solarSystemID",), default=target_sys),
            )
        except Exception as exc:
            return self._fail("move_to_station", cursor, exc)

    def _warp_best_effort(self, beyonce_bound: Any, target_item_id: int, warp_range: float = 0.0) -> Any:
        """Warps to `target_item_id`; only ignores `TooClose`/`WarpTooClose` when already on grid."""
        tid = _coerce_int(target_item_id, "target_item_id")
        rng = _coerce_float(warp_range, "warp_range", non_negative=True)
        try:
            res = beyonce_bound.CmdWarpToStuff("item", tid, rng)
            self._advance_own_clock(240)
            return res
        except Exception as exc:
            msg = str(exc).lower()
            if "tooclose" in msg or "already" in msg:
                return {"skipped_too_close": str(exc)}
            raise

    def move_to_grid(
        self,
        solar_system_id: Optional[int] = None,
        target_item_id: Optional[int] = None,
        warp_range: float = 0.0,
        target_ball_id: Optional[int] = None,
        allow_gm_travel: bool = False,
        wait_timeout: Optional[float] = None,
    ) -> Dict[str, Any]:
        """Undocks (if docked), optionally warps to `target_item_id`, and checks grid presence."""
        cursor = self._mark_cursor()
        try:
            sys_in = _coerce_int(solar_system_id, "solar_system_id") if solar_system_id is not None else 0
            item_in = _coerce_int(target_item_id, "target_item_id") if target_item_id is not None else 0
            rng_in = _coerce_float(warp_range, "warp_range", non_negative=True)
            ball_in = _coerce_int(target_ball_id, "target_ball_id") if target_ball_id is not None else 0
            if wait_timeout is not None:
                _coerce_float(wait_timeout, "wait_timeout", non_negative=True)
            sm = self._require_ready_sm()
            info = sm.RemoteSvc("charMgr").GetCharacterInfo(self.char_id)
            cur_st = extract_int_id(info, ("stationID", "structureID"), default=0)
            cur_sys = extract_int_id(info, ("solarSystemID",), default=0)
            target_sys = (
                sys_in
                if sys_in > 0
                else (cur_sys or _coerce_int(self.config.home_solar_system_id, "home_solar_system_id"))
            )
            if cur_sys and target_sys and cur_sys != target_sys:
                if not allow_gm_travel or self._gm_slash_fn is None:
                    return self._fail(
                        "move_to_grid",
                        cursor,
                        "Cross-system grid travel from %d to %d requires allow_gm_travel=True"
                        % (cur_sys, target_sys),
                    )
                if cur_st > 0:
                    self._clear_own_session_timer()
                    sm.RemoteSvc("stationSvc").Undock()
                self._clear_own_session_timer()
                self._gm_slash_fn("/tr %d %d" % (self.char_id, target_sys), target_char_id=self.char_id)
                self._advance_own_clock(12)
                self._clear_own_session_timer()
            elif cur_st > 0:
                self._clear_own_session_timer()
                sm.RemoteSvc("stationSvc").Undock()
                self._clear_own_session_timer()

            b_nav, _ = sm.RemoteSvc("beyonce").MachoBindObject(target_sys, None)
            warp_rep = None
            if item_in > 0:
                warp_rep = self._warp_best_effort(b_nav, item_in, warp_range=rng_in)
            state_rep = b_nav.UpdateStateRequest()

            saw_ball = True
            updates_count = 0
            if ball_in > 0:
                saw_ball, updates_count = self._poll_for_ball(
                    b_nav, cursor, ball_in, wait_timeout=wait_timeout
                )
                if not saw_ball:
                    return self._fail(
                        "move_to_grid",
                        cursor,
                        "Target ball %d not observed in DoDestinyUpdate (%d updates)"
                        % (ball_in, updates_count),
                        server_reply=state_rep,
                        saw_ship=False,
                        updates=updates_count,
                    )
            else:
                updates_count = sum(
                    1 for ev_name, _ in self._raw_events_since(cursor) if ev_name == "DoDestinyUpdate"
                )
            return self._ok(
                "move_to_grid",
                cursor,
                server_reply=state_rep,
                solar_system_id=target_sys,
                warp_reply=to_json_safe(warp_rep),
                saw_ship=saw_ball,
                updates=updates_count,
            )
        except Exception as exc:
            return self._fail("move_to_grid", cursor, exc)

    def _poll_for_ball(
        self,
        beyonce_bound: Any,
        cursor: int,
        target_ball_id: int,
        wait_timeout: Optional[float] = None,
    ) -> Tuple[bool, int]:
        wait_s = _coerce_float(
            self.config.event_wait_timeout if wait_timeout is None else wait_timeout,
            "wait_timeout",
            non_negative=True,
        )
        deadline = time.time() + wait_s
        updates2: List[Tuple[str, Tuple[Any, ...]]] = []
        while True:
            events_now = self._raw_events_since(cursor)
            updates2 = [ev for ev in events_now if ev[0] == "DoDestinyUpdate"]
            for ev in updates2:
                args = ev[1] if len(ev) > 1 else ()
                for arg in args:
                    for entry in (arg if isinstance(arg, list) else [arg]):
                        if destiny_update_contains_ball(entry, target_ball_id):
                            return True, len(updates2)
            if time.time() >= deadline:
                return False, len(updates2)
            self._sleep(min(0.1, max(0.01, deadline - time.time())))
            try:
                beyonce_bound.UpdateStateRequest()
            except Exception:
                pass

    def check_ball_and_dock(
        self,
        target_ball_id: int,
        solar_system_id: int = DEFAULT_JITA_SYSTEM_ID,
        station_id: int = DEFAULT_JITA_STATION_ID,
        wait_timeout: Optional[float] = None,
    ) -> Dict[str, Any]:
        """Verifies `target_ball_id` strictly appears in partner's DoDestinyUpdate, then docks.

        Replaces the hollow `saw or len(updates2) > 0` check: fails closed if
        `target_ball_id <= 0`, if `target_ball_id` is absent from DoDestinyUpdate,
        or if `stationSvc.Dock` raises.
        """
        cursor = self._mark_cursor()
        try:
            target_id = _coerce_int(target_ball_id, "target_ball_id")
            if target_id <= 0:
                return self._fail(
                    "check_ball_and_dock",
                    cursor,
                    "Invalid target_ball_id=%r" % (target_ball_id,),
                    saw_ship=False,
                    updates=0,
                )
            sys_id = _coerce_int(solar_system_id, "solar_system_id")
            st_id = _coerce_int(station_id, "station_id")
            if wait_timeout is not None:
                _coerce_float(wait_timeout, "wait_timeout", non_negative=True)
            sm = self._require_ready_sm()
            b2_nav, _ = sm.RemoteSvc("beyonce").MachoBindObject(sys_id, None)
            state_rep = b2_nav.UpdateStateRequest()
            saw, num_updates = self._poll_for_ball(
                b2_nav, cursor, target_id, wait_timeout=wait_timeout
            )
            self._clear_own_session_timer()
            if self._gm_slash_fn is not None:
                try:
                    self._gm_slash_fn("/heal", target_char_id=self.char_id)
                except Exception:
                    pass
            self._warp_best_effort(b2_nav, st_id, warp_range=0.0)
            self._clear_own_session_timer()
            dock_rep = sm.RemoteSvc("stationSvc").Dock(st_id)
            self._advance_own_clock(60)
            self._clear_own_session_timer()
            if not saw:
                return self._fail(
                    "check_ball_and_dock",
                    cursor,
                    "Target ball %d not found in %d DoDestinyUpdate event(s)"
                    % (target_id, num_updates),
                    server_reply=dock_rep,
                    saw_ship=False,
                    updates=num_updates,
                )
            return self._ok(
                "check_ball_and_dock",
                cursor,
                server_reply=dock_rep,
                state_reply=to_json_safe(state_rep),
                saw_ship=True,
                updates=num_updates,
            )
        except Exception as exc:
            return self._fail(
                "check_ball_and_dock",
                cursor,
                exc,
                saw_ship=False,
                updates=sum(
                    1 for ev_name, _ in self._raw_events_since(cursor) if ev_name == "DoDestinyUpdate"
                ),
            )

    # ------------------------------------------------------------------
    # Chat (`XmppChatMgr`, `LSC`)
    # ------------------------------------------------------------------

    def chat_create_channel(
        self,
        name: str,
        password: Optional[str] = None,
        motd: str = "",
    ) -> Dict[str, Any]:
        cursor = self._mark_cursor()
        if not str(name or "").strip():
            return self._fail("chat_create_channel", cursor, "Channel name must not be empty")
        try:
            sm = self._require_ready_sm()
            rep = sm.RemoteSvc("XmppChatMgr").CreatePlayerOwnedChannel(
                str(name), password, str(motd or "")
            )
            chan_id = rep if isinstance(rep, str) else str(get_field(rep, "channelID", "") or "")
            if not chan_id:
                return self._fail(
                    "chat_create_channel",
                    cursor,
                    "CreatePlayerOwnedChannel returned empty channelID",
                    server_reply=rep,
                )
            return self._ok("chat_create_channel", cursor, server_reply=rep, channel_id=chan_id)
        except Exception as exc:
            return self._fail("chat_create_channel", cursor, exc)

    def chat_add_character(self, channel_id: str, target_char_id: int, mode: int = 1) -> Dict[str, Any]:
        cursor = self._mark_cursor()
        try:
            chan = str(channel_id or "").strip()
            tid = _coerce_int(target_char_id, "target_char_id")
            m_int = _coerce_int(mode, "mode")
            if not chan or tid <= 0:
                return self._fail("chat_add_character", cursor, "Invalid channel_id or target_char_id")
            sm = self._require_ready_sm()
            rep = sm.RemoteSvc("XmppChatMgr").AddCharacterToChannel(chan, tid, m_int)
            return self._ok("chat_add_character", cursor, server_reply=rep, channel_id=chan)
        except Exception as exc:
            return self._fail("chat_add_character", cursor, exc)

    def chat_join(self, channel_id: str) -> Dict[str, Any]:
        cursor = self._mark_cursor()
        if not str(channel_id or "").strip():
            return self._fail("chat_join", cursor, "Missing channel_id")
        try:
            sm = self._require_ready_sm()
            rep = sm.RemoteSvc("LSC").JoinChannel(str(channel_id))
            return self._ok("chat_join", cursor, server_reply=rep, channel_id=str(channel_id))
        except Exception as exc:
            return self._fail("chat_join", cursor, exc)

    def chat_get_members(self, channel_id: str) -> Dict[str, Any]:
        cursor = self._mark_cursor()
        if not str(channel_id or "").strip():
            return self._fail("chat_get_members", cursor, "Missing channel_id")
        try:
            sm = self._require_ready_sm()
            rep = sm.RemoteSvc("LSC").GetMembers(str(channel_id))
            members_raw = get_field(rep, "members", None)
            member_ids: List[int] = []
            if isinstance(members_raw, (list, tuple)):
                for row in members_raw:
                    cid = extract_int_id(row, ("characterID", "charID"), default=0)
                    if cid > 0:
                        member_ids.append(cid)
            return self._ok(
                "chat_get_members",
                cursor,
                server_reply=rep,
                channel_id=str(channel_id),
                member_ids=member_ids,
            )
        except Exception as exc:
            return self._fail("chat_get_members", cursor, exc)

    def chat_send(
        self,
        channel_id: str,
        msg: str,
        join_if_needed: bool = False,
        wait_timeout: Optional[float] = None,
    ) -> Dict[str, Any]:
        cursor = self._mark_cursor()
        chan = str(channel_id or "").strip()
        text = str(msg or "")
        if not chan or not text:
            return self._fail("chat_send", cursor, "chat_send requires non-empty channel_id and msg")
        try:
            if wait_timeout is not None:
                _coerce_float(wait_timeout, "wait_timeout", non_negative=True)
            sm = self._require_ready_sm()
            if join_if_needed:
                sm.RemoteSvc("LSC").JoinChannel(chan)
            send_cursor = self._mark_cursor()
            rep = sm.RemoteSvc("LSC").SendMessage(chan, text)
            if not bool(get_field(rep, "sent", False)):
                return self._fail(
                    "chat_send",
                    cursor,
                    "LSC.SendMessage did not confirm sent=True",
                    server_reply=rep,
                )
            sent_text = get_field(rep, "text", None)
            if sent_text != text:
                return self._fail(
                    "chat_send",
                    cursor,
                    "LSC.SendMessage echoed text %r != %r" % (sent_text, text),
                    server_reply=rep,
                )
            ev = self._wait_for_notifications(
                send_cursor,
                ("OnClientEvent_ChatMessageSent", "OnLSC"),
                timeout=wait_timeout,
                predicate=lambda ev_name, ev_args: _chat_notification_matches_channel(
                    ev_name, ev_args, chan, require_attributed=False
                ),
            )
            self._chat_incoming_cursor = max(self._chat_incoming_cursor, self._mark_cursor())
            if ev is None:
                return self._fail(
                    "chat_send",
                    cursor,
                    "Did not receive OnClientEvent_ChatMessageSent notification for channel %s" % chan,
                    server_reply=rep,
                )
            return self._ok(
                "chat_send",
                cursor,
                server_reply=rep,
                channel_id=str(get_field(rep, "channelID", chan) or chan),
                text=sent_text,
            )
        except Exception as exc:
            return self._fail("chat_send", cursor, exc)

    def mark_chat_cursor(self) -> int:
        """Advances and returns the partner chat watermark so prior echoes are excluded."""
        self._chat_incoming_cursor = self._mark_cursor()
        return self._chat_incoming_cursor

    def chat_get_received(
        self,
        channel_id: Optional[str] = None,
        clear: bool = False,
    ) -> Dict[str, Any]:
        cursor = self._mark_cursor()
        try:
            self._require_ready_sm()
            msgs: List[Dict[str, Any]] = []
            if isinstance(self.sm, PartnerServiceManager):
                with self.sm._lock:
                    msgs = list(self.sm.chat_messages_received)
                    if clear:
                        self.sm.chat_messages_received.clear()
            else:
                msgs = [
                    {"event": ev[0], "args": to_json_safe(list(ev[1]))}
                    for ev in self._raw_events_since(0)
                    if ev[0] in ("OnClientEvent_ChatMessageSent", "OnChannelJoined", "OnLSC")
                ]
            if clear:
                self._chat_incoming_cursor = self._mark_cursor()
            unattributed = [m for m in msgs if not (m.get("args") or [])]
            chan_filter = str(channel_id or "").strip()
            if chan_filter:
                filtered = [
                    m
                    for m in msgs
                    if _chat_notification_matches_channel(
                        str(m.get("event") or ""),
                        m.get("args") or [],
                        chan_filter,
                        require_attributed=True,
                    )
                ]
            else:
                filtered = msgs
            return self._ok(
                "chat_get_received",
                cursor,
                server_reply={"count": len(filtered), "unattributed_count": len(unattributed)},
                messages=to_json_safe(filtered),
                unattributed_events=to_json_safe(unattributed),
                unattributed_count=len(unattributed),
            )
        except Exception as exc:
            return self._fail("chat_get_received", cursor, exc)

    def test_chat_with_partner(
        self,
        channel_id: str,
        msg: str,
        expect_incoming: bool = False,
        wait_timeout: Optional[float] = None,
        since_cursor: Optional[int] = None,
    ) -> Dict[str, Any]:
        """Replaces the hollow `test_chat_with_c2`: verifies channel membership, sends/receives chat, and checks notifications."""
        cursor = self._mark_cursor()
        chan = str(channel_id or "").strip()
        text = str(msg or "")
        if not chan:
            return self._fail("test_chat_with_c2", cursor, "Missing channel_id")
        if not text:
            return self._fail("test_chat_with_c2", cursor, "Missing chat message text")
        try:
            if wait_timeout is not None:
                _coerce_float(wait_timeout, "wait_timeout", non_negative=True)
            sm = self._require_ready_sm()
            members_rep = sm.RemoteSvc("LSC").GetMembers(chan)
            members_raw = get_field(members_rep, "members", None)
            member_ids = [
                extract_int_id(row, ("characterID", "charID"), default=0)
                for row in (members_raw if isinstance(members_raw, (list, tuple)) else [])
            ]
            if self.char_id not in member_ids:
                return self._fail(
                    "test_chat_with_c2",
                    cursor,
                    "Partner char %d is not a member of channel %r (members=%r)"
                    % (self.char_id, chan, member_ids),
                    server_reply=members_rep,
                )
            if expect_incoming:
                eff_cursor = (
                    self._chat_incoming_cursor
                    if since_cursor is None
                    else max(0, _coerce_int(since_cursor, "since_cursor"))
                )
                incoming = self._wait_for_notifications(
                    eff_cursor,
                    ("OnClientEvent_ChatMessageSent", "OnLSC"),
                    timeout=wait_timeout,
                    predicate=lambda ev_name, ev_args: _chat_notification_matches_channel(
                        ev_name, ev_args, chan, require_attributed=False
                    ),
                )
                if incoming is None:
                    return self._fail(
                        "test_chat_with_c2",
                        cursor,
                        "Expected incoming chat notification on %s after cursor %d, none received"
                        % (chan, eff_cursor),
                        server_reply=members_rep,
                    )
                self._chat_incoming_cursor = max(self._chat_incoming_cursor, self._mark_cursor())
            send_cursor = self._mark_cursor()
            send_rep = sm.RemoteSvc("LSC").SendMessage(chan, text)
            if not bool(get_field(send_rep, "sent", False)) or get_field(send_rep, "text", None) != text:
                self._chat_incoming_cursor = max(self._chat_incoming_cursor, self._mark_cursor())
                return self._fail(
                    "test_chat_with_c2",
                    cursor,
                    "LSC.SendMessage failed or echoed unexpected payload: %r" % (to_json_safe(send_rep),),
                    server_reply=send_rep,
                )
            notif = self._wait_for_notifications(
                send_cursor,
                ("OnClientEvent_ChatMessageSent", "OnLSC"),
                timeout=wait_timeout,
                predicate=lambda ev_name, ev_args: _chat_notification_matches_channel(
                    ev_name, ev_args, chan, require_attributed=False
                ),
            )
            self._chat_incoming_cursor = max(self._chat_incoming_cursor, self._mark_cursor())
            if notif is None:
                return self._fail(
                    "test_chat_with_c2",
                    cursor,
                    "No OnClientEvent_ChatMessageSent notification received after SendMessage",
                    server_reply=send_rep,
                )
            return self._ok(
                "test_chat_with_c2",
                cursor,
                server_reply=send_rep,
                channel_id=str(get_field(send_rep, "channelID", chan) or chan),
                member_ids=member_ids,
                sent_text=text,
            )
        except Exception as exc:
            return self._fail("test_chat_with_c2", cursor, exc)

    # ------------------------------------------------------------------
    # Mail (`mailMgr`)
    # ------------------------------------------------------------------

    def mail_send(
        self,
        recipient_ids: Union[int, Sequence[int]],
        subject: str,
        body: str,
        to_list_id: Optional[int] = None,
        to_corp_or_alliance_id: Optional[int] = None,
    ) -> Dict[str, Any]:
        cursor = self._mark_cursor()
        try:
            if recipient_ids is None:
                recs: List[int] = []
            elif isinstance(recipient_ids, (int, bool)):
                recs = [_coerce_int(recipient_ids, "recipient_ids")]
            else:
                recs = [_coerce_int(x, "recipient_id") for x in recipient_ids]
            list_id = _coerce_int(to_list_id, "to_list_id") if to_list_id is not None else None
            corp_or_all_id = (
                _coerce_int(to_corp_or_alliance_id, "to_corp_or_alliance_id")
                if to_corp_or_alliance_id is not None
                else None
            )
            if not recs and not list_id and not corp_or_all_id:
                return self._fail("mail_send", cursor, "mail_send requires at least one recipient")
            sm = self._require_ready_sm()
            rep = sm.RemoteSvc("mailMgr").SendMail(
                recs, list_id, corp_or_all_id, str(subject), str(body), False, False
            )
            mail_id = extract_int_id(rep, ("messageID", "mailID", "id"), default=0)
            if mail_id <= 0:
                return self._fail(
                    "mail_send",
                    cursor,
                    "mailMgr.SendMail returned invalid mailID %r" % (rep,),
                    server_reply=rep,
                )
            return self._ok("mail_send", cursor, server_reply=rep, mail_id=mail_id)
        except Exception as exc:
            return self._fail("mail_send", cursor, exc)

    def mail_read(
        self,
        mail_id: int,
        expected_substring: Optional[str] = None,
        expected_sender_id: Optional[int] = None,
        require_header: bool = True,
    ) -> Dict[str, Any]:
        """Replaces the hollow `c2_read_mail`: never swallows errors, decompresses and verifies body & header."""
        cursor = self._mark_cursor()
        mid: Any = mail_id
        try:
            mid = _coerce_int(mail_id, "mail_id")
            if mid <= 0:
                return self._fail("c2_read_mail", cursor, "Invalid mail_id=%r" % (mail_id,))
            exp_sender = (
                _coerce_int(expected_sender_id, "expected_sender_id")
                if expected_sender_id is not None
                else None
            )
            sm = self._require_ready_sm()
            header_row = None
            if require_header:
                headers = sm.RemoteSvc("mailMgr").GetMailHeaders([mid])
                if isinstance(headers, (list, tuple)):
                    for row in headers:
                        if extract_int_id(row, ("messageID", "mailID"), default=0) == mid:
                            header_row = row
                            break
                if header_row is None:
                    return self._fail(
                        "c2_read_mail",
                        cursor,
                        "Mail header %d not found in GetMailHeaders([%d])" % (mid, mid),
                        server_reply=headers,
                    )
                if exp_sender is not None:
                    actual_sender = extract_int_id(header_row, ("senderID",), default=0)
                    if actual_sender != exp_sender:
                        return self._fail(
                            "c2_read_mail",
                            cursor,
                            "Mail %d senderID %d != expected %d" % (mid, actual_sender, exp_sender),
                            server_reply=header_row,
                        )
            raw_body = sm.RemoteSvc("mailMgr").GetBody(mid)
            body_text = decompress_mail_body(raw_body)
            if not body_text:
                return self._fail(
                    "c2_read_mail",
                    cursor,
                    "mailMgr.GetBody(%d) returned empty body" % mid,
                    server_reply=raw_body,
                )
            if expected_substring is not None and str(expected_substring) not in body_text:
                return self._fail(
                    "c2_read_mail",
                    cursor,
                    "Mail %d body missing expected text %r" % (mid, expected_substring),
                    server_reply=raw_body,
                    body=body_text,
                    body_text=body_text,
                )
            return self._ok(
                "c2_read_mail",
                cursor,
                server_reply=raw_body,
                mail_id=mid,
                body=body_text,
                body_text=body_text,
                header=to_json_safe(header_row),
            )
        except Exception as exc:
            return self._fail("c2_read_mail", cursor, exc, mail_id=mid)

    def mail_list_unread(self) -> Dict[str, Any]:
        cursor = self._mark_cursor()
        try:
            sm = self._require_ready_sm()
            sync_rep = sm.RemoteSvc("mailMgr").SyncMail()
            unread = self._extract_unread_mails(sync_rep)
            return self._ok(
                "mail_list_unread",
                cursor,
                server_reply=sync_rep,
                unread_count=len(unread),
                unread_mails=unread,
            )
        except Exception as exc:
            return self._fail("mail_list_unread", cursor, exc)

    # ------------------------------------------------------------------
    # Fleet (`fleetMgr`, `fleetObjectHandler`)
    # ------------------------------------------------------------------

    def fleet_create(self, fleet_name: str = "Partner Fleet", motd: str = "") -> Dict[str, Any]:
        cursor = self._mark_cursor()
        try:
            sm = self._require_ready_sm()
            rep = sm.RemoteSvc("fleetMgr").CreateFleet(str(fleet_name), str(motd))
            fid = extract_int_id(rep, ("fleetID",), default=0)
            if fid <= 0:
                return self._fail(
                    "fleet_create",
                    cursor,
                    "CreateFleet returned invalid fleetID %r" % (rep,),
                    server_reply=rep,
                )
            return self._ok("fleet_create", cursor, server_reply=rep, fleet_id=fid)
        except Exception as exc:
            return self._fail("fleet_create", cursor, exc)

    def fleet_invite(
        self,
        target_char_id: int,
        wing_id: Optional[int] = None,
        squad_id: Optional[int] = None,
        role: int = 4,
    ) -> Dict[str, Any]:
        cursor = self._mark_cursor()
        try:
            tid = _coerce_int(target_char_id, "target_char_id")
            role_i = _coerce_int(role, "role")
            wid = _coerce_int(wing_id, "wing_id") if wing_id is not None else None
            sid = _coerce_int(squad_id, "squad_id") if squad_id is not None else None
            if tid <= 0:
                return self._fail("fleet_invite", cursor, "Invalid target_char_id=%r" % (target_char_id,))
            sm = self._require_ready_sm()
            rep = sm.RemoteSvc("fleetMgr").Invite(tid, wid, sid, role_i)
            fid = extract_int_id(rep, ("fleetID",), default=0)
            return self._ok(
                "fleet_invite",
                cursor,
                server_reply=rep,
                fleet_id=fid,
                invited_char_id=tid,
            )
        except Exception as exc:
            return self._fail("fleet_invite", cursor, exc)

    def fleet_accept_invite(
        self,
        fleet_id: Optional[int] = None,
        clear_timer: bool = True,
        wait_timeout: Optional[float] = None,
    ) -> Dict[str, Any]:
        cursor = self._mark_cursor()
        try:
            fid = _coerce_int(fleet_id, "fleet_id") if fleet_id is not None else 0
            if wait_timeout is not None:
                _coerce_float(wait_timeout, "wait_timeout", non_negative=True)
            sm = self._require_ready_sm()
            if fid <= 0 and isinstance(sm, PartnerServiceManager):
                with sm._lock:
                    if sm.pending_fleet_invites:
                        fid = max(sm.pending_fleet_invites.keys())
            if fid <= 0:
                return self._fail(
                    "c2_accept_fleet",
                    cursor,
                    "No fleet_id provided and no pending OnFleetInvite received",
                )
            if clear_timer:
                self._clear_own_session_timer()
            rep = sm.RemoteSvc("fleetMgr").AcceptInvite(fid, 0, 0)
            rep_fid = extract_int_id(rep, ("fleetID",), default=0)
            if rep_fid != fid:
                return self._fail(
                    "c2_accept_fleet",
                    cursor,
                    "AcceptInvite returned fleetID=%r != expected %d" % (rep_fid, fid),
                    server_reply=rep,
                )
            if isinstance(sm, PartnerServiceManager):
                with sm._lock:
                    sm.pending_fleet_invites.pop(fid, None)
            self._wait_for_notifications(cursor, ("OnFleetJoin",), timeout=wait_timeout)
            return self._ok("c2_accept_fleet", cursor, server_reply=rep, fleet_id=fid)
        except Exception as exc:
            return self._fail("c2_accept_fleet", cursor, exc)

    def fleet_reject_invite(
        self,
        fleet_id: Optional[int] = None,
        already_in_fleet: bool = False,
    ) -> Dict[str, Any]:
        cursor = self._mark_cursor()
        try:
            fid = _coerce_int(fleet_id, "fleet_id") if fleet_id is not None else 0
            sm = self._require_ready_sm()
            if fid <= 0 and isinstance(sm, PartnerServiceManager):
                with sm._lock:
                    if sm.pending_fleet_invites:
                        fid = max(sm.pending_fleet_invites.keys())
            arg = True if already_in_fleet else (fid if fid > 0 else False)
            rep = sm.RemoteSvc("fleetObjectHandler").RejectInvite(arg)
            rep_fid = extract_int_id(rep, ("fleetID",), default=0)
            rejected = bool(get_field(rep, "rejected", False))
            if not rejected or rep_fid <= 0 or (fid > 0 and rep_fid != fid):
                return self._fail(
                    "fleet_reject_invite",
                    cursor,
                    "RejectInvite did not reject expected fleet invite (rep_fid=%r expected=%r): %r"
                    % (rep_fid, fid, to_json_safe(rep)),
                    server_reply=rep,
                )
            if isinstance(sm, PartnerServiceManager):
                with sm._lock:
                    sm.pending_fleet_invites.pop(rep_fid, None)
            return self._ok(
                "fleet_reject_invite",
                cursor,
                server_reply=rep,
                fleet_id=rep_fid,
                rejected=True,
            )
        except Exception as exc:
            return self._fail("fleet_reject_invite", cursor, exc)

    def fleet_leave(self) -> Dict[str, Any]:
        cursor = self._mark_cursor()
        try:
            sm = self._require_ready_sm()
            rep = sm.RemoteSvc("fleetMgr").LeaveFleet()
            return self._ok(
                "fleet_leave",
                cursor,
                server_reply=rep,
                fleet_id=extract_int_id(rep, ("fleetID", "leftFleetID"), default=0),
                disbanded=bool(get_field(rep, "disbanded", False)),
            )
        except Exception as exc:
            return self._fail("fleet_leave", cursor, exc)

    def fleet_kick_member(self, target_char_id: int) -> Dict[str, Any]:
        cursor = self._mark_cursor()
        try:
            tid = _coerce_int(target_char_id, "target_char_id")
            if tid <= 0:
                return self._fail("fleet_kick_member", cursor, "Invalid target_char_id")
            sm = self._require_ready_sm()
            rep = sm.RemoteSvc("fleetObjectHandler").KickMember(tid)
            return self._ok("fleet_kick_member", cursor, server_reply=rep, kicked_char_id=tid)
        except Exception as exc:
            return self._fail("fleet_kick_member", cursor, exc)

    def fleet_move_member(
        self,
        target_char_id: int,
        wing_id: int,
        squad_id: int,
        role: int = 4,
    ) -> Dict[str, Any]:
        cursor = self._mark_cursor()
        try:
            tid = _coerce_int(target_char_id, "target_char_id")
            wid = _coerce_int(wing_id, "wing_id")
            sid = _coerce_int(squad_id, "squad_id")
            role_i = _coerce_int(role, "role")
            sm = self._require_ready_sm()
            rep = sm.RemoteSvc("fleetObjectHandler").MoveMember(tid, wid, sid, role_i)
            return self._ok("fleet_move_member", cursor, server_reply=rep)
        except Exception as exc:
            return self._fail("fleet_move_member", cursor, exc)

    def fleet_create_wing(self, name: str = "New Wing") -> Dict[str, Any]:
        cursor = self._mark_cursor()
        try:
            sm = self._require_ready_sm()
            rep = sm.RemoteSvc("fleetObjectHandler").CreateWing(str(name))
            return self._ok(
                "fleet_create_wing",
                cursor,
                server_reply=rep,
                wing_id=extract_int_id(rep, ("wingID",), default=0),
            )
        except Exception as exc:
            return self._fail("fleet_create_wing", cursor, exc)

    def fleet_create_squad(self, wing_id: int, name: str = "New Squad") -> Dict[str, Any]:
        cursor = self._mark_cursor()
        try:
            wid = _coerce_int(wing_id, "wing_id")
            sm = self._require_ready_sm()
            rep = sm.RemoteSvc("fleetObjectHandler").CreateSquad(wid, str(name))
            return self._ok(
                "fleet_create_squad",
                cursor,
                server_reply=rep,
                squad_id=extract_int_id(rep, ("squadID",), default=0),
            )
        except Exception as exc:
            return self._fail("fleet_create_squad", cursor, exc)

    def fleet_warp(self, destination_id: int, min_range: float = 0.0) -> Dict[str, Any]:
        cursor = self._mark_cursor()
        try:
            dest = _coerce_int(destination_id, "destination_id")
            rng = _coerce_float(min_range, "min_range")
            if dest <= 0:
                return self._fail("fleet_warp", cursor, "Invalid destination_id=%r" % (destination_id,))
            sm = self._require_ready_sm()
            rep = sm.RemoteSvc("fleetMgr").FleetWarp(dest, rng)
            return self._ok("fleet_warp", cursor, server_reply=rep, destination_id=dest)
        except Exception as exc:
            return self._fail("fleet_warp", cursor, exc)

    def fleet_get_state(self) -> Dict[str, Any]:
        cursor = self._mark_cursor()
        try:
            sm = self._require_ready_sm()
            fid_raw = sm.RemoteSvc("fleetObjectHandler").GetFleetID()
            fid = int(fid_raw) if is_numeric(fid_raw) and int(fid_raw) > 0 else None
            if fid is None:
                return self._ok("fleet_get_state", cursor, server_reply=None, fleet_id=None)
            init_state = sm.RemoteSvc("fleetMgr").GetInitState()
            return self._ok(
                "fleet_get_state",
                cursor,
                server_reply=init_state,
                fleet_id=fid,
                members=to_json_safe(get_field(init_state, "members", {})),
            )
        except Exception as exc:
            return self._fail("fleet_get_state", cursor, exc)

    # ------------------------------------------------------------------
    # Direct Trade (`trademgr`)
    # ------------------------------------------------------------------

    @staticmethod
    def _is_stale_trade_binding_error(exc: BaseException) -> bool:
        low = str(exc).lower()
        return any(
            pat in low
            for pat in (
                "tradenotfound",
                "already closed",
                "closed",
                "invalidboundobject",
                "does not exist",
                "boundobjectownershipviolation",
                "not owned by this session",
                "no longer valid",
            )
        )

    def _call_trade_method(
        self,
        trade_id: int,
        method_name: str,
        args: Tuple[Any, ...],
        bound_id: Optional[int] = None,
    ) -> Any:
        explicit_bid = _coerce_int(bound_id, "bound_id") if bound_id is not None else None
        eff_bid = explicit_bid
        tid_arg = _coerce_int(trade_id, "trade_id")
        failed_probe_bids: set = set()
        if eff_bid is None and isinstance(self.sm, PartnerServiceManager):
            unresolved_bids: List[int] = []
            with self.sm._lock:
                if tid_arg > 0:
                    for bid, meta in self.sm.pending_trade_sessions.items():
                        if meta.get("trade_id") == tid_arg:
                            eff_bid = bid
                            break
                if eff_bid is None:
                    unresolved_bids = [
                        bid
                        for bid, meta in self.sm.pending_trade_sessions.items()
                        if meta.get("trade_id") is None
                    ]
            if (
                eff_bid is None
                and unresolved_bids
                and self.bridge is not None
                and hasattr(self.bridge, "call_remote")
            ):
                # Probe unresolved incoming trade bindings even when `tid_arg <= 0` so
                # server-released stale bindings (`InvalidBoundObject`) evict before dispatch.
                for bid in unresolved_bids:
                    try:
                        info = self._bound_proxy("trademgr", int(bid)).List()
                        resolved_tid = extract_int_id(
                            info, ("tradeContainerID", "tradeID", "id"), default=0
                        )
                        if resolved_tid > 0:
                            is_closed = bool(
                                get_field(info, "completed", False)
                                or get_field(info, "cancelled", False)
                                or (resolved_tid in self.sm.closed_trade_ids)
                            )
                            if is_closed:
                                self.sm.evict_trade_session(
                                    trade_id=resolved_tid, bound_id=int(bid)
                                )
                                failed_probe_bids.add(int(bid))
                            else:
                                self.sm.record_trade_bound_id(int(bid), resolved_tid)
                                if tid_arg > 0 and resolved_tid == tid_arg and eff_bid is None:
                                    eff_bid = int(bid)
                        else:
                            failed_probe_bids.add(int(bid))
                    except Exception as exc:
                        failed_probe_bids.add(int(bid))
                        if self._is_stale_trade_binding_error(exc):
                            self.sm.evict_trade_session(bound_id=int(bid))
            if eff_bid is None:
                with self.sm._lock:
                    if len(self.sm.pending_trade_sessions) == 1:
                        only_bid, only_meta = next(
                            iter(self.sm.pending_trade_sessions.items())
                        )
                        only_tid = only_meta.get("trade_id")
                        if (
                            only_bid not in failed_probe_bids
                            and (tid_arg <= 0 or only_tid in (None, tid_arg))
                        ):
                            eff_bid = only_bid
        try:
            if explicit_bid is not None:
                proxy = self._bound_proxy("trademgr", int(explicit_bid))
                rep = getattr(proxy, method_name)(*args)
            elif tid_arg > 0 and tid_arg in self._trade_proxies:
                rep = getattr(self._trade_proxies[tid_arg], method_name)(*args)
            elif eff_bid is not None and self.bridge is not None and hasattr(self.bridge, "call_remote"):
                proxy = self._bound_proxy("trademgr", int(eff_bid))
                rep = getattr(proxy, method_name)(*args)
            elif tid_arg > 0:
                rep = getattr(self.sm.RemoteSvc("trademgr"), method_name)(tid_arg, *args)
            else:
                rep = getattr(self.sm.RemoteSvc("trademgr"), method_name)(*args)
        except Exception as exc:
            if self._is_stale_trade_binding_error(exc):
                if isinstance(self.sm, PartnerServiceManager):
                    self.sm.evict_trade_session(trade_id=tid_arg, bound_id=eff_bid)
                if tid_arg > 0:
                    self._trade_proxies.pop(tid_arg, None)
            raise

        rep_tid = extract_int_id(rep, ("tradeContainerID", "tradeID", "id"), default=tid_arg)
        if isinstance(self.sm, PartnerServiceManager) and eff_bid is not None and rep_tid > 0:
            self.sm.record_trade_bound_id(int(eff_bid), rep_tid)
        if (
            method_name == "Abort"
            or bool(get_field(rep, "completed", False))
            or bool(get_field(rep, "cancelled", False))
        ):
            if isinstance(self.sm, PartnerServiceManager):
                self.sm.evict_trade_session(trade_id=rep_tid, bound_id=eff_bid)
            if rep_tid > 0:
                self._trade_proxies.pop(rep_tid, None)
        return rep

    def trade_initiate(
        self,
        target_char_id: int,
        station_id: Optional[int] = None,
    ) -> Dict[str, Any]:
        cursor = self._mark_cursor()
        try:
            tid_target = _coerce_int(target_char_id, "target_char_id")
            if tid_target <= 0:
                return self._fail("trade_initiate", cursor, "Invalid target_char_id")
            sm = self._require_ready_sm()
            st_id = self._resolve_station_id(
                _coerce_int(station_id, "station_id") if station_id is not None else None
            )
            moniker = sm.RemoteSvc("trademgr").InitiateTrade(tid_target, st_id)
            bound_id = extract_bound_id(moniker)
            if bound_id is not None and self.bridge is not None and hasattr(self.bridge, "call_remote"):
                trade_info = self._bound_proxy("trademgr", bound_id).List()
            elif hasattr(moniker, "List"):
                trade_info = moniker.List()
            else:
                trade_info = sm.RemoteSvc("trademgr").List()
            trade_id = extract_int_id(trade_info, ("tradeContainerID", "tradeID", "id"), default=0)
            if trade_id > 0 and hasattr(moniker, "MakeOffer"):
                self._trade_proxies[trade_id] = moniker
            if isinstance(sm, PartnerServiceManager) and bound_id is not None:
                with sm._lock:
                    sm.pending_trade_sessions[bound_id] = {
                        "from_char_id": self.char_id,
                        "partner_char_id": tid_target,
                        "bound_id": bound_id,
                        "trade_id": trade_id,
                    }
                    if trade_id > 0:
                        sm.trade_sessions_by_id[trade_id] = {
                            "trade_id": trade_id,
                            "bound_id": bound_id,
                        }
            return self._ok(
                "trade_initiate",
                cursor,
                server_reply=trade_info,
                trade_id=trade_id,
                bound_id=bound_id,
            )
        except Exception as exc:
            return self._fail("trade_initiate", cursor, exc)

    def trade_add_item(
        self,
        trade_id: int = 0,
        item_id: int = 0,
        qty: Optional[int] = None,
        bound_id: Optional[int] = None,
    ) -> Dict[str, Any]:
        cursor = self._mark_cursor()
        try:
            tid = _coerce_int(trade_id, "trade_id")
            iid = _coerce_int(item_id, "item_id")
            if iid <= 0:
                return self._fail("trade_add_item", cursor, "Invalid item_id=%r" % (item_id,))
            qty_i = _coerce_int(qty, "qty") if qty is not None else None
            self._require_ready_sm()
            args: Tuple[Any, ...] = (iid, qty_i) if qty_i is not None else (iid,)
            rep = self._call_trade_method(tid, "AddItem", args, bound_id=bound_id)
            return self._ok(
                "trade_add_item",
                cursor,
                server_reply=rep,
                trade_id=extract_int_id(rep, ("tradeContainerID",), default=tid),
            )
        except Exception as exc:
            return self._fail("trade_add_item", cursor, exc)

    def trade_offer_money(
        self,
        trade_id: int = 0,
        amount_isk: float = 0.0,
        bound_id: Optional[int] = None,
    ) -> Dict[str, Any]:
        cursor = self._mark_cursor()
        try:
            tid = _coerce_int(trade_id, "trade_id")
            amt = _coerce_float(amount_isk, "amount_isk")
            if amt < 0.0:
                return self._fail("trade_offer_money", cursor, "Invalid amount_isk=%r" % (amount_isk,))
            self._require_ready_sm()
            rep = self._call_trade_method(tid, "OfferMoney", (amt,), bound_id=bound_id)
            return self._ok(
                "trade_offer_money",
                cursor,
                server_reply=rep,
                trade_id=extract_int_id(rep, ("tradeContainerID",), default=tid),
            )
        except Exception as exc:
            return self._fail("trade_offer_money", cursor, exc)

    def trade_accept(
        self,
        trade_id: int = 0,
        manifest: Any = True,
        bound_id: Optional[int] = None,
        station_id: Optional[int] = None,
        add_items: Optional[Sequence[Dict[str, Any]]] = None,
        offer_isk: Optional[float] = None,
        expect_complete: Optional[bool] = None,
        party_a_before: Optional[Dict[str, Any]] = None,
        party_a_after: Optional[Dict[str, Any]] = None,
        fees_isk: float = 0.0,
        wait_timeout: Optional[float] = None,
    ) -> Dict[str, Any]:
        """Stages optional partner items/ISK, calls `MakeOffer`, checks notifications & conservation."""
        cursor = self._mark_cursor()
        tid: Any = trade_id
        try:
            tid = _coerce_int(trade_id, "trade_id")
            eff_bid = _coerce_int(bound_id, "bound_id") if bound_id is not None else None
            st_opt = _coerce_int(station_id, "station_id") if station_id is not None else None
            fees_f = _coerce_float(fees_isk, "fees_isk")
            if wait_timeout is not None:
                _coerce_float(wait_timeout, "wait_timeout", non_negative=True)
            if tid <= 0 and eff_bid is None:
                return self._fail("c2_complete_trade", cursor, "missing trade_id")
            self._require_ready_sm()
            b_before = self._snapshot_own_economy(station_id=st_opt)
            for item_spec in (add_items or ()):
                iid = _coerce_int(item_spec.get("item_id"), "item_id")
                qty = item_spec.get("qty")
                add_res = self.trade_add_item(
                    trade_id=tid, item_id=iid, qty=qty, bound_id=eff_bid
                )
                if not add_res.get("ok"):
                    return self._fail(
                        "c2_complete_trade",
                        cursor,
                        "trade_add_item failed: %s" % add_res.get("error"),
                        server_reply=add_res.get("server_reply"),
                    )
            if offer_isk is not None:
                mon_res = self.trade_offer_money(
                    trade_id=tid,
                    amount_isk=_coerce_float(offer_isk, "offer_isk"),
                    bound_id=eff_bid,
                )
                if not mon_res.get("ok"):
                    return self._fail(
                        "c2_complete_trade",
                        cursor,
                        "trade_offer_money failed: %s" % mon_res.get("error"),
                        server_reply=mon_res.get("server_reply"),
                    )
            trade_rep = self._call_trade_method(tid, "MakeOffer", (manifest,), bound_id=eff_bid)
            if trade_rep is None:
                return self._fail("c2_complete_trade", cursor, "trademgr.MakeOffer returned None")
            resolved_tid = extract_int_id(trade_rep, ("tradeContainerID",), default=tid)
            completed = bool(get_field(trade_rep, "completed", False))
            if expect_complete is True and not completed:
                return self._fail(
                    "c2_complete_trade",
                    cursor,
                    "Expected trade completion but completed=False",
                    server_reply=trade_rep,
                    trade_id=resolved_tid,
                )
            if completed:
                self._wait_for_notifications(cursor, ("OnTradeComplete",), timeout=wait_timeout)
                if isinstance(self.sm, PartnerServiceManager):
                    self.sm.evict_trade_session(trade_id=resolved_tid, bound_id=eff_bid)
                if resolved_tid > 0:
                    self._trade_proxies.pop(resolved_tid, None)
            b_after = self._snapshot_own_economy(station_id=st_opt)
            conservation = None
            if party_a_before is not None and party_a_after is not None:
                conservation = verify_two_party_conservation(
                    party_a_before,
                    party_a_after,
                    b_before,
                    b_after,
                    stated_fees_isk=fees_f,
                )
                if not conservation.get("ok"):
                    return self._fail(
                        "c2_complete_trade",
                        cursor,
                        "; ".join(conservation.get("errors") or ["conservation check failed"]),
                        server_reply=trade_rep,
                        trade_id=resolved_tid,
                        b_before=b_before,
                        b_after=b_after,
                        conservation=conservation,
                    )
            return self._ok(
                "c2_complete_trade",
                cursor,
                server_reply=trade_rep,
                trade_id=resolved_tid,
                completed=completed,
                b_before=b_before,
                b_after=b_after,
                conservation=conservation,
            )
        except Exception as exc:
            return self._fail("c2_complete_trade", cursor, exc, trade_id=tid)

    def trade_cancel(
        self,
        trade_id: int = 0,
        bound_id: Optional[int] = None,
        station_id: Optional[int] = None,
        party_a_before: Optional[Dict[str, Any]] = None,
        party_a_after: Optional[Dict[str, Any]] = None,
    ) -> Dict[str, Any]:
        cursor = self._mark_cursor()
        try:
            tid = _coerce_int(trade_id, "trade_id")
            eff_bid = _coerce_int(bound_id, "bound_id") if bound_id is not None else None
            st_opt = _coerce_int(station_id, "station_id") if station_id is not None else None
        except Exception as exc:
            return self._fail("trade_cancel", cursor, exc)

        def _do_abort() -> Any:
            rep = self._call_trade_method(tid, "Abort", (), bound_id=eff_bid)
            self._wait_for_notifications(cursor, ("OnTradeCancel",), timeout=0.5)
            resolved_tid = extract_int_id(rep, ("tradeContainerID",), default=tid)
            if isinstance(self.sm, PartnerServiceManager):
                self.sm.evict_trade_session(trade_id=resolved_tid, bound_id=eff_bid)
            if resolved_tid > 0:
                self._trade_proxies.pop(resolved_tid, None)
            return rep

        return self._run_conserved_action(
            "trade_cancel",
            cursor,
            _do_abort,
            station_id=st_opt,
            party_a_before=party_a_before,
            party_a_after=party_a_after,
            fees_isk=0.0,
            expected_a_isk_delta=0.0 if (party_a_before is not None and party_a_after is not None) else None,
            expected_b_isk_delta=0.0 if (party_a_before is not None and party_a_after is not None) else None,
            extra_fn=lambda _r, _bb, _ba: {"trade_id": tid},
        )

    def trade_disconnect(self, trade_id: int = 0, station_id: Optional[int] = None) -> Dict[str, Any]:
        """Snapshots partner economy and disconnects mid-trade without accepting or aborting."""
        cursor = self._mark_cursor()
        try:
            tid = _coerce_int(trade_id, "trade_id")
            st_opt = _coerce_int(station_id, "station_id") if station_id is not None else None
            self._require_ready_sm()
            b_before = self._snapshot_own_economy(station_id=st_opt)
            disc = self.disconnect()
            if not disc.get("ok"):
                return self._fail("trade_disconnect", cursor, disc.get("error", "disconnect failed"))
            return self._ok(
                "trade_disconnect",
                cursor,
                server_reply={"disconnected_mid_trade": True, "trade_id": tid},
                trade_id=tid,
                b_before=b_before,
            )
        except Exception as exc:
            return self._fail("trade_disconnect", cursor, exc)

    # ------------------------------------------------------------------
    # Contracts (`contractProxy`)
    # ------------------------------------------------------------------

    def contract_get_info(self, contract_id: int) -> Dict[str, Any]:
        cursor = self._mark_cursor()
        cid: Any = contract_id
        try:
            cid = _coerce_int(contract_id, "contract_id")
            if cid <= 0:
                return self._fail("contract_get_info", cursor, "Invalid contract_id")
            sm = self._require_ready_sm()
            rep = sm.RemoteSvc("contractProxy").GetContract(cid)
            return self._ok("contract_get_info", cursor, server_reply=rep, contract_id=cid)
        except Exception as exc:
            return self._fail("contract_get_info", cursor, exc, contract_id=cid)

    def contract_accept(
        self,
        contract_id: int,
        for_corp: bool = False,
        station_id: Optional[int] = None,
        party_a_before: Optional[Dict[str, Any]] = None,
        party_a_after: Optional[Dict[str, Any]] = None,
        fees_isk: float = 0.0,
        escrowed_items_by_type: Optional[Dict[Any, Any]] = None,
    ) -> Dict[str, Any]:
        cursor = self._mark_cursor()
        try:
            cid = _coerce_int(contract_id, "contract_id")
            if cid <= 0:
                return self._fail("contract_accept", cursor, "Invalid contract_id")
            st_opt = _coerce_int(station_id, "station_id") if station_id is not None else None
            fees_f = _coerce_float(fees_isk, "fees_isk")
        except Exception as exc:
            return self._fail("contract_accept", cursor, exc)
        return self._run_conserved_action(
            "contract_accept",
            cursor,
            lambda: self.sm.RemoteSvc("contractProxy").AcceptContract(cid, bool(for_corp)),
            station_id=st_opt,
            party_a_before=party_a_before,
            party_a_after=party_a_after,
            fees_isk=fees_f,
            escrowed_items_by_type=escrowed_items_by_type,
            extra_fn=lambda _r, _bb, _ba: {"contract_id": cid},
        )

    def contract_place_bid(
        self,
        contract_id: int,
        bid_amount: float,
        for_corp: bool = False,
        station_id: Optional[int] = None,
        party_a_before: Optional[Dict[str, Any]] = None,
        party_a_after: Optional[Dict[str, Any]] = None,
        fees_isk: float = 0.0,
    ) -> Dict[str, Any]:
        cursor = self._mark_cursor()
        try:
            cid = _coerce_int(contract_id, "contract_id")
            bid_f = _coerce_float(bid_amount, "bid_amount")
            if cid <= 0 or bid_f <= 0.0:
                return self._fail("contract_place_bid", cursor, "Invalid contract_id or bid_amount")
            st_opt = _coerce_int(station_id, "station_id") if station_id is not None else None
            fees_f = _coerce_float(fees_isk, "fees_isk")
        except Exception as exc:
            return self._fail("contract_place_bid", cursor, exc)
        return self._run_conserved_action(
            "contract_place_bid",
            cursor,
            lambda: self.sm.RemoteSvc("contractProxy").PlaceBid(cid, bid_f, bool(for_corp)),
            station_id=st_opt,
            party_a_before=party_a_before,
            party_a_after=party_a_after,
            fees_isk=fees_f,
            extra_fn=lambda _r, _bb, _ba: {"contract_id": cid},
        )

    def contract_complete(
        self,
        contract_id: int,
        station_id: Optional[int] = None,
        party_a_before: Optional[Dict[str, Any]] = None,
        party_a_after: Optional[Dict[str, Any]] = None,
        fees_isk: float = 0.0,
    ) -> Dict[str, Any]:
        cursor = self._mark_cursor()
        try:
            cid = _coerce_int(contract_id, "contract_id")
            if cid <= 0:
                return self._fail("contract_complete", cursor, "Invalid contract_id")
            st_opt = _coerce_int(station_id, "station_id") if station_id is not None else None
            fees_f = _coerce_float(fees_isk, "fees_isk")
        except Exception as exc:
            return self._fail("contract_complete", cursor, exc)
        return self._run_conserved_action(
            "contract_complete",
            cursor,
            lambda: self.sm.RemoteSvc("contractProxy").CompleteContract(cid),
            station_id=st_opt,
            party_a_before=party_a_before,
            party_a_after=party_a_after,
            fees_isk=fees_f,
            extra_fn=lambda _r, _bb, _ba: {"contract_id": cid},
        )

    def contract_reject(
        self,
        contract_id: int,
        station_id: Optional[int] = None,
        party_a_before: Optional[Dict[str, Any]] = None,
        party_a_after: Optional[Dict[str, Any]] = None,
    ) -> Dict[str, Any]:
        cursor = self._mark_cursor()
        try:
            cid = _coerce_int(contract_id, "contract_id")
            if cid <= 0:
                return self._fail("contract_reject", cursor, "Invalid contract_id")
            st_opt = _coerce_int(station_id, "station_id") if station_id is not None else None
        except Exception as exc:
            return self._fail("contract_reject", cursor, exc)
        return self._run_conserved_action(
            "contract_reject",
            cursor,
            lambda: self.sm.RemoteSvc("contractProxy").RejectContract(cid),
            station_id=st_opt,
            party_a_before=party_a_before,
            party_a_after=party_a_after,
            fees_isk=0.0,
            extra_fn=lambda _r, _bb, _ba: {"contract_id": cid},
        )

    def process_contracts(
        self,
        c_ex: int = 0,
        c_auc: int = 0,
        c_cour: int = 0,
        bid_amount: float = 15000.0,
        station_id: int = DEFAULT_JITA_STATION_ID,
        tritanium_type_id: int = DEFAULT_TRITANIUM_TYPE_ID,
        party_a_before: Optional[Dict[str, Any]] = None,
        party_a_after: Optional[Dict[str, Any]] = None,
        fees_isk: float = 0.0,
    ) -> Dict[str, Any]:
        """Processes exchange, auction bid, and courier contracts with before/after ISK and item telemetry."""
        cursor = self._mark_cursor()
        try:
            ex_id = _coerce_int(c_ex, "c_ex")
            auc_id = _coerce_int(c_auc, "c_auc")
            cour_id = _coerce_int(c_cour, "c_cour")
            bid_f = _coerce_float(bid_amount, "bid_amount")
            st_id = _coerce_int(station_id, "station_id")
            trit_tid = _coerce_int(tritanium_type_id, "tritanium_type_id")
            fees_f = _coerce_float(fees_isk, "fees_isk")
            if ex_id <= 0 and auc_id <= 0 and cour_id <= 0:
                return self._fail(
                    "c2_process_contracts",
                    cursor,
                    "c2_process_contracts requires at least one positive contract ID",
                )
            sm = self._require_ready_sm()
            b_before = self._snapshot_own_economy(station_id=st_id)
            cp = sm.RemoteSvc("contractProxy")
            replies: Dict[str, Any] = {}
            if ex_id > 0:
                replies["exchange"] = cp.AcceptContract(ex_id, False)
            if auc_id > 0:
                replies["auction_bid"] = cp.PlaceBid(auc_id, bid_f, False)
            if cour_id > 0:
                replies["courier_accept"] = cp.AcceptContract(cour_id, False)
                replies["courier_complete"] = cp.CompleteContract(cour_id)
            b_after = self._snapshot_own_economy(station_id=st_id)

            conservation = None
            if party_a_before is not None and party_a_after is not None:
                conservation = verify_two_party_conservation(
                    party_a_before,
                    party_a_after,
                    b_before,
                    b_after,
                    stated_fees_isk=fees_f,
                )
                if not conservation.get("ok"):
                    return self._fail(
                        "c2_process_contracts",
                        cursor,
                        "; ".join(conservation.get("errors") or ["conservation check failed"]),
                        server_reply=replies,
                        c2_bal_before=b_before["isk"],
                        c2_bal_after=b_after["isk"],
                        c2_trit_before=b_before["items_by_type"].get(trit_tid, 0),
                        c2_trit_after=b_after["items_by_type"].get(trit_tid, 0),
                        b_before=b_before,
                        b_after=b_after,
                        conservation=conservation,
                    )

            return self._ok(
                "c2_process_contracts",
                cursor,
                server_reply=replies,
                c2_bal_before=b_before["isk"],
                c2_bal_after=b_after["isk"],
                c2_trit_before=b_before["items_by_type"].get(trit_tid, 0),
                c2_trit_after=b_after["items_by_type"].get(trit_tid, 0),
                b_before=b_before,
                b_after=b_after,
                conservation=conservation,
            )
        except Exception as exc:
            return self._fail("c2_process_contracts", cursor, exc)

    # ------------------------------------------------------------------
    # Duels (`crimewatch`)
    # ------------------------------------------------------------------

    def duel_challenge(self, target_char_id: int) -> Dict[str, Any]:
        cursor = self._mark_cursor()
        try:
            tid = _coerce_int(target_char_id, "target_char_id")
            if tid <= 0:
                return self._fail("duel_challenge", cursor, "Invalid target_char_id")
            sm = self._require_ready_sm()
            rep = sm.RemoteSvc("crimewatch").StartDuelChallenge(tid)
            if not bool(get_field(rep, "challengeIssued", False)):
                return self._fail(
                    "duel_challenge",
                    cursor,
                    "StartDuelChallenge did not issue challenge: %r" % (to_json_safe(rep),),
                    server_reply=rep,
                )
            return self._ok("duel_challenge", cursor, server_reply=rep, target_char_id=tid)
        except Exception as exc:
            return self._fail("duel_challenge", cursor, exc)

    def duel_respond(
        self,
        challenger_id: Optional[int] = None,
        accept: bool = True,
        expiry_time: Optional[int] = None,
        wait_timeout: Optional[float] = None,
    ) -> Dict[str, Any]:
        cursor = self._mark_cursor()
        try:
            cid = _coerce_int(challenger_id, "challenger_id") if challenger_id is not None else 0
            exp_ft = _coerce_int(expiry_time, "expiry_time") if expiry_time is not None else None
            if wait_timeout is not None:
                _coerce_float(wait_timeout, "wait_timeout", non_negative=True)
            sm = self._require_ready_sm()
            if (cid <= 0 or exp_ft is None) and isinstance(sm, PartnerServiceManager):
                with sm._lock:
                    if cid > 0 and cid in sm.pending_duel_challenges:
                        info = sm.pending_duel_challenges[cid]
                        if exp_ft is None:
                            exp_ft = info.get("expiry_time", 0)
                    elif cid <= 0 and sm.pending_duel_challenges:
                        last_cid = max(sm.pending_duel_challenges.keys())
                        info = sm.pending_duel_challenges[last_cid]
                        cid = last_cid
                        if exp_ft is None:
                            exp_ft = info.get("expiry_time", 0)
            if cid <= 0:
                return self._fail(
                    "duel_respond",
                    cursor,
                    "No challenger_id provided and no pending OnDuelChallenge received",
                )
            rep = sm.RemoteSvc("crimewatch").RespondToDuelChallenge(
                cid, _coerce_int(0 if exp_ft is None else exp_ft, "expiry_time"), bool(accept)
            )
            if accept:
                ev = self._wait_for_notifications(
                    cursor,
                    ("OnCrimewatchEngagementCreated", "OnCrimewatchEngagementUpdated"),
                    timeout=wait_timeout,
                )
                if ev is None:
                    return self._fail(
                        "duel_respond",
                        cursor,
                        "Accepted duel challenge but no OnCrimewatchEngagementCreated notification received",
                        server_reply=rep,
                    )
            if isinstance(sm, PartnerServiceManager):
                with sm._lock:
                    sm.pending_duel_challenges.pop(cid, None)
            return self._ok(
                "duel_respond",
                cursor,
                server_reply=rep,
                challenger_id=cid,
                accepted=bool(accept),
            )
        except Exception as exc:
            return self._fail("duel_respond", cursor, exc)

    # ------------------------------------------------------------------
    # Corporation (`corpRegistry`)
    # ------------------------------------------------------------------

    def corp_apply(self, corp_id: int, message: str = "Partner corp application") -> Dict[str, Any]:
        cursor = self._mark_cursor()
        try:
            cid = _coerce_int(corp_id, "corp_id")
            if cid <= 0:
                return self._fail("corp_apply", cursor, "Invalid corp_id")
            sm = self._require_ready_sm()
            rep = sm.RemoteSvc("corpRegistry").InsertApplication(cid, str(message))
            app_id = extract_int_id(rep, ("applicationID",), default=0)
            if app_id <= 0:
                return self._fail(
                    "corp_apply",
                    cursor,
                    "InsertApplication returned invalid applicationID %r" % (rep,),
                    server_reply=rep,
                )
            return self._ok(
                "corp_apply", cursor, server_reply=rep, corp_id=cid, application_id=app_id
            )
        except Exception as exc:
            return self._fail("corp_apply", cursor, exc)

    def corp_invite(self, target_char_id: int) -> Dict[str, Any]:
        cursor = self._mark_cursor()
        try:
            tid = _coerce_int(target_char_id, "target_char_id")
            if tid <= 0:
                return self._fail("corp_invite", cursor, "Invalid target_char_id")
            sm = self._require_ready_sm()
            rep = sm.RemoteSvc("corpRegistry").InsertInvitation(tid)
            app_id = extract_int_id(rep, ("applicationID",), default=0)
            return self._ok(
                "corp_invite", cursor, server_reply=rep, target_char_id=tid, application_id=app_id
            )
        except Exception as exc:
            return self._fail("corp_invite", cursor, exc)

    def corp_respond_application(self, application_id: int, action: str = "Accepted") -> Dict[str, Any]:
        cursor = self._mark_cursor()
        try:
            app_id = _coerce_int(application_id, "application_id")
            if app_id <= 0:
                return self._fail("corp_respond_application", cursor, "Invalid application_id")
            sm = self._require_ready_sm()
            self._clear_own_session_timer()
            rep = sm.RemoteSvc("corpRegistry").UpdateApplicationOffer(app_id, str(action))
            return self._ok(
                "corp_respond_application",
                cursor,
                server_reply=rep,
                application_id=app_id,
                action=str(action),
            )
        except Exception as exc:
            return self._fail("corp_respond_application", cursor, exc)

    def corp_leave(self, clear_timer: bool = True) -> Dict[str, Any]:
        cursor = self._mark_cursor()
        try:
            sm = self._require_ready_sm()
            if clear_timer:
                self._clear_own_session_timer()
            rep = sm.RemoteSvc("corpRegistry").ResignFromCorp()
            return self._ok("corp_leave", cursor, server_reply=rep)
        except Exception as exc:
            return self._fail("corp_leave", cursor, exc)

    def corp_kick_member(self, target_char_id: int) -> Dict[str, Any]:
        cursor = self._mark_cursor()
        try:
            tid = _coerce_int(target_char_id, "target_char_id")
            if tid <= 0:
                return self._fail("corp_kick_member", cursor, "Invalid target_char_id")
            sm = self._require_ready_sm()
            self._clear_own_session_timer()
            rep = sm.RemoteSvc("corpRegistry").KickOutMember(tid)
            return self._ok("corp_kick_member", cursor, server_reply=rep, kicked_char_id=tid)
        except Exception as exc:
            return self._fail("corp_kick_member", cursor, exc)

    # ------------------------------------------------------------------
    # Market (`marketProxy`)
    # ------------------------------------------------------------------

    @staticmethod
    def _extract_sell_order_meta(rep: Any) -> Dict[str, Any]:
        oid = extract_int_id(rep, ("orderID",), default=0)
        raw_oids = get_field(rep, "orderIDs", None)
        order_ids = [
            int(x)
            for x in (raw_oids if isinstance(raw_oids, (list, tuple)) else ())
            if is_numeric(x) and int(x) > 0
        ]
        if oid <= 0 and order_ids:
            oid = order_ids[0]
        return {"order_id": oid, "order_ids": order_ids or ([oid] if oid > 0 else [])}

    def market_place_buy_order(
        self,
        station_id: int = DEFAULT_JITA_STATION_ID,
        type_id: int = DEFAULT_TRITANIUM_TYPE_ID,
        price: float = 100.0,
        quantity: int = 5,
        order_range: int = -1,
        min_volume: int = 1,
        duration: int = 90,
        use_corp: bool = False,
        party_a_before: Optional[Dict[str, Any]] = None,
        party_a_after: Optional[Dict[str, Any]] = None,
        fees_isk: float = 0.0,
    ) -> Dict[str, Any]:
        cursor = self._mark_cursor()
        try:
            st_in = _coerce_int(station_id, "station_id")
            tid = _coerce_int(type_id, "type_id")
            price_f = _coerce_float(price, "price")
            qty = _coerce_int(quantity, "quantity")
            rng = _coerce_int(order_range, "order_range")
            mvol = _coerce_int(min_volume, "min_volume")
            dur = _coerce_int(duration, "duration")
            fees_f = _coerce_float(fees_isk, "fees_isk")
            if tid <= 0 or qty <= 0 or price_f <= 0.0 or mvol <= 0 or dur <= 0:
                return self._fail("c2_buy_tritanium", cursor, "Invalid market buy order parameters")
            self._require_ready_sm()
            st_id = st_in if st_in > 0 else self._resolve_station_id()
            if st_id <= 0:
                return self._fail("c2_buy_tritanium", cursor, "Invalid market buy order station_id")
        except Exception as exc:
            return self._fail("c2_buy_tritanium", cursor, exc)
        return self._run_conserved_action(
            "c2_buy_tritanium",
            cursor,
            lambda: self.sm.RemoteSvc("marketProxy").PlaceBuyOrder(
                st_id,
                tid,
                price_f,
                qty,
                rng,
                mvol,
                dur,
                bool(use_corp),
            ),
            station_id=st_id,
            party_a_before=party_a_before,
            party_a_after=party_a_after,
            fees_isk=fees_f,
            extra_fn=lambda rep, _bb, _ba: {"order_id": extract_int_id(rep, ("orderID",), default=0)},
        )

    def market_place_sell_order(
        self,
        station_id: int,
        type_id: int,
        item_id: int,
        price: float,
        quantity: int,
        duration: int = 90,
        use_corp: bool = False,
        expected_brokers_fee: Optional[float] = None,
        party_a_before: Optional[Dict[str, Any]] = None,
        party_a_after: Optional[Dict[str, Any]] = None,
        fees_isk: float = 0.0,
    ) -> Dict[str, Any]:
        cursor = self._mark_cursor()
        try:
            st_in = _coerce_int(station_id, "station_id")
            tid = _coerce_int(type_id, "type_id")
            iid = _coerce_int(item_id, "item_id")
            price_f = _coerce_float(price, "price")
            qty = _coerce_int(quantity, "quantity")
            dur = _coerce_int(duration, "duration")
            exp_fee = (
                _coerce_float(expected_brokers_fee, "expected_brokers_fee")
                if expected_brokers_fee is not None
                else None
            )
            fees_f = _coerce_float(fees_isk, "fees_isk")
            if tid <= 0 or iid <= 0 or qty <= 0 or price_f <= 0.0 or dur <= 0:
                return self._fail("market_place_sell_order", cursor, "Invalid market sell order parameters")
            self._require_ready_sm()
            st_id = st_in if st_in > 0 else self._resolve_station_id()
            if st_id <= 0:
                return self._fail("market_place_sell_order", cursor, "Invalid market sell order station_id")
        except Exception as exc:
            return self._fail("market_place_sell_order", cursor, exc)
        entry = {
            "stationID": st_id,
            "typeID": tid,
            "itemID": iid,
            "price": price_f,
            "quantity": qty,
        }
        return self._run_conserved_action(
            "market_place_sell_order",
            cursor,
            lambda: self.sm.RemoteSvc("marketProxy").PlaceMultiSellOrder(
                [entry], bool(use_corp), dur, exp_fee
            ),
            station_id=st_id,
            party_a_before=party_a_before,
            party_a_after=party_a_after,
            fees_isk=fees_f,
            extra_fn=lambda rep, _bb, _ba: self._extract_sell_order_meta(rep),
        )

    def market_cancel_order(
        self,
        order_id: int,
        region_id: int = DEFAULT_FORGE_REGION_ID,
    ) -> Dict[str, Any]:
        cursor = self._mark_cursor()
        try:
            oid = _coerce_int(order_id, "order_id")
            reg_id = _coerce_int(region_id, "region_id")
            if oid <= 0:
                return self._fail("market_cancel_order", cursor, "Invalid order_id")
            sm = self._require_ready_sm()
            rep = sm.RemoteSvc("marketProxy").CancelCharOrder(oid, reg_id)
            return self._ok("market_cancel_order", cursor, server_reply=rep, order_id=oid)
        except Exception as exc:
            return self._fail("market_cancel_order", cursor, exc)

    # ------------------------------------------------------------------
    # ISK Transfer (`account.GiveCash`) & Bounties (`bountyProxy.AddToBounty`)
    # ------------------------------------------------------------------

    def give_cash(
        self,
        target_id: int,
        amount_isk: float,
        reason: str = "",
        station_id: Optional[int] = None,
        party_a_before: Optional[Dict[str, Any]] = None,
        party_a_after: Optional[Dict[str, Any]] = None,
    ) -> Dict[str, Any]:
        cursor = self._mark_cursor()
        try:
            tid = _coerce_int(target_id, "target_id")
            amt = _coerce_float(amount_isk, "amount_isk")
            st_opt = _coerce_int(station_id, "station_id") if station_id is not None else None
            if tid <= 0 or amt <= 0.0:
                return self._fail("give_cash", cursor, "Invalid target_id or amount_isk")
        except Exception as exc:
            return self._fail("give_cash", cursor, exc)
        return self._run_conserved_action(
            "give_cash",
            cursor,
            lambda: self.sm.RemoteSvc("account").GiveCash(tid, amt, str(reason)),
            station_id=st_opt,
            party_a_before=party_a_before,
            party_a_after=party_a_after,
            fees_isk=0.0,
            expected_a_isk_delta=amt if (party_a_before is not None and party_a_after is not None) else None,
            expected_b_isk_delta=-amt,
        )

    def add_to_bounty(
        self,
        target_id: int,
        amount_isk: float,
        station_id: Optional[int] = None,
        party_a_before: Optional[Dict[str, Any]] = None,
        party_a_after: Optional[Dict[str, Any]] = None,
    ) -> Dict[str, Any]:
        cursor = self._mark_cursor()
        try:
            tid = _coerce_int(target_id, "target_id")
            amt = _coerce_float(amount_isk, "amount_isk")
            st_opt = _coerce_int(station_id, "station_id") if station_id is not None else None
            if tid <= 0 or amt < 100000.0:
                return self._fail(
                    "add_to_bounty", cursor, "Invalid target_id or amount_isk (minimum 100000.0 ISK)"
                )
        except Exception as exc:
            return self._fail("add_to_bounty", cursor, exc)
        return self._run_conserved_action(
            "add_to_bounty",
            cursor,
            lambda: self.sm.RemoteSvc("bountyProxy").AddToBounty(tid, amt),
            station_id=st_opt,
            party_a_before=party_a_before,
            party_a_after=party_a_after,
            fees_isk=amt,
            expected_a_isk_delta=0.0 if (party_a_before is not None and party_a_after is not None) else None,
            expected_b_isk_delta=-amt,
            extra_fn=lambda _r, _bb, _ba: {"target_id": tid},
        )

    # ------------------------------------------------------------------
    # Command Dispatch Table (IPC & Scenario Steps)
    # ------------------------------------------------------------------

    def execute_command(
        self,
        cmd: str,
        req: Optional[Dict[str, Any]] = None,
        propagate_exceptions: bool = False,
    ) -> Dict[str, Any]:
        """Executes a structured partner command dict and always fails closed on error."""
        self._last_exception = None
        self._last_error_payload = None
        cursor = self._mark_cursor()
        cmd_name = (
            str(cmd or (req.get("cmd") if isinstance(req, dict) else "") or "").strip()
            or "unknown"
        )
        try:
            res = self._execute_command_inner(cmd, req)
        except Exception as exc:
            res = self._fail(cmd_name, cursor, exc)
            if propagate_exceptions:
                raise
            return res
        if not res.get("ok"):
            self._last_error_payload = dict(res)
            if propagate_exceptions and self._last_exception is not None:
                raise self._last_exception
        return res

    def _execute_command_inner(
        self, cmd: str, req: Optional[Dict[str, Any]] = None
    ) -> Dict[str, Any]:
        payload = dict(req or {})
        name = str(cmd or payload.get("cmd") or "").strip()
        cursor = self._mark_cursor()

        if name in ("ensure_client2_ready", "partner_ready", "ensure_ready"):
            return self.ensure_ready(force=bool(payload.get("force", False)))
        if name in ("partner_disconnect", "disconnect"):
            return self.disconnect()
        if name in ("partner_reconnect", "reconnect"):
            return self.reconnect()
        if name in ("partner_get_state", "partner_state", "get_state"):
            return self.get_state(
                station_id=payload.get("station_id"),
                include_ship_cargo=bool(payload.get("include_ship_cargo", False)),
            )
        if name in ("partner_move_to_station", "move_to_station"):
            return self.move_to_station(
                station_id=payload.get("station_id", 0),
                solar_system_id=payload.get("solar_system_id"),
                allow_gm_travel=bool(payload.get("allow_gm_travel", False)),
            )
        if name in ("partner_move_to_grid", "move_to_grid"):
            return self.move_to_grid(
                solar_system_id=payload.get("solar_system_id"),
                target_item_id=payload.get("target_item_id"),
                warp_range=_coerce_float(payload.get("warp_range", 0.0), "warp_range"),
                target_ball_id=payload.get("target_ball_id"),
                allow_gm_travel=bool(payload.get("allow_gm_travel", False)),
                wait_timeout=payload.get("wait_timeout"),
            )
        if name in ("c2_undock_jita", "partner_undock", "undock"):
            return self.undock(solar_system_id=payload.get("solar_system_id"))
        if name in ("c2_check_ball_and_dock", "partner_check_ball_and_dock", "check_ball_and_dock"):
            return self.check_ball_and_dock(
                target_ball_id=payload.get("target_ball_id", 0),
                solar_system_id=payload.get("solar_system_id", DEFAULT_JITA_SYSTEM_ID),
                station_id=payload.get("station_id", DEFAULT_JITA_STATION_ID),
                wait_timeout=payload.get("wait_timeout"),
            )
        if name in ("test_chat_with_c2", "test_chat_with_partner"):
            return self.test_chat_with_partner(
                channel_id=str(payload.get("channel_id") or ""),
                msg=str(payload.get("msg") or ""),
                expect_incoming=bool(payload.get("expect_incoming", False)),
                wait_timeout=payload.get("wait_timeout"),
                since_cursor=payload.get("since_cursor"),
            )
        if name in ("partner_mark_chat_cursor", "mark_chat_cursor"):
            cur = self.mark_chat_cursor()
            return self._ok("mark_chat_cursor", cursor, server_reply={"cursor": cur}, cursor=cur)
        if name in ("partner_chat_create_channel", "chat_create_channel"):
            return self.chat_create_channel(
                name=str(payload.get("name") or ""),
                password=payload.get("password"),
                motd=str(payload.get("motd") or ""),
            )
        if name in ("partner_chat_add_character", "chat_add_character"):
            return self.chat_add_character(
                channel_id=str(payload.get("channel_id") or ""),
                target_char_id=payload.get("target_char_id", 0),
                mode=payload.get("mode", 1),
            )
        if name in ("partner_chat_join", "chat_join"):
            return self.chat_join(channel_id=str(payload.get("channel_id") or ""))
        if name in ("partner_chat_send", "chat_send"):
            return self.chat_send(
                channel_id=str(payload.get("channel_id") or ""),
                msg=str(payload.get("msg") or ""),
                join_if_needed=bool(payload.get("join_if_needed", False)),
                wait_timeout=payload.get("wait_timeout"),
            )
        if name in ("partner_chat_get_members", "chat_get_members"):
            return self.chat_get_members(channel_id=str(payload.get("channel_id") or ""))
        if name in ("partner_chat_received", "chat_get_received"):
            return self.chat_get_received(
                channel_id=payload.get("channel_id"),
                clear=bool(payload.get("clear", False)),
            )
        if name in ("partner_send_mail", "mail_send"):
            return self.mail_send(
                recipient_ids=payload.get("recipient_ids") if "recipient_ids" in payload else [],
                subject=str(payload.get("subject") or ""),
                body=str(payload.get("body") or ""),
                to_list_id=payload.get("to_list_id"),
                to_corp_or_alliance_id=payload.get("to_corp_or_alliance_id"),
            )
        if name in ("c2_read_mail", "partner_read_mail", "mail_read"):
            return self.mail_read(
                mail_id=payload.get("mail_id", 0),
                expected_substring=payload.get("expected_substring"),
                expected_sender_id=payload.get("expected_sender_id"),
                require_header=bool(payload.get("require_header", True)),
            )
        if name in ("partner_list_unread_mail", "mail_list_unread"):
            return self.mail_list_unread()
        if name in ("partner_fleet_create", "fleet_create"):
            return self.fleet_create(
                fleet_name=str(payload.get("fleet_name") or "Partner Fleet"),
                motd=str(payload.get("motd") or ""),
            )
        if name in ("partner_fleet_invite", "fleet_invite"):
            return self.fleet_invite(
                target_char_id=payload.get("target_char_id", 0),
                wing_id=payload.get("wing_id"),
                squad_id=payload.get("squad_id"),
                role=payload.get("role", 4),
            )
        if name in ("c2_accept_fleet", "partner_fleet_accept", "fleet_accept_invite"):
            return self.fleet_accept_invite(
                fleet_id=payload.get("fleet_id"),
                clear_timer=bool(payload.get("clear_timer", True)),
                wait_timeout=payload.get("wait_timeout"),
            )
        if name in ("partner_fleet_reject", "fleet_reject_invite"):
            return self.fleet_reject_invite(
                fleet_id=payload.get("fleet_id"),
                already_in_fleet=bool(payload.get("already_in_fleet", False)),
            )
        if name in ("partner_fleet_leave", "fleet_leave"):
            return self.fleet_leave()
        if name in ("partner_fleet_kick", "fleet_kick_member"):
            return self.fleet_kick_member(target_char_id=payload.get("target_char_id", 0))
        if name in ("partner_fleet_move_member", "fleet_move_member"):
            return self.fleet_move_member(
                target_char_id=payload.get("target_char_id", 0),
                wing_id=payload.get("wing_id", 0),
                squad_id=payload.get("squad_id", 0),
                role=payload.get("role", 4),
            )
        if name in ("partner_fleet_create_wing", "fleet_create_wing"):
            return self.fleet_create_wing(name=str(payload.get("name") or "New Wing"))
        if name in ("partner_fleet_create_squad", "fleet_create_squad"):
            return self.fleet_create_squad(
                wing_id=payload.get("wing_id", 0),
                name=str(payload.get("name") or "New Squad"),
            )
        if name in ("partner_fleet_warp", "fleet_warp"):
            return self.fleet_warp(
                destination_id=payload.get("destination_id", 0),
                min_range=payload.get("min_range", 0.0),
            )
        if name in ("partner_fleet_state", "fleet_get_state"):
            return self.fleet_get_state()
        if name in ("partner_trade_initiate", "trade_initiate"):
            return self.trade_initiate(
                target_char_id=payload.get("target_char_id", 0),
                station_id=payload.get("station_id"),
            )
        if name in ("partner_trade_add_item", "trade_add_item"):
            return self.trade_add_item(
                trade_id=payload.get("trade_id", 0),
                item_id=payload.get("item_id", 0),
                qty=payload.get("qty"),
                bound_id=payload.get("bound_id"),
            )
        if name in ("partner_trade_offer_money", "trade_offer_money"):
            return self.trade_offer_money(
                trade_id=payload.get("trade_id", 0),
                amount_isk=payload.get("amount_isk", 0.0),
                bound_id=payload.get("bound_id"),
            )
        if name in ("c2_complete_trade", "partner_trade_accept", "trade_accept"):
            return self.trade_accept(
                trade_id=payload.get("trade_id", 0),
                manifest=payload.get("manifest", True),
                bound_id=payload.get("bound_id"),
                station_id=payload.get("station_id"),
                add_items=payload.get("add_items"),
                offer_isk=payload.get("offer_isk"),
                expect_complete=payload.get("expect_complete"),
                party_a_before=payload.get("party_a_before"),
                party_a_after=payload.get("party_a_after"),
                fees_isk=payload.get("fees_isk", 0.0),
                wait_timeout=payload.get("wait_timeout"),
            )
        if name in ("partner_trade_cancel", "trade_cancel"):
            return self.trade_cancel(
                trade_id=payload.get("trade_id", 0),
                bound_id=payload.get("bound_id"),
                station_id=payload.get("station_id"),
                party_a_before=payload.get("party_a_before"),
                party_a_after=payload.get("party_a_after"),
            )
        if name in ("partner_trade_disconnect", "trade_disconnect"):
            return self.trade_disconnect(
                trade_id=payload.get("trade_id", 0),
                station_id=payload.get("station_id"),
            )
        if name in ("partner_contract_get_info", "contract_get_info"):
            return self.contract_get_info(contract_id=payload.get("contract_id", 0))
        if name in ("partner_contract_accept", "contract_accept"):
            return self.contract_accept(
                contract_id=payload.get("contract_id", 0),
                for_corp=bool(payload.get("for_corp", False)),
                station_id=payload.get("station_id"),
                party_a_before=payload.get("party_a_before"),
                party_a_after=payload.get("party_a_after"),
                fees_isk=payload.get("fees_isk", 0.0),
                escrowed_items_by_type=payload.get("escrowed_items_by_type"),
            )
        if name in ("partner_contract_bid", "contract_place_bid"):
            return self.contract_place_bid(
                contract_id=payload.get("contract_id", 0),
                bid_amount=payload.get("bid_amount", 0.0),
                for_corp=bool(payload.get("for_corp", False)),
                station_id=payload.get("station_id"),
                party_a_before=payload.get("party_a_before"),
                party_a_after=payload.get("party_a_after"),
                fees_isk=payload.get("fees_isk", 0.0),
            )
        if name in ("partner_contract_complete", "contract_complete"):
            return self.contract_complete(
                contract_id=payload.get("contract_id", 0),
                station_id=payload.get("station_id"),
                party_a_before=payload.get("party_a_before"),
                party_a_after=payload.get("party_a_after"),
                fees_isk=payload.get("fees_isk", 0.0),
            )
        if name in ("partner_contract_reject", "contract_reject"):
            return self.contract_reject(
                contract_id=payload.get("contract_id", 0),
                station_id=payload.get("station_id"),
                party_a_before=payload.get("party_a_before"),
                party_a_after=payload.get("party_a_after"),
            )
        if name in ("c2_process_contracts", "partner_process_contracts", "process_contracts"):
            return self.process_contracts(
                c_ex=payload.get("c_ex", 0),
                c_auc=payload.get("c_auc", 0),
                c_cour=payload.get("c_cour", 0),
                bid_amount=payload.get("bid_amount", 15000.0),
                station_id=payload.get("station_id", DEFAULT_JITA_STATION_ID),
                tritanium_type_id=payload.get("tritanium_type_id", DEFAULT_TRITANIUM_TYPE_ID),
                party_a_before=payload.get("party_a_before"),
                party_a_after=payload.get("party_a_after"),
                fees_isk=payload.get("fees_isk", 0.0),
            )
        if name in ("partner_duel_challenge", "duel_challenge"):
            return self.duel_challenge(target_char_id=payload.get("target_char_id", 0))
        if name in ("partner_duel_respond", "duel_respond"):
            return self.duel_respond(
                challenger_id=payload.get("challenger_id"),
                accept=bool(payload.get("accept", True)),
                expiry_time=payload.get("expiry_time"),
                wait_timeout=payload.get("wait_timeout"),
            )
        if name in ("partner_corp_apply", "corp_apply"):
            return self.corp_apply(
                corp_id=payload.get("corp_id", 0),
                message=str(payload.get("message") or "Partner corp application"),
            )
        if name in ("partner_corp_invite", "corp_invite"):
            return self.corp_invite(target_char_id=payload.get("target_char_id", 0))
        if name in ("partner_corp_respond_application", "corp_respond_application"):
            return self.corp_respond_application(
                application_id=payload.get("application_id", 0),
                action=str(payload.get("action") or "Accepted"),
            )
        if name in ("partner_corp_leave", "corp_leave"):
            return self.corp_leave(clear_timer=bool(payload.get("clear_timer", True)))
        if name in ("partner_corp_kick", "corp_kick_member"):
            return self.corp_kick_member(target_char_id=payload.get("target_char_id", 0))
        if name in ("c2_buy_tritanium", "partner_place_buy_order", "market_place_buy_order"):
            qty_val = payload["qty"] if "qty" in payload else payload.get("quantity", 5)
            return self.market_place_buy_order(
                station_id=payload.get("station_id", DEFAULT_JITA_STATION_ID),
                type_id=payload.get("type_id", DEFAULT_TRITANIUM_TYPE_ID),
                price=payload.get("price", 100.0),
                quantity=qty_val,
                order_range=payload.get("order_range", -1),
                min_volume=payload.get("min_volume", 1),
                duration=payload.get("duration", 90),
                use_corp=bool(payload.get("use_corp", False)),
                party_a_before=payload.get("party_a_before"),
                party_a_after=payload.get("party_a_after"),
                fees_isk=payload.get("fees_isk", 0.0),
            )
        if name in ("partner_place_sell_order", "market_place_sell_order"):
            qty_val = payload["qty"] if "qty" in payload else payload.get("quantity", 0)
            return self.market_place_sell_order(
                station_id=payload.get("station_id", DEFAULT_JITA_STATION_ID),
                type_id=payload.get("type_id", 0),
                item_id=payload.get("item_id", 0),
                price=payload.get("price", 0.0),
                quantity=qty_val,
                duration=payload.get("duration", 90),
                use_corp=bool(payload.get("use_corp", False)),
                expected_brokers_fee=payload.get("expected_brokers_fee"),
                party_a_before=payload.get("party_a_before"),
                party_a_after=payload.get("party_a_after"),
                fees_isk=payload.get("fees_isk", 0.0),
            )
        if name in ("partner_cancel_order", "market_cancel_order"):
            return self.market_cancel_order(
                order_id=payload.get("order_id", 0),
                region_id=payload.get("region_id", DEFAULT_FORGE_REGION_ID),
            )
        if name in ("partner_give_cash", "give_cash"):
            return self.give_cash(
                target_id=payload.get("target_id", 0),
                amount_isk=payload.get("amount_isk", 0.0),
                reason=str(payload.get("reason") or ""),
                station_id=payload.get("station_id"),
                party_a_before=payload.get("party_a_before"),
                party_a_after=payload.get("party_a_after"),
            )
        if name in ("partner_add_to_bounty", "add_to_bounty"):
            return self.add_to_bounty(
                target_id=payload.get("target_id", 0),
                amount_isk=payload.get("amount_isk", 0.0),
                station_id=payload.get("station_id"),
                party_a_before=payload.get("party_a_before"),
                party_a_after=payload.get("party_a_after"),
            )
        return self._fail(name or "unknown", cursor, "unknown cmd %s" % name)


KNOWN_PARTNER_COMMANDS = frozenset({
    "ensure_client2_ready", "partner_ready", "ensure_ready",
    "partner_disconnect", "disconnect",
    "partner_reconnect", "reconnect",
    "partner_get_state", "partner_state", "get_state",
    "partner_move_to_station", "move_to_station",
    "partner_move_to_grid", "move_to_grid",
    "c2_undock_jita", "partner_undock", "undock",
    "c2_check_ball_and_dock", "partner_check_ball_and_dock", "check_ball_and_dock",
    "test_chat_with_c2", "test_chat_with_partner",
    "partner_mark_chat_cursor", "mark_chat_cursor",
    "partner_chat_create_channel", "chat_create_channel",
    "partner_chat_add_character", "chat_add_character",
    "partner_chat_join", "chat_join",
    "partner_chat_send", "chat_send",
    "partner_chat_get_members", "chat_get_members",
    "partner_chat_received", "chat_get_received",
    "partner_send_mail", "mail_send",
    "c2_read_mail", "partner_read_mail", "mail_read",
    "partner_list_unread_mail", "mail_list_unread",
    "partner_fleet_create", "fleet_create",
    "partner_fleet_invite", "fleet_invite",
    "c2_accept_fleet", "partner_fleet_accept", "fleet_accept_invite",
    "partner_fleet_reject", "fleet_reject_invite",
    "partner_fleet_leave", "fleet_leave",
    "partner_fleet_kick", "fleet_kick_member",
    "partner_fleet_move_member", "fleet_move_member",
    "partner_fleet_create_wing", "fleet_create_wing",
    "partner_fleet_create_squad", "fleet_create_squad",
    "partner_fleet_warp", "fleet_warp",
    "partner_fleet_state", "fleet_get_state",
    "partner_trade_initiate", "trade_initiate",
    "partner_trade_add_item", "trade_add_item",
    "partner_trade_offer_money", "trade_offer_money",
    "c2_complete_trade", "partner_trade_accept", "trade_accept",
    "partner_trade_cancel", "trade_cancel",
    "partner_trade_disconnect", "trade_disconnect",
    "partner_contract_get_info", "contract_get_info",
    "partner_contract_accept", "contract_accept",
    "partner_contract_bid", "contract_place_bid",
    "partner_contract_complete", "contract_complete",
    "partner_contract_reject", "contract_reject",
    "c2_process_contracts", "partner_process_contracts", "process_contracts",
    "partner_duel_challenge", "duel_challenge",
    "partner_duel_respond", "duel_respond",
    "partner_corp_apply", "corp_apply",
    "partner_corp_invite", "corp_invite",
    "partner_corp_respond_application", "corp_respond_application",
    "partner_corp_leave", "corp_leave",
    "partner_corp_kick", "corp_kick_member",
    "c2_buy_tritanium", "partner_place_buy_order", "market_place_buy_order",
    "partner_place_sell_order", "market_place_sell_order",
    "partner_cancel_order", "market_cancel_order",
    "partner_give_cash", "give_cash",
    "partner_add_to_bounty", "add_to_bounty",
})
