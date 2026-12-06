#!/usr/bin/python3
# -*- coding: utf-8 -*-
"""Deterministic 2-player Probe 10 (Station Trade + Disconnect Rollback) and
Probe 11 (Fleet Hierarchy + Align-To Broadcast + Fleet Warp) runner and oracles.

Implements Probes #10 and #11 from GH #1241 directly on top of
`partner_driver.py` (GH #1203) without duplicating MachoNet/login boilerplate.

Probes covered:
  - Probe 10 (`p2p_station_trade_and_disconnect_rollback`):
      * Trade 1: primary initiates station trade (`trademgr.InitiateTrade`,
        verifying #1188 `OnTradeInitiate` bound trade session), offers an item
        stack + ISK, partner offers ISK, both `MakeOffer(True)`.
      * Conservation oracle: exact `ISK_1 + ISK_2 == const`, exact per-party net
        ISK deltas, exact `items_1 U items_2 == const` (every `typeID` quantity
        and every `itemID` accounted for with zero duplication).
      * Trade 2: start a 2nd trade, stage item (+ optional ISK), disconnect
        partner mid-trade without accepting or aborting.
      * Rollback oracle: `OnTradeCancel` received by survivor, stale Trade 2
        handle rejected fail-closed, partner reconnects cleanly, exact zero ISK
        delta and exact per-party `itemID`/quantity restoration, zero item
        duplication, and zero stuck escrow / trade lock.

  - Probe 11 (`fleet_hierarchy_broadcast_and_fleet_warp`):
      * Primary forms fleet (`fleetMgr.CreateFleet`), invites partner
        (`Invite` / `AcceptInvite`), creates a Wing + Squad, moves partner to
        Squad Commander (`role == 3`), undocks both to the same Jita stargate,
        sends an `AlignTo` broadcast (`SendBroadcast`), and executes `FleetWarp`
        while issuing mid-warp `beyonce.UpdateStateRequest` probes to verify the
        #1175 `ctx.active_warps` contract so neither ship is force-stopped
        mid-tunnel and both arrive together on the destination gate grid.

Python compatibility: runs cleanly on macOS `/usr/bin/python3` (Python 3.9.6+).
"""

from __future__ import annotations

import argparse
from datetime import datetime, timezone
import json
import math
import os
from pathlib import Path
import sys
import time
from typing import Any, Callable, Dict, Iterable, List, Optional, Sequence, Set, Tuple, Union

HARNESS_DIR = Path(__file__).resolve().parent
PROBES_SCENARIO_DIR = HARNESS_DIR / "scenarios" / "probes"
if str(HARNESS_DIR) not in sys.path:
    sys.path.insert(0, str(HARNESS_DIR))

import partner_driver as pd  # noqa: E402


PROBE_10_ID = "p2p_station_trade_and_disconnect_rollback"
PROBE_11_ID = "fleet_hierarchy_broadcast_and_fleet_warp"
PROBE_10_SPEC_PATH = PROBES_SCENARIO_DIR / ("%s.json" % PROBE_10_ID)
PROBE_11_SPEC_PATH = PROBES_SCENARIO_DIR / ("%s.json" % PROBE_11_ID)

FLEET_ROLE_COMMANDER = 1
FLEET_ROLE_WING_COMMANDER = 2
FLEET_ROLE_SQUAD_COMMANDER = 3
FLEET_ROLE_SQUAD_MEMBER = 4

DEFAULT_JITA_SYSTEM_ID = pd.DEFAULT_JITA_SYSTEM_ID
DEFAULT_JITA_STATION_ID = pd.DEFAULT_JITA_STATION_ID
DEFAULT_TRITANIUM_TYPE_ID = pd.DEFAULT_TRITANIUM_TYPE_ID
DEFAULT_STAGING_GATE_ID = 50001249  # Stargate (Perimeter) in Jita
DEFAULT_WARP_DEST_ID = 50013876  # Stargate (Sobaseki) in Jita
DEFAULT_WARP_DEST_TYPE_ID = 29629
DEFAULT_ALIGN_BROADCAST_NAME = "AlignTo"
DEFAULT_LANDING_DISTANCE_MAX_M = 250_000.0
DEFAULT_FLEET_WARP_SPREAD_MAX_M = 250_000.0

FORBIDDEN_PROBE_ACTIONS = frozenset(
    {
        "slash_command",
        "run_slash",
        "advance_server_time",
        "advance_clock",
        "clear_timers",
        "time_control",
    }
)


class ProbeSpecValidationError(ValueError):
    """Raised when a declarative Probe 10/11 JSON spec fails static validation."""


def utc_now_iso() -> str:
    return datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def _coerce_positive_int(val: Any, field_name: str) -> int:
    num = pd._coerce_int(val, field_name)
    if num <= 0:
        raise ValueError("%s must be > 0, got %r" % (field_name, val))
    return num


def _coerce_non_negative_float(val: Any, field_name: str) -> float:
    return pd._coerce_float(val, field_name, non_negative=True)


def _distance_3d(a: Tuple[float, float, float], b: Tuple[float, float, float]) -> float:
    dx = float(a[0]) - float(b[0])
    dy = float(a[1]) - float(b[1])
    dz = float(a[2]) - float(b[2])
    return math.sqrt(dx * dx + dy * dy + dz * dz)


def _extract_vec3(val: Any) -> Optional[Tuple[float, float, float]]:
    if isinstance(val, (list, tuple)) and len(val) == 3:
        if all(pd.is_numeric(x) for x in val):
            return (float(val[0]), float(val[1]), float(val[2]))
    if isinstance(val, dict):
        x = val.get("x")
        y = val.get("y")
        z = val.get("z")
        if pd.is_numeric(x) and pd.is_numeric(y) and pd.is_numeric(z):
            return (float(x), float(y), float(z))
    return None


def _normalize_items_by_id(raw: Any) -> Dict[int, Dict[str, Any]]:
    """Normalizes `items_by_id` maps (int or str keys) into `{item_id: {type_id, qty, singleton}}`."""
    if not isinstance(raw, dict):
        return {}
    out: Dict[int, Dict[str, Any]] = {}
    for k, v in raw.items():
        iid = pd._coerce_int(k, "item_id")
        if iid <= 0 or not isinstance(v, dict):
            continue
        tid = pd._coerce_int(v.get("type_id"), "type_id")
        qty = pd._coerce_int(v.get("qty"), "qty")
        singleton = bool(v.get("singleton", False))
        out[iid] = {"type_id": tid, "qty": qty, "singleton": singleton}
    return out


def _normalize_type_qty_map(raw: Optional[Dict[Any, Any]]) -> Dict[int, int]:
    out: Dict[int, int] = {}
    if not isinstance(raw, dict):
        return out
    for k, v in raw.items():
        tid = pd._coerce_int(k, "type_id")
        qty = pd._coerce_int(v, "quantity")
        if qty != 0:
            out[tid] = out.get(tid, 0) + qty
    return out


# ---------------------------------------------------------------------------
# Declarative Probe Spec Loader & Static Validator
# ---------------------------------------------------------------------------


def resolve_probe_spec_path(path_or_id: Union[str, os.PathLike]) -> Path:
    raw = str(path_or_id).strip()
    if raw in ("10", PROBE_10_ID):
        return PROBE_10_SPEC_PATH
    if raw in ("11", PROBE_11_ID):
        return PROBE_11_SPEC_PATH
    cand = Path(raw)
    if cand.is_file():
        return cand
    under_dir = PROBES_SCENARIO_DIR / (raw if raw.endswith(".json") else ("%s.json" % raw))
    if under_dir.is_file():
        return under_dir
    raise ProbeSpecValidationError("Probe spec not found: %r" % (path_or_id,))


def validate_probe_spec(spec: Dict[str, Any]) -> Dict[str, Any]:
    """Validates a Probe 10 or Probe 11 declarative JSON contract fail-closed."""
    if not isinstance(spec, dict):
        raise ProbeSpecValidationError("Probe spec must be a JSON object")
    if spec.get("schema_version") != 1:
        raise ProbeSpecValidationError("schema_version must be 1, got %r" % (spec.get("schema_version"),))
    probe_id = str(spec.get("id") or "").strip()
    if probe_id not in (PROBE_10_ID, PROBE_11_ID):
        raise ProbeSpecValidationError("Unsupported probe id: %r" % (probe_id,))
    probe_num = spec.get("probe_number")
    expected_num = 10 if probe_id == PROBE_10_ID else 11
    if probe_num != expected_num or isinstance(probe_num, bool):
        raise ProbeSpecValidationError(
            "probe_number must be %d for %s, got %r" % (expected_num, probe_id, probe_num)
        )
    if spec.get("issue") != 1241 or isinstance(spec.get("issue"), bool):
        raise ProbeSpecValidationError("issue must be 1241, got %r" % (spec.get("issue"),))
    if spec.get("players") != 2 or isinstance(spec.get("players"), bool):
        raise ProbeSpecValidationError("players must be 2, got %r" % (spec.get("players"),))

    deps = spec.get("dependencies")
    if not isinstance(deps, list) or 1203 not in deps:
        raise ProbeSpecValidationError("dependencies must list 1203 (partner_driver)")
    if probe_id == PROBE_10_ID and 1188 not in deps:
        raise ProbeSpecValidationError("Probe 10 dependencies must include 1188 (OnTradeInitiate)")
    if probe_id == PROBE_11_ID and 1175 not in deps:
        raise ProbeSpecValidationError("Probe 11 dependencies must include 1175 (ctx.active_warps)")

    start = spec.get("starting_state")
    if not isinstance(start, dict):
        raise ProbeSpecValidationError("starting_state must be an object")
    try:
        _coerce_positive_int(start.get("solar_system_id"), "starting_state.solar_system_id")
        _coerce_positive_int(start.get("station_id"), "starting_state.station_id")
    except (TypeError, ValueError) as exc:
        raise ProbeSpecValidationError(str(exc)) from exc

    for party_key in ("primary", "partner"):
        party = start.get(party_key)
        if not isinstance(party, dict):
            raise ProbeSpecValidationError("starting_state.%s must be an object" % party_key)
        if not str(party.get("username") or "").strip():
            raise ProbeSpecValidationError("starting_state.%s.username must be non-empty" % party_key)
        if not str(party.get("password") or "").strip():
            raise ProbeSpecValidationError("starting_state.%s.password must be non-empty" % party_key)
        try:
            _coerce_positive_int(party.get("character_id"), "starting_state.%s.character_id" % party_key)
        except (TypeError, ValueError) as exc:
            raise ProbeSpecValidationError(str(exc)) from exc
        if party.get("is_gm") is not False:
            raise ProbeSpecValidationError(
                "starting_state.%s.is_gm must be false so normal player permissions are exercised"
                % party_key
            )
    if start["primary"]["character_id"] == start["partner"]["character_id"]:
        raise ProbeSpecValidationError("primary and partner character_id must be distinct")

    params = spec.get("parameters")
    if not isinstance(params, dict):
        raise ProbeSpecValidationError("parameters must be an object")
    oracles = spec.get("oracles")
    if not isinstance(oracles, dict) or not oracles:
        raise ProbeSpecValidationError("oracles must be a non-empty object")

    try:
        if probe_id == PROBE_10_ID:
            _coerce_positive_int(params.get("trade1_primary_item_type_id"), "trade1_primary_item_type_id")
            _coerce_positive_int(params.get("trade1_primary_item_qty"), "trade1_primary_item_qty")
            _coerce_non_negative_float(params.get("trade1_primary_offer_isk"), "trade1_primary_offer_isk")
            _coerce_non_negative_float(params.get("trade1_partner_offer_isk"), "trade1_partner_offer_isk")
            _coerce_positive_int(params.get("trade2_staged_item_type_id"), "trade2_staged_item_type_id")
            _coerce_positive_int(params.get("trade2_staged_item_qty"), "trade2_staged_item_qty")
            _coerce_non_negative_float(params.get("trade2_staged_offer_isk"), "trade2_staged_offer_isk")
            _coerce_non_negative_float(params.get("tolerance_isk", 0.01), "tolerance_isk")
            _coerce_non_negative_float(params.get("event_wait_timeout_sec", 3.0), "event_wait_timeout_sec")
            for req_oracle in ("trade1_conservation", "trade2_disconnect_rollback"):
                if not isinstance(oracles.get(req_oracle), dict):
                    raise ProbeSpecValidationError("Probe 10 missing oracle block %r" % (req_oracle,))
        else:
            if not str(params.get("fleet_name") or "").strip():
                raise ProbeSpecValidationError("Probe 11 fleet_name must be non-empty")
            if not str(params.get("wing_name") or "").strip():
                raise ProbeSpecValidationError("Probe 11 wing_name must be non-empty")
            if not str(params.get("squad_name") or "").strip():
                raise ProbeSpecValidationError("Probe 11 squad_name must be non-empty")
            role_i = pd._coerce_int(params.get("partner_target_role"), "partner_target_role")
            if role_i != FLEET_ROLE_SQUAD_COMMANDER:
                raise ProbeSpecValidationError(
                    "Probe 11 partner_target_role must be 3 (Squad Commander), got %r" % (role_i,)
                )
            gate_id = _coerce_positive_int(params.get("staging_gate_id"), "staging_gate_id")
            dest_id = _coerce_positive_int(params.get("warp_destination_id"), "warp_destination_id")
            if gate_id == dest_id:
                raise ProbeSpecValidationError("staging_gate_id and warp_destination_id must differ")
            if str(params.get("broadcast_name") or "").strip() != DEFAULT_ALIGN_BROADCAST_NAME:
                raise ProbeSpecValidationError(
                    "Probe 11 broadcast_name must be %r, got %r"
                    % (DEFAULT_ALIGN_BROADCAST_NAME, params.get("broadcast_name"))
                )
            _coerce_non_negative_float(params.get("warp_min_range_m", 0.0), "warp_min_range_m")
            probes_n = _coerce_positive_int(params.get("mid_warp_update_probes", 2), "mid_warp_update_probes")
            if probes_n < 1:
                raise ProbeSpecValidationError("mid_warp_update_probes must be >= 1")
            _coerce_non_negative_float(params.get("mid_warp_probe_delay_sec", 0.5), "mid_warp_probe_delay_sec")
            _coerce_non_negative_float(params.get("warp_completion_timeout_sec", 90.0), "warp_completion_timeout_sec")
            _coerce_non_negative_float(params.get("landing_distance_max_m", DEFAULT_LANDING_DISTANCE_MAX_M), "landing_distance_max_m")
            _coerce_non_negative_float(params.get("fleet_warp_spread_max_m", DEFAULT_FLEET_WARP_SPREAD_MAX_M), "fleet_warp_spread_max_m")
            for req_oracle in (
                "fleet_hierarchy",
                "staging_on_same_gate",
                "align_to_broadcast",
                "fleet_warp_active_warps_contract",
            ):
                if not isinstance(oracles.get(req_oracle), dict):
                    raise ProbeSpecValidationError("Probe 11 missing oracle block %r" % (req_oracle,))
    except (TypeError, ValueError) as exc:
        if isinstance(exc, ProbeSpecValidationError):
            raise
        raise ProbeSpecValidationError(str(exc)) from exc

    steps = spec.get("steps")
    if not isinstance(steps, list) or not steps:
        raise ProbeSpecValidationError("steps must be a non-empty list")
    seen_step_ids: Set[str] = set()
    for idx, step in enumerate(steps):
        if not isinstance(step, dict):
            raise ProbeSpecValidationError("step[%d] must be an object" % idx)
        sid = str(step.get("id") or "").strip()
        if not sid:
            raise ProbeSpecValidationError("step[%d] missing id" % idx)
        if sid in seen_step_ids:
            raise ProbeSpecValidationError("duplicate step id %r" % (sid,))
        seen_step_ids.add(sid)
        actor = str(step.get("actor") or "").strip()
        if actor not in ("primary", "partner", "both"):
            raise ProbeSpecValidationError("step %r has invalid actor %r" % (sid, actor))
        act = str(step.get("action") or "").strip()
        if not act:
            raise ProbeSpecValidationError("step %r missing action" % (sid,))
        if act.lower() in FORBIDDEN_PROBE_ACTIONS or act.startswith("/"):
            raise ProbeSpecValidationError("step %r uses forbidden GM/time-control action %r" % (sid, act))
        checks = step.get("checks")
        if not isinstance(checks, dict) or not checks:
            raise ProbeSpecValidationError("step %r must declare non-empty checks" % (sid,))

    return dict(spec)


def load_probe_spec(path_or_id: Union[str, os.PathLike]) -> Dict[str, Any]:
    path = resolve_probe_spec_path(path_or_id)
    try:
        raw = json.loads(path.read_text(encoding="utf-8"))
    except Exception as exc:
        raise ProbeSpecValidationError("Failed to load probe spec %s: %s" % (path, exc)) from exc
    return validate_probe_spec(raw)


# ---------------------------------------------------------------------------
# Probe 10 Oracles: Strict Conservation & Disconnect Rollback
# ---------------------------------------------------------------------------


def select_trade_stack(
    snapshot: Dict[str, Any],
    preferred_type_id: int = DEFAULT_TRITANIUM_TYPE_ID,
    required_qty: int = 1,
    excluded_item_ids: Optional[Iterable[int]] = None,
) -> Dict[str, Any]:
    """Selects a tradeable non-singleton station hangar stack meeting `required_qty`.

    Prefers `preferred_type_id`, falling back only if `preferred_type_id <= 0`.
    Fails closed (`ValueError`) when no suitable stack exists.
    """
    req_qty = _coerce_positive_int(required_qty, "required_qty")
    pref_tid = pd._coerce_int(preferred_type_id, "preferred_type_id")
    excluded = set(int(x) for x in (excluded_item_ids or ()))
    items_by_id = _normalize_items_by_id(snapshot.get("items_by_id"))
    candidates: List[Tuple[int, Dict[str, Any]]] = []
    for iid in sorted(items_by_id.keys()):
        if iid in excluded:
            continue
        meta = items_by_id[iid]
        if meta["singleton"]:
            continue
        if pref_tid > 0 and meta["type_id"] != pref_tid:
            continue
        if meta["qty"] >= req_qty:
            candidates.append((iid, meta))
    if not candidates:
        raise ValueError(
            "No non-singleton stack found with type_id=%d and qty>=%d in snapshot (items_by_type=%r)"
            % (pref_tid, req_qty, snapshot.get("items_by_type"))
        )
    chosen_id, chosen_meta = candidates[0]
    return {
        "item_id": chosen_id,
        "type_id": chosen_meta["type_id"],
        "available_qty": chosen_meta["qty"],
        "trade_qty": req_qty,
    }


def verify_trade_completion_conservation(
    party_a_before: Dict[str, Any],
    party_a_after: Dict[str, Any],
    party_b_before: Dict[str, Any],
    party_b_after: Dict[str, Any],
    *,
    primary_offer_isk: float = 0.0,
    partner_offer_isk: float = 0.0,
    expected_a_to_b_by_type: Optional[Dict[Any, Any]] = None,
    expected_b_to_a_by_type: Optional[Dict[Any, Any]] = None,
    tolerance_isk: float = 0.01,
    partner_initiate_bound_id: Optional[int] = None,
    require_initiate_bound_id: bool = False,
    primary_completed_notif: Optional[bool] = None,
    partner_completed_notif: Optional[bool] = None,
    require_complete_notifications: bool = False,
) -> Dict[str, Any]:
    """Strict Probe 10 Trade-1 conservation oracle.

    Enforces:
      1. `ISK_1 + ISK_2 == const` (zero fees, exact `IskCents` via `partner_driver`).
      2. Exact per-party ISK deltas:
         `a_delta == partner_offer_isk - primary_offer_isk`,
         `b_delta == primary_offer_isk - partner_offer_isk`.
      3. `items_1 U items_2 == const` across every `typeID`, plus exact per-party
         transfer deltas matching `expected_a_to_b_by_type` / `expected_b_to_a_by_type`.
      4. Strict `itemID` conservation:
         - Zero cross-owner `itemID` overlap in pre- or post-trade snapshots.
         - Every singleton `itemID` is preserved intact (no dupe, no loss, no ID mutation).
         - Every untraded `typeID`'s item IDs and quantities remain untouched.
         - Any newly spawned `itemID` must be a non-singleton split of a traded `typeID`
           whose quantity is strictly conserved against the union before trade.
      5. Optional `#1188` `OnTradeInitiate` bound session and `OnTradeComplete` checks.
    """
    errors: List[str] = []
    try:
        p_offer = _coerce_non_negative_float(primary_offer_isk, "primary_offer_isk")
        b_offer = _coerce_non_negative_float(partner_offer_isk, "partner_offer_isk")
        tol = _coerce_non_negative_float(tolerance_isk, "tolerance_isk")
        exp_a_isk_delta = (pd.isk_to_cents(b_offer) - pd.isk_to_cents(p_offer)) / 100.0
        exp_b_isk_delta = -exp_a_isk_delta

        base = pd.verify_two_party_conservation(
            party_a_before,
            party_a_after,
            party_b_before,
            party_b_after,
            stated_fees_isk=0.0,
            tolerance_isk=tol,
            expected_a_isk_delta=exp_a_isk_delta,
            expected_b_isk_delta=exp_b_isk_delta,
        )
        errors.extend(base.get("errors") or [])

        a_to_b = _normalize_type_qty_map(expected_a_to_b_by_type)
        b_to_a = _normalize_type_qty_map(expected_b_to_a_by_type)
        traded_types: Set[int] = set(a_to_b.keys()) | set(b_to_a.keys())
        item_deltas = base.get("item_deltas_by_type") or {}
        transfer_ok = True
        for tid in sorted(traded_types):
            exp_a_qty_delta = b_to_a.get(tid, 0) - a_to_b.get(tid, 0)
            exp_b_qty_delta = a_to_b.get(tid, 0) - b_to_a.get(tid, 0)
            entry = item_deltas.get(tid) or {}
            act_a = int(entry.get("a_delta", 0))
            act_b = int(entry.get("b_delta", 0))
            if act_a != exp_a_qty_delta or act_b != exp_b_qty_delta:
                transfer_ok = False
                errors.append(
                    "Trade 1 transfer delta mismatch for typeID=%d: a_delta=%+d (expected %+d), b_delta=%+d (expected %+d)"
                    % (tid, act_a, exp_a_qty_delta, act_b, exp_b_qty_delta)
                )

        # Strict itemID conservation across items_1 U items_2
        a_ids_b = _normalize_items_by_id(party_a_before.get("items_by_id"))
        b_ids_b = _normalize_items_by_id(party_b_before.get("items_by_id"))
        a_ids_a = _normalize_items_by_id(party_a_after.get("items_by_id"))
        b_ids_a = _normalize_items_by_id(party_b_after.get("items_by_id"))

        item_ids_conserved = True
        pre_overlap = sorted(set(a_ids_b.keys()) & set(b_ids_b.keys()))
        if pre_overlap:
            item_ids_conserved = False
            errors.append("Pre-trade snapshots already had duplicate itemID(s) across both parties: %r" % (pre_overlap,))
        post_overlap = sorted(set(a_ids_a.keys()) & set(b_ids_a.keys()))
        if post_overlap:
            item_ids_conserved = False
            if not any("Duplicate itemID" in e for e in errors):
                errors.append("Duplicate itemID(s) owned by both parties after Trade 1: %r" % (post_overlap,))

        union_b: Dict[int, Dict[str, Any]] = {}
        for iid, meta in a_ids_b.items():
            union_b[iid] = dict(meta, owner="primary")
        for iid, meta in b_ids_b.items():
            union_b[iid] = dict(meta, owner="partner")

        union_a: Dict[int, Dict[str, Any]] = {}
        for iid, meta in a_ids_a.items():
            union_a[iid] = dict(meta, owner="primary")
        for iid, meta in b_ids_a.items():
            union_a[iid] = dict(meta, owner="partner")

        # 1) Every singleton itemID must survive identically (only owner may change if traded).
        for iid, meta_b in sorted(union_b.items()):
            if meta_b["singleton"]:
                meta_a = union_a.get(iid)
                if meta_a is None:
                    item_ids_conserved = False
                    errors.append("Singleton itemID=%d (typeID=%d) vanished during Trade 1" % (iid, meta_b["type_id"]))
                elif meta_a["type_id"] != meta_b["type_id"] or meta_a["qty"] != meta_b["qty"] or not meta_a["singleton"]:
                    item_ids_conserved = False
                    errors.append(
                        "Singleton itemID=%d mutated during Trade 1: before=%r after=%r"
                        % (iid, meta_b, meta_a)
                    )
                elif meta_b["type_id"] not in traded_types and meta_a["owner"] != meta_b["owner"]:
                    item_ids_conserved = False
                    errors.append(
                        "Untraded singleton itemID=%d changed owner from %s to %s"
                        % (iid, meta_b["owner"], meta_a["owner"])
                    )

        # 2) Every untraded typeID must keep exact itemID, owner, and quantity.
        for iid, meta_b in sorted(union_b.items()):
            if meta_b["type_id"] not in traded_types:
                meta_a = union_a.get(iid)
                if meta_a != meta_b:
                    item_ids_conserved = False
                    errors.append(
                        "Untraded itemID=%d (typeID=%d) changed during Trade 1: before=%r after=%r"
                        % (iid, meta_b["type_id"], meta_b, meta_a)
                    )

        # 3) Any newly appearing itemID in union_a must belong to a traded non-singleton stack split.
        new_ids = sorted(set(union_a.keys()) - set(union_b.keys()))
        new_qty_by_type: Dict[int, int] = {}
        for iid in new_ids:
            meta_a = union_a[iid]
            if meta_a["singleton"]:
                item_ids_conserved = False
                errors.append(
                    "Unexpected newly minted singleton itemID=%d (typeID=%d) during Trade 1"
                    % (iid, meta_a["type_id"])
                )
            elif meta_a["type_id"] not in traded_types:
                item_ids_conserved = False
                errors.append(
                    "Unexpected newly minted untraded itemID=%d (typeID=%d, qty=%d) during Trade 1"
                    % (iid, meta_a["type_id"], meta_a["qty"])
                )
            else:
                new_qty_by_type[meta_a["type_id"]] = new_qty_by_type.get(meta_a["type_id"], 0) + meta_a["qty"]

        for tid, new_q in sorted(new_qty_by_type.items()):
            max_split = a_to_b.get(tid, 0) + b_to_a.get(tid, 0)
            if new_q > max_split:
                item_ids_conserved = False
                errors.append(
                    "Split-stack quantity %d for typeID=%d exceeds traded quantity %d"
                    % (new_q, tid, max_split)
                )

        # 4) Verify per-type totals across items_by_id match before vs after (catches items_by_id vs items_by_type drift).
        id_tot_b: Dict[int, int] = {}
        for meta in union_b.values():
            id_tot_b[meta["type_id"]] = id_tot_b.get(meta["type_id"], 0) + meta["qty"]
        id_tot_a: Dict[int, int] = {}
        for meta in union_a.values():
            id_tot_a[meta["type_id"]] = id_tot_a.get(meta["type_id"], 0) + meta["qty"]
        if id_tot_b != id_tot_a:
            item_ids_conserved = False
            errors.append(
                "Union items_by_id totals changed during Trade 1: before=%r after=%r"
                % (id_tot_b, id_tot_a)
            )

        # 5) Optional #1188 & OnTradeComplete notification checks
        if require_initiate_bound_id:
            if partner_initiate_bound_id is None or isinstance(partner_initiate_bound_id, bool) or int(partner_initiate_bound_id) < 0:
                errors.append(
                    "Missing #1188 OnTradeInitiate bound session on partner (got %r)"
                    % (partner_initiate_bound_id,)
                )
        if require_complete_notifications:
            if not primary_completed_notif:
                errors.append("Primary did not receive OnTradeComplete notification for Trade 1")
            if not partner_completed_notif:
                errors.append("Partner did not receive OnTradeComplete notification for Trade 1")

        return {
            "ok": bool(
                base.get("ok")
                and transfer_ok
                and item_ids_conserved
                and not errors
            ),
            "isk_conserved": bool(base.get("isk_conserved")),
            "items_conserved": bool(base.get("items_conserved")),
            "item_ids_conserved": item_ids_conserved,
            "expected_transfer_verified": transfer_ok,
            "new_split_item_ids": new_ids,
            "overlap_item_ids": post_overlap,
            "conservation": base,
            "errors": errors,
        }
    except (ValueError, TypeError, AttributeError) as exc:
        return {
            "ok": False,
            "isk_conserved": False,
            "items_conserved": False,
            "item_ids_conserved": False,
            "expected_transfer_verified": False,
            "errors": errors + [str(exc)],
        }


def verify_trade_disconnect_rollback(
    party_a_before: Dict[str, Any],
    party_a_after: Dict[str, Any],
    party_b_before: Dict[str, Any],
    party_b_after: Dict[str, Any],
    *,
    trade_id: int = 0,
    station_id: Optional[int] = None,
    staged_item_id: Optional[int] = None,
    staged_by: str = "primary",
    tolerance_isk: float = 0.01,
    survivor_received_cancel_notif: Optional[bool] = None,
    require_cancel_notif: bool = True,
    stale_trade_rejected: Optional[bool] = None,
    require_stale_trade_rejected: bool = True,
    lock_free_verified: Optional[bool] = None,
    require_lock_free: bool = False,
    raw_items_after_a: Optional[Sequence[Any]] = None,
    raw_items_after_b: Optional[Sequence[Any]] = None,
) -> Dict[str, Any]:
    """Strict Probe 10 Trade-2 disconnect rollback oracle.

    Verifies:
      - Exact zero ISK delta for BOTH parties (`a_after == a_before`, `b_after == b_before`).
      - Exact per-party `items_by_type` and `items_by_id` identity (zero item duplication,
        zero item loss, zero accidental ownership flip).
      - Zero stuck escrow: staged item remains intact at `station_id` under the staging
        owner with exact pre-Trade-2 quantity; no raw item left in `locationID == trade_id`
        or negative escrow container; stale Trade 2 handle rejected fail-closed; survivor
        received `OnTradeCancel`; optional follow-up trade lock-free check passed.
    """
    errors: List[str] = []
    try:
        tol = _coerce_non_negative_float(tolerance_isk, "tolerance_isk")
        base = pd.verify_two_party_conservation(
            party_a_before,
            party_a_after,
            party_b_before,
            party_b_after,
            stated_fees_isk=0.0,
            tolerance_isk=tol,
            expected_a_isk_delta=0.0,
            expected_b_isk_delta=0.0,
        )
        errors.extend(base.get("errors") or [])
        isk_restored = bool(base.get("isk_conserved"))

        a_types_b = _normalize_type_qty_map(party_a_before.get("items_by_type"))
        a_types_a = _normalize_type_qty_map(party_a_after.get("items_by_type"))
        b_types_b = _normalize_type_qty_map(party_b_before.get("items_by_type"))
        b_types_a = _normalize_type_qty_map(party_b_after.get("items_by_type"))

        items_restored = True
        if a_types_a != a_types_b:
            items_restored = False
            errors.append(
                "Primary items_by_type changed after Trade 2 disconnect rollback: before=%r after=%r"
                % (a_types_b, a_types_a)
            )
        if b_types_a != b_types_b:
            items_restored = False
            errors.append(
                "Partner items_by_type changed after Trade 2 disconnect rollback: before=%r after=%r"
                % (b_types_b, b_types_a)
            )

        a_ids_b = _normalize_items_by_id(party_a_before.get("items_by_id"))
        a_ids_a = _normalize_items_by_id(party_a_after.get("items_by_id"))
        b_ids_b = _normalize_items_by_id(party_b_before.get("items_by_id"))
        b_ids_a = _normalize_items_by_id(party_b_after.get("items_by_id"))

        zero_duplication = True
        overlap = sorted(set(a_ids_a.keys()) & set(b_ids_a.keys()))
        if overlap:
            zero_duplication = False
            items_restored = False
            if not any("Duplicate itemID" in e for e in errors):
                errors.append("Duplicate itemID(s) owned by both parties after disconnect rollback: %r" % (overlap,))
        if a_ids_a != a_ids_b:
            items_restored = False
            extra_a = sorted(set(a_ids_a.keys()) - set(a_ids_b.keys()))
            if extra_a:
                zero_duplication = False
            errors.append(
                "Primary items_by_id diverged after Trade 2 disconnect rollback: before=%r after=%r"
                % (a_ids_b, a_ids_a)
            )
        if b_ids_a != b_ids_b:
            items_restored = False
            extra_b = sorted(set(b_ids_a.keys()) - set(b_ids_b.keys()))
            if extra_b:
                zero_duplication = False
            errors.append(
                "Partner items_by_id diverged after Trade 2 disconnect rollback: before=%r after=%r"
                % (b_ids_b, b_ids_a)
            )

        zero_stuck_escrow = True
        st_id = pd._coerce_int(station_id, "station_id") if station_id is not None else 0
        if st_id > 0:
            if pd._coerce_int(party_a_after.get("location_id", 0), "a.location_id") != st_id:
                zero_stuck_escrow = False
                errors.append(
                    "Primary post-rollback snapshot location_id=%r != station_id=%d"
                    % (party_a_after.get("location_id"), st_id)
                )
            if pd._coerce_int(party_b_after.get("location_id", 0), "b.location_id") != st_id:
                zero_stuck_escrow = False
                errors.append(
                    "Partner post-rollback snapshot location_id=%r != station_id=%d"
                    % (party_b_after.get("location_id"), st_id)
                )

        if staged_item_id is not None:
            siid = _coerce_positive_int(staged_item_id, "staged_item_id")
            owner_b = a_ids_b if staged_by == "primary" else b_ids_b
            owner_a = a_ids_a if staged_by == "primary" else b_ids_a
            other_a = b_ids_a if staged_by == "primary" else a_ids_a
            if siid not in owner_a:
                zero_stuck_escrow = False
                errors.append(
                    "Staged itemID=%d missing from %s station hangar after disconnect rollback (possible stuck escrow)"
                    % (siid, staged_by)
                )
            elif siid in owner_b and owner_a[siid] != owner_b[siid]:
                zero_stuck_escrow = False
                errors.append(
                    "Staged itemID=%d quantity/metadata altered after disconnect rollback: before=%r after=%r"
                    % (siid, owner_b[siid], owner_a[siid])
                )
            if siid in other_a:
                zero_duplication = False
                zero_stuck_escrow = False
                errors.append(
                    "Staged itemID=%d leaked to counterparty after disconnect rollback" % siid
                )

        tid_i = pd._coerce_int(trade_id, "trade_id")
        for label, raw_rows in (("primary", raw_items_after_a), ("partner", raw_items_after_b)):
            for row in raw_rows or ():
                loc = pd.extract_int_id(row, ("locationID",), default=0)
                if (tid_i > 0 and loc == tid_i) or loc < 0:
                    zero_stuck_escrow = False
                    errors.append(
                        "Stuck escrow item in %s inventory: itemID=%d at locationID=%d"
                        % (label, pd.extract_int_id(row, ("itemID",), default=0), loc)
                    )

        if require_cancel_notif and not survivor_received_cancel_notif:
            errors.append("Survivor did not receive OnTradeCancel notification after partner mid-trade disconnect")
        if require_stale_trade_rejected and not stale_trade_rejected:
            zero_stuck_escrow = False
            errors.append("Stale Trade 2 handle was NOT rejected after partner disconnect (trade still open)")
        if require_lock_free and not lock_free_verified:
            zero_stuck_escrow = False
            errors.append("Post-rollback trade lock-free health check failed")

        return {
            "ok": bool(
                base.get("ok")
                and isk_restored
                and items_restored
                and zero_duplication
                and zero_stuck_escrow
                and not errors
            ),
            "isk_restored": isk_restored,
            "items_restored": items_restored,
            "zero_duplication": zero_duplication,
            "zero_stuck_escrow": zero_stuck_escrow,
            "cancel_notification_received": survivor_received_cancel_notif,
            "stale_trade_rejected": stale_trade_rejected,
            "lock_free_verified": lock_free_verified,
            "conservation": base,
            "errors": errors,
        }
    except (ValueError, TypeError, AttributeError) as exc:
        return {
            "ok": False,
            "isk_restored": False,
            "items_restored": False,
            "zero_duplication": False,
            "zero_stuck_escrow": False,
            "errors": errors + [str(exc)],
        }


# ---------------------------------------------------------------------------
# Probe 11 Helpers & Oracles: Fleet Hierarchy, Broadcast, Active Warps (#1175)
# ---------------------------------------------------------------------------


def _lookup_fleet_member(members: Any, char_id: int) -> Optional[Dict[str, Any]]:
    if isinstance(members, dict):
        entry = members.get(char_id)
        if entry is None:
            entry = members.get(str(char_id))
        if isinstance(entry, dict):
            return entry
    elif isinstance(members, (list, tuple)):
        for row in members:
            cid = pd.extract_int_id(row, ("charID", "characterID"), default=0)
            if cid == char_id and isinstance(row, dict):
                return row
    return None


def verify_fleet_hierarchy(
    primary_fleet_state: Dict[str, Any],
    partner_fleet_state: Dict[str, Any],
    *,
    expected_fleet_id: int,
    primary_char_id: int,
    partner_char_id: int,
    expected_wing_id: int,
    expected_squad_id: int,
    expected_partner_role: int = FLEET_ROLE_SQUAD_COMMANDER,
) -> Dict[str, Any]:
    """Verifies fleet membership, created Wing/Squad IDs, and partner Squad Commander role."""
    errors: List[str] = []
    fid_exp = _coerce_positive_int(expected_fleet_id, "expected_fleet_id")
    p_cid = _coerce_positive_int(primary_char_id, "primary_char_id")
    b_cid = _coerce_positive_int(partner_char_id, "partner_char_id")
    wid_exp = _coerce_positive_int(expected_wing_id, "expected_wing_id")
    sid_exp = _coerce_positive_int(expected_squad_id, "expected_squad_id")
    role_exp = _coerce_positive_int(expected_partner_role, "expected_partner_role")

    primary_member: Optional[Dict[str, Any]] = None
    partner_member: Optional[Dict[str, Any]] = None

    for label, state in (("primary", primary_fleet_state), ("partner", partner_fleet_state)):
        if not isinstance(state, dict) or not state.get("ok"):
            errors.append("%s fleet_get_state failed: %r" % (label, state))
            continue
        got_fid = pd.extract_int_id(state.get("fleet_id"), default=0)
        if got_fid != fid_exp:
            errors.append("%s fleet_id=%r != expected %d" % (label, got_fid, fid_exp))
        members = state.get("members")
        if not members:
            members = pd.get_field(state.get("server_reply"), "members", None)
        pm = _lookup_fleet_member(members, p_cid)
        bm = _lookup_fleet_member(members, b_cid)
        if pm is None:
            errors.append("%s fleet state missing primary char_id=%d" % (label, p_cid))
        else:
            primary_member = pm
            p_role = pd.extract_int_id(pm, ("role",), default=0)
            if p_role != FLEET_ROLE_COMMANDER:
                errors.append(
                    "%s fleet state shows primary char_id=%d role=%r != FleetCommander(%d)"
                    % (label, p_cid, p_role, FLEET_ROLE_COMMANDER)
                )
        if bm is None:
            errors.append("%s fleet state missing partner char_id=%d" % (label, b_cid))
        else:
            partner_member = bm
            b_role = pd.extract_int_id(bm, ("role",), default=0)
            b_wid = pd.extract_int_id(bm, ("wingID",), default=0)
            b_sid = pd.extract_int_id(bm, ("squadID",), default=0)
            if b_role != role_exp:
                errors.append(
                    "%s fleet state shows partner char_id=%d role=%r != expected %d (Squad Commander)"
                    % (label, b_cid, b_role, role_exp)
                )
            if b_wid != wid_exp:
                errors.append(
                    "%s fleet state shows partner wingID=%r != expected %d"
                    % (label, b_wid, wid_exp)
                )
            if b_sid != sid_exp:
                errors.append(
                    "%s fleet state shows partner squadID=%r != expected %d"
                    % (label, b_sid, sid_exp)
                )

    return {
        "ok": not errors,
        "fleet_id": fid_exp,
        "wing_id": wid_exp,
        "squad_id": sid_exp,
        "expected_partner_role": role_exp,
        "primary_member": pd.to_json_safe(primary_member),
        "partner_member": pd.to_json_safe(partner_member),
        "errors": errors,
    }


def extract_fleet_broadcasts(
    events: Sequence[Tuple[str, Tuple[Any, ...]]],
) -> List[Dict[str, Any]]:
    """Parses `OnFleetBroadcast(name, scope, charID, solarSystemID, itemID, typeID)` events."""
    out: List[Dict[str, Any]] = []
    for ev_name, ev_args in events or ():
        if ev_name != "OnFleetBroadcast":
            continue
        args = list(ev_args) if isinstance(ev_args, (list, tuple)) else [ev_args]
        out.append(
            {
                "name": str(args[0]) if len(args) > 0 and args[0] is not None else "",
                "scope": int(args[1]) if len(args) > 1 and pd.is_numeric(args[1]) else None,
                "char_id": int(args[2]) if len(args) > 2 and pd.is_numeric(args[2]) else None,
                "solar_system_id": int(args[3]) if len(args) > 3 and pd.is_numeric(args[3]) else None,
                "item_id": int(args[4]) if len(args) > 4 and pd.is_numeric(args[4]) else None,
                "type_id": int(args[5]) if len(args) > 5 and pd.is_numeric(args[5]) else None,
            }
        )
    return out


def verify_align_to_broadcast(
    send_reply: Any,
    partner_events: Sequence[Tuple[str, Tuple[Any, ...]]],
    *,
    sender_char_id: int,
    partner_char_id: int,
    solar_system_id: int,
    expected_item_id: int,
    expected_type_id: Optional[int] = None,
    expected_name: str = DEFAULT_ALIGN_BROADCAST_NAME,
) -> Dict[str, Any]:
    """Verifies `SendBroadcast('AlignTo', ...)` reply and partner's `OnFleetBroadcast` delivery."""
    errors: List[str] = []
    exp_name = str(expected_name or DEFAULT_ALIGN_BROADCAST_NAME).strip()
    sender_id = _coerce_positive_int(sender_char_id, "sender_char_id")
    partner_id = _coerce_positive_int(partner_char_id, "partner_char_id")
    sys_id = _coerce_positive_int(solar_system_id, "solar_system_id")
    item_id = _coerce_positive_int(expected_item_id, "expected_item_id")
    type_id = _coerce_positive_int(expected_type_id, "expected_type_id") if expected_type_id is not None else None

    rep_name = pd.get_field(send_reply, "broadcast", None) or pd.get_field(send_reply, "broadcastType", None)
    if rep_name is not None and str(rep_name) != exp_name:
        errors.append("SendBroadcast reply broadcast=%r != expected %r" % (rep_name, exp_name))
    rec_raw = pd.get_field(send_reply, "recipientIDs", None)
    recipient_ids: List[int] = []
    if isinstance(rec_raw, (list, tuple)):
        recipient_ids = [int(x) for x in rec_raw if pd.is_numeric(x)]
        if partner_id not in recipient_ids:
            errors.append(
                "SendBroadcast recipientIDs %r did not include partner char_id=%d"
                % (recipient_ids, partner_id)
            )

    broadcasts = extract_fleet_broadcasts(partner_events)
    matched: Optional[Dict[str, Any]] = None
    for bc in broadcasts:
        if (
            bc["name"] == exp_name
            and bc["char_id"] == sender_id
            and bc["solar_system_id"] == sys_id
            and bc["item_id"] == item_id
            and (type_id is None or bc["type_id"] in (None, type_id))
        ):
            matched = bc
            break
    if matched is None:
        errors.append(
            "Partner did not receive matching OnFleetBroadcast(name=%r, char_id=%d, solar_system_id=%d, item_id=%d); observed=%r"
            % (exp_name, sender_id, sys_id, item_id, broadcasts)
        )

    return {
        "ok": not errors,
        "expected_name": exp_name,
        "recipient_ids": recipient_ids,
        "matched_broadcast": matched,
        "observed_broadcasts": broadcasts,
        "errors": errors,
    }


def extract_destiny_entries(
    events: Sequence[Tuple[str, Tuple[Any, ...]]],
) -> List[Any]:
    """Extracts raw `[tick, (action_name, action_args)]` entries from `DoDestinyUpdate` events."""
    entries: List[Any] = []
    for ev_name, ev_args in events or ():
        if ev_name != "DoDestinyUpdate":
            continue
        args = ev_args if isinstance(ev_args, (list, tuple)) else (ev_args,)
        for arg in args:
            if isinstance(arg, list):
                for item in arg:
                    if isinstance(item, (list, tuple)) and len(item) >= 2:
                        entries.append(item)
            elif isinstance(arg, tuple) and len(arg) >= 2 and isinstance(arg[1], (list, tuple)):
                entries.append(arg)
    return entries


def extract_destiny_actions(
    events: Sequence[Tuple[str, Tuple[Any, ...]]],
) -> List[Dict[str, Any]]:
    """Normalizes `DoDestinyUpdate` entries into `{tick, action, args, raw_entry}` dicts."""
    actions: List[Dict[str, Any]] = []
    for entry in extract_destiny_entries(events):
        tick = entry[0]
        body = entry[1]
        if not isinstance(body, (list, tuple)) or len(body) < 2:
            continue
        action_name = str(body[0])
        action_args = body[1]
        actions.append(
            {
                "tick": tick,
                "action": action_name,
                "args": action_args,
                "raw_entry": entry,
            }
        )
    return actions


def destiny_events_contain_ball(
    events: Sequence[Tuple[str, Tuple[Any, ...]]],
    target_ball_id: int,
) -> bool:
    """Returns True iff any `DoDestinyUpdate` entry references `target_ball_id`."""
    for entry in extract_destiny_entries(events):
        if pd.destiny_update_contains_ball(entry, target_ball_id):
            return True
    return False


def destiny_events_co_locate_balls(
    events: Sequence[Tuple[str, Tuple[Any, ...]]],
    required_ball_ids: Sequence[int],
) -> bool:
    """Returns True iff a single `SetState` entry (or single `DoDestinyUpdate` batch) contains ALL `required_ball_ids`.

    Prevents false positives where one ball was observed earlier on the undock
    grid and another ball appeared later on a different grid.
    """
    req_ids = [int(b) for b in required_ball_ids if int(b) > 0]
    if not req_ids:
        return True
    for ev_name, ev_args in events or ():
        if ev_name != "DoDestinyUpdate":
            continue
        batch_entries = extract_destiny_entries([(ev_name, ev_args)])
        if all(
            any(pd.destiny_update_contains_ball(entry, bid) for entry in batch_entries)
            for bid in req_ids
        ):
            return True
    return False


def extract_on_warp_finished_ship_ids(
    events: Sequence[Tuple[str, Tuple[Any, ...]]],
) -> Set[int]:
    """Extracts ship `item_id`s from `OnWarpFinished(item_id, type_id)` notifications."""
    out: Set[int] = set()
    for ev_name, ev_args in events or ():
        if ev_name != "OnWarpFinished":
            continue
        args = list(ev_args) if isinstance(ev_args, (list, tuple)) else [ev_args]
        if args and pd.is_numeric(args[0]):
            out.add(int(args[0]))
    return out


def _extract_set_state_kv(action_args: Any) -> Any:
    if isinstance(action_args, (list, tuple)) and len(action_args) > 0:
        return action_args[0]
    return action_args


def _extract_ball_state_from_set_state(
    kv: Any, ship_id: int
) -> Tuple[Optional[int], Optional[Tuple[float, float, float]]]:
    """Extracts optional `(mode, position)` for `ship_id` from a `SetState` KeyVal/dict."""
    mode: Optional[int] = None
    pos: Optional[Tuple[float, float, float]] = None

    ball_modes = pd.get_field(kv, "ballModes", None)
    if isinstance(ball_modes, dict):
        raw_mode = ball_modes.get(ship_id)
        if raw_mode is None:
            raw_mode = ball_modes.get(str(ship_id))
        if pd.is_numeric(raw_mode):
            mode = int(raw_mode)

    ball_positions = pd.get_field(kv, "ballPositions", None)
    if isinstance(ball_positions, dict):
        raw_pos = ball_positions.get(ship_id)
        if raw_pos is None:
            raw_pos = ball_positions.get(str(ship_id))
        pos = _extract_vec3(raw_pos)

    balls = pd.get_field(kv, "balls", None)
    if isinstance(balls, dict):
        b_meta = balls.get(ship_id)
        if b_meta is None:
            b_meta = balls.get(str(ship_id))
        if isinstance(b_meta, dict):
            if mode is None and pd.is_numeric(b_meta.get("mode")):
                mode = int(b_meta["mode"])
            if pos is None:
                pos = _extract_vec3(b_meta.get("position") or b_meta.get("pos"))

    slims = pd.get_field(kv, "slims", None) or []
    for slim in slims:
        if pd._slim_item_id(slim) == ship_id:
            if mode is None:
                smode = pd.get_field(slim, "mode", None)
                if pd.is_numeric(smode):
                    mode = int(smode)
            if pos is None:
                pos = _extract_vec3(pd.get_field(slim, "position", None) or pd.get_field(slim, "pos", None))
            break

    return mode, pos


def inspect_mid_warp_destiny_events(
    events: Sequence[Tuple[str, Tuple[Any, ...]]],
    *,
    ship_id: int,
    warp_destination_id: int,
    destination_pos: Optional[Tuple[float, float, float]] = None,
    landing_distance_max_m: float = DEFAULT_LANDING_DISTANCE_MAX_M,
) -> Dict[str, Any]:
    """Checks mid-warp `UpdateStateRequest` notifications for #1175 force-stop regressions.

    On EvoMu (`crates/eve-server/src/services/space_destiny.rs:1002-1046`):
      - When `ship_id` IS tracked in `active_warps` / `PlayerOrFleetWarp`, a mid-warp
        `UpdateStateRequest` returns `None` without calling `force_stop_warp` or pushing
        a deep-space `SetState`.
      - When #1175 regresses (`ship_id` omitted from `active_warps`), `UpdateStateRequest`
        calls `force_stop_warp(ship_id)` and pushes a `SetState` (or `Stop`) without
        `OnWarpFinished` and without the ship having reached `warp_destination_id`.
    """
    sid = _coerce_positive_int(ship_id, "ship_id")
    dest_id = _coerce_positive_int(warp_destination_id, "warp_destination_id")
    max_dist = _coerce_non_negative_float(landing_distance_max_m, "landing_distance_max_m")

    warp_finished_ids = extract_on_warp_finished_ship_ids(events)
    actions = extract_destiny_actions(events)
    errors: List[str] = []
    force_stopped = False
    saw_stop_action = False
    saw_premature_set_state = False

    for act in actions:
        name = act["action"]
        a_args = act["args"]
        entry = act["raw_entry"]

        if name == "Stop":
            stop_ball = a_args[0] if isinstance(a_args, (list, tuple)) and a_args else a_args
            if pd.is_numeric(stop_ball) and int(stop_ball) == sid:
                saw_stop_action = True
                if sid not in warp_finished_ids:
                    force_stopped = True
                    errors.append(
                        "Mid-warp force-stop detected (#1175): received Destiny Stop(%d) without OnWarpFinished"
                        % sid
                    )

        elif name == "SetState":
            kv = _extract_set_state_kv(a_args)
            ego = pd.get_field(kv, "ego", None)
            if pd.is_numeric(ego) and int(ego) != sid:
                continue
            dest_on_grid = pd.destiny_update_contains_ball(entry, dest_id)
            mode, pos = _extract_ball_state_from_set_state(kv, sid)
            # Mode 3 is EVE DSTBALL_WARP; mode 2 is DSTBALL_STOP.
            if pos is not None and destination_pos is not None and mode == 2:
                dist_m = _distance_3d(pos, destination_pos)
                if dist_m > max_dist:
                    force_stopped = True
                    saw_premature_set_state = True
                    errors.append(
                        "Mid-warp force-stop detected (#1175): ship %d stopped in deep space %.1f m from destination (max %.1f m)"
                        % (sid, dist_m, max_dist)
                    )
                    continue
            if sid not in warp_finished_ids and not dest_on_grid and mode != 3:
                force_stopped = True
                saw_premature_set_state = True
                errors.append(
                    "Mid-warp force-stop detected (#1175): UpdateStateRequest pushed premature SetState for ship %d without OnWarpFinished or destination %d on grid (mode=%r)"
                    % (sid, dest_id, mode)
                )

    return {
        "ok": not force_stopped and not errors,
        "ship_id": sid,
        "force_stopped": force_stopped,
        "saw_stop_action": saw_stop_action,
        "saw_premature_set_state": saw_premature_set_state,
        "warp_finished_observed": sid in warp_finished_ids,
        "destiny_action_count": len(actions),
        "errors": errors,
    }


def _extract_landing_positions_from_reply(
    fleet_warp_reply: Any,
) -> Tuple[Optional[Tuple[float, float, float]], Dict[int, Tuple[float, float, float]]]:
    dx = pd.get_field(fleet_warp_reply, "destinationX", None)
    dy = pd.get_field(fleet_warp_reply, "destinationY", None)
    dz = pd.get_field(fleet_warp_reply, "destinationZ", None)
    dest_pos: Optional[Tuple[float, float, float]] = None
    if pd.is_numeric(dx) and pd.is_numeric(dy) and pd.is_numeric(dz):
        dest_pos = (float(dx), float(dy), float(dz))

    landings: Dict[int, Tuple[float, float, float]] = {}
    raw_lp = pd.get_field(fleet_warp_reply, "landingPositions", None)
    if isinstance(raw_lp, (list, tuple)):
        for row in raw_lp:
            if (
                isinstance(row, (list, tuple))
                and len(row) >= 4
                and pd.is_numeric(row[0])
                and pd.is_numeric(row[1])
                and pd.is_numeric(row[2])
                and pd.is_numeric(row[3])
            ):
                landings[int(row[0])] = (float(row[1]), float(row[2]), float(row[3]))
    return dest_pos, landings


def _extract_latest_ship_position(
    events: Sequence[Tuple[str, Tuple[Any, ...]]],
    ship_id: int,
) -> Optional[Tuple[float, float, float]]:
    latest: Optional[Tuple[float, float, float]] = None
    for act in extract_destiny_actions(events):
        if act["action"] != "SetState":
            continue
        kv = _extract_set_state_kv(act["args"])
        _, pos = _extract_ball_state_from_set_state(kv, ship_id)
        if pos is not None:
            latest = pos
    return latest


def verify_fleet_warp_and_arrival(
    fleet_warp_reply: Any,
    primary_mid_warp_events: Sequence[Tuple[str, Tuple[Any, ...]]],
    partner_mid_warp_events: Sequence[Tuple[str, Tuple[Any, ...]]],
    primary_arrival_events: Sequence[Tuple[str, Tuple[Any, ...]]],
    partner_arrival_events: Sequence[Tuple[str, Tuple[Any, ...]]],
    *,
    fleet_id: int,
    primary_char_id: int,
    partner_char_id: int,
    primary_ship_id: int,
    partner_ship_id: int,
    warp_destination_id: int,
    landing_distance_max_m: float = DEFAULT_LANDING_DISTANCE_MAX_M,
    fleet_warp_spread_max_m: float = DEFAULT_FLEET_WARP_SPREAD_MAX_M,
    require_on_warp_finished: bool = False,
) -> Dict[str, Any]:
    """Full Probe 11 FleetWarp + #1175 `ctx.active_warps` + co-arrival oracle."""
    errors: List[str] = []
    fid = _coerce_positive_int(fleet_id, "fleet_id")
    p_cid = _coerce_positive_int(primary_char_id, "primary_char_id")
    b_cid = _coerce_positive_int(partner_char_id, "partner_char_id")
    p_sid = _coerce_positive_int(primary_ship_id, "primary_ship_id")
    b_sid = _coerce_positive_int(partner_ship_id, "partner_ship_id")
    dest_id = _coerce_positive_int(warp_destination_id, "warp_destination_id")
    max_land = _coerce_non_negative_float(landing_distance_max_m, "landing_distance_max_m")
    max_spread = _coerce_non_negative_float(fleet_warp_spread_max_m, "fleet_warp_spread_max_m")

    status = pd.get_field(fleet_warp_reply, "status", None)
    fleet_warp_initiated = str(status or "") == "FleetWarpInitiated"
    if not fleet_warp_initiated:
        errors.append("FleetWarp reply status=%r != 'FleetWarpInitiated'" % (status,))

    rep_fid = pd.extract_int_id(fleet_warp_reply, ("fleetID",), default=0)
    if rep_fid > 0 and rep_fid != fid:
        errors.append("FleetWarp reply fleetID=%d != expected %d" % (rep_fid, fid))

    raw_warped = pd.get_field(fleet_warp_reply, "warpedMemberIDs", None)
    warped_ids: List[int] = []
    if isinstance(raw_warped, (list, tuple)):
        warped_ids = [int(x) for x in raw_warped if pd.is_numeric(x)]
        if p_cid not in warped_ids:
            errors.append("FleetWarp warpedMemberIDs %r missing primary char_id=%d" % (warped_ids, p_cid))
        if b_cid not in warped_ids:
            errors.append("FleetWarp warpedMemberIDs %r missing partner char_id=%d" % (warped_ids, b_cid))
    else:
        errors.append("FleetWarp reply missing warpedMemberIDs list: %r" % (pd.to_json_safe(fleet_warp_reply),))

    warp_count = pd.get_field(fleet_warp_reply, "warpCount", None)
    if warp_count is not None and (not pd.is_numeric(warp_count) or int(warp_count) < 2):
        errors.append("FleetWarp warpCount=%r < 2" % (warp_count,))

    raw_skipped = pd.get_field(fleet_warp_reply, "skippedOptOutMemberIDs", None)
    if isinstance(raw_skipped, (list, tuple)):
        skipped_ids = [int(x) for x in raw_skipped if pd.is_numeric(x)]
        for cid_chk in (p_cid, b_cid):
            if cid_chk in skipped_ids:
                errors.append("FleetWarp unexpectedly skipped char_id=%d as opt-out" % cid_chk)

    dest_pos, planned_landings = _extract_landing_positions_from_reply(fleet_warp_reply)

    primary_mid = inspect_mid_warp_destiny_events(
        primary_mid_warp_events,
        ship_id=p_sid,
        warp_destination_id=dest_id,
        destination_pos=dest_pos,
        landing_distance_max_m=max_land,
    )
    partner_mid = inspect_mid_warp_destiny_events(
        partner_mid_warp_events,
        ship_id=b_sid,
        warp_destination_id=dest_id,
        destination_pos=dest_pos,
        landing_distance_max_m=max_land,
    )
    if not primary_mid["ok"]:
        errors.extend("primary: %s" % e for e in primary_mid["errors"])
    if not partner_mid["ok"]:
        errors.extend("partner: %s" % e for e in partner_mid["errors"])

    # Post-warp arrival checks
    p_all_post = list(primary_mid_warp_events) + list(primary_arrival_events)
    b_all_post = list(partner_mid_warp_events) + list(partner_arrival_events)
    p_wf = p_sid in extract_on_warp_finished_ship_ids(p_all_post)
    b_wf = b_sid in extract_on_warp_finished_ship_ids(b_all_post)

    if require_on_warp_finished:
        if not p_wf:
            errors.append("Primary ship %d did not receive OnWarpFinished" % p_sid)
        if not b_wf:
            errors.append("Partner ship %d did not receive OnWarpFinished" % b_sid)

    p_saw_dest = destiny_events_contain_ball(primary_arrival_events, dest_id)
    b_saw_dest = destiny_events_contain_ball(partner_arrival_events, dest_id)
    p_saw_partner = destiny_events_contain_ball(primary_arrival_events, b_sid)
    b_saw_primary = destiny_events_contain_ball(partner_arrival_events, p_sid)
    p_co_located = destiny_events_co_locate_balls(primary_arrival_events, (dest_id, b_sid))
    b_co_located = destiny_events_co_locate_balls(partner_arrival_events, (dest_id, p_sid))

    if not p_saw_dest:
        errors.append("Primary post-warp DoDestinyUpdate missing destination gate %d" % dest_id)
    if not b_saw_dest:
        errors.append("Partner post-warp DoDestinyUpdate missing destination gate %d" % dest_id)
    if not p_saw_partner:
        errors.append("Primary post-warp DoDestinyUpdate missing partner ship %d at destination" % b_sid)
    if not b_saw_primary:
        errors.append("Partner post-warp DoDestinyUpdate missing primary ship %d at destination" % p_sid)
    if p_saw_dest and p_saw_partner and not p_co_located:
        errors.append(
            "Primary never observed destination %d and partner ship %d in the same DoDestinyUpdate grid snapshot"
            % (dest_id, b_sid)
        )
    if b_saw_dest and b_saw_primary and not b_co_located:
        errors.append(
            "Partner never observed destination %d and primary ship %d in the same DoDestinyUpdate grid snapshot"
            % (dest_id, p_sid)
        )

    # Coordinate checks (prefer actual post-warp SetState positions; fall back to planned landings only when absent)
    p_pos = _extract_latest_ship_position(primary_arrival_events, p_sid) or planned_landings.get(p_cid)
    b_pos = _extract_latest_ship_position(partner_arrival_events, b_sid) or planned_landings.get(b_cid)
    distances_m: Dict[str, float] = {}
    if dest_pos is not None and p_pos is not None:
        d_p = _distance_3d(p_pos, dest_pos)
        distances_m["primary_to_dest_m"] = round(d_p, 2)
        if d_p > max_land:
            errors.append(
                "Primary landed %.1f m from destination (max %.1f m)" % (d_p, max_land)
            )
    if dest_pos is not None and b_pos is not None:
        d_b = _distance_3d(b_pos, dest_pos)
        distances_m["partner_to_dest_m"] = round(d_b, 2)
        if d_b > max_land:
            errors.append(
                "Partner landed %.1f m from destination (max %.1f m)" % (d_b, max_land)
            )
    if p_pos is not None and b_pos is not None:
        spread = _distance_3d(p_pos, b_pos)
        distances_m["inter_ship_spread_m"] = round(spread, 2)
        if spread > max_spread:
            errors.append(
                "Fleet arrival spread %.1f m exceeds max %.1f m (ships did not arrive together)"
                % (spread, max_spread)
            )

    primary_arrived = bool(p_saw_dest and primary_mid["ok"] and (p_wf or not require_on_warp_finished))
    partner_arrived = bool(b_saw_dest and partner_mid["ok"] and (b_wf or not require_on_warp_finished))
    arrived_together = bool(
        primary_arrived and partner_arrived and p_co_located and b_co_located
    )

    return {
        "ok": bool(fleet_warp_initiated and arrived_together and not errors),
        "fleet_warp_initiated": fleet_warp_initiated,
        "warped_member_ids": warped_ids,
        "primary_mid_warp": primary_mid,
        "partner_mid_warp": partner_mid,
        "primary_on_warp_finished": p_wf,
        "partner_on_warp_finished": b_wf,
        "primary_saw_dest": p_saw_dest,
        "partner_saw_dest": b_saw_dest,
        "primary_saw_partner_at_dest": p_saw_partner,
        "partner_saw_primary_at_dest": b_saw_primary,
        "primary_arrived": primary_arrived,
        "partner_arrived": partner_arrived,
        "arrived_together": arrived_together,
        "distances_m": distances_m,
        "errors": errors,
    }


# ---------------------------------------------------------------------------
# Shared Driver Helpers (Built Directly on `partner_driver.PartnerDriver`)
# ---------------------------------------------------------------------------


def create_player_driver(
    config: pd.PartnerConfig,
    *,
    logger: Any = None,
    bridge_installer: Optional[Callable[..., Any]] = None,
    sleep_fn: Optional[Callable[[float], None]] = None,
) -> pd.PartnerDriver:
    """Instantiates a `PartnerDriver` without duplicating MachoNet/login boilerplate."""
    return pd.PartnerDriver(
        config=config,
        logger=logger,
        bridge_installer=bridge_installer,
        sleep_fn=sleep_fn,
    )


def wait_for_trade_initiate_bound_id(
    driver: pd.PartnerDriver,
    from_char_id: int,
    cursor: int,
    timeout: float = 3.0,
) -> Tuple[Optional[int], Optional[Tuple[str, Tuple[Any, ...]]]]:
    """Waits for `OnTradeInitiate` from `from_char_id` and returns `(bound_id, event)`."""
    ev = driver._wait_for_notifications(
        cursor,
        ("OnTradeInitiate",),
        timeout=timeout,
        predicate=lambda _n, args: (
            len(args) >= 2 and pd.is_numeric(args[0]) and int(args[0]) == from_char_id
        ),
    )
    if ev is None:
        return None, None
    ev_args = ev[1]
    bid = pd.extract_bound_id(ev_args[1]) if len(ev_args) >= 2 else None
    return bid, ev


def wait_for_trade_event(
    driver: pd.PartnerDriver,
    event_name: str,
    trade_id: int,
    cursor: int,
    timeout: float = 3.0,
) -> Optional[Tuple[str, Tuple[Any, ...]]]:
    """Waits for `OnTradeComplete` or `OnTradeCancel` matching `trade_id`."""
    return driver._wait_for_notifications(
        cursor,
        (event_name,),
        timeout=timeout,
        predicate=lambda _n, args: (
            len(args) >= 1 and pd.is_numeric(args[0]) and int(args[0]) == trade_id
        ),
    )


def send_fleet_broadcast(
    driver: pd.PartnerDriver,
    broadcast_name: str = DEFAULT_ALIGN_BROADCAST_NAME,
    scope: int = 0,
    item_id: Optional[int] = None,
    type_id: Optional[int] = None,
) -> Dict[str, Any]:
    """Invokes `fleetMgr.SendBroadcast` on a ready `PartnerDriver` session."""
    cursor = driver._mark_cursor()
    bname = str(broadcast_name or "").strip()
    if not bname:
        return driver._fail("fleet_send_broadcast", cursor, "broadcast_name must not be empty")
    try:
        sc = pd._coerce_int(scope, "scope")
        iid = _coerce_positive_int(item_id, "item_id") if item_id is not None else None
        tid = _coerce_positive_int(type_id, "type_id") if type_id is not None else None
        sm = driver._require_ready_sm()
        rep = sm.RemoteSvc("fleetMgr").SendBroadcast(bname, sc, iid, tid)
        rec_raw = pd.get_field(rep, "recipientIDs", None)
        recipient_ids = (
            [int(x) for x in rec_raw if pd.is_numeric(x)]
            if isinstance(rec_raw, (list, tuple))
            else []
        )
        return driver._ok(
            "fleet_send_broadcast",
            cursor,
            server_reply=rep,
            broadcast_name=bname,
            scope=sc,
            item_id=iid,
            type_id=tid,
            recipient_ids=recipient_ids,
        )
    except Exception as exc:
        return driver._fail("fleet_send_broadcast", cursor, exc)


def _poll_destiny_for_required_balls(
    driver: pd.PartnerDriver,
    beyonce_bound: Any,
    cursor: int,
    required_ball_ids: Sequence[int],
    timeout: float = 3.0,
) -> Tuple[bool, Set[int], List[Tuple[str, Tuple[Any, ...]]]]:
    """Polls `UpdateStateRequest()` until all `required_ball_ids` co-locate in a `DoDestinyUpdate` batch."""
    req_ids = [int(b) for b in required_ball_ids if int(b) > 0]
    wait_s = _coerce_non_negative_float(timeout, "timeout")
    deadline = time.time() + wait_s
    seen: Set[int] = set()
    events: List[Tuple[str, Tuple[Any, ...]]] = []
    while True:
        poll_cur = driver._mark_cursor()
        try:
            beyonce_bound.UpdateStateRequest()
        except Exception:
            pass
        events = driver._raw_events_since(cursor)
        poll_events = driver._raw_events_since(poll_cur)
        for bid in req_ids:
            if destiny_events_contain_ball(events, bid):
                seen.add(bid)
        if destiny_events_co_locate_balls(poll_events, req_ids) or destiny_events_co_locate_balls(events, req_ids):
            return True, set(req_ids), events
        rem = deadline - time.time()
        if rem <= 0:
            return False, seen, events
        driver._sleep(min(max(driver.config.poll_interval, 0.05), max(0.01, rem)))


def _record_step(
    steps: List[Dict[str, Any]],
    step_id: str,
    ok: bool,
    detail: Optional[Dict[str, Any]] = None,
    error: Optional[str] = None,
) -> Dict[str, Any]:
    rec: Dict[str, Any] = {
        "step_id": step_id,
        "ok": bool(ok),
        "timestamp_utc": utc_now_iso(),
    }
    if error:
        rec["error"] = str(error)
    if detail:
        rec["detail"] = pd.to_json_safe(detail)
    steps.append(rec)
    return rec


def _finish_probe_report(
    probe_id: str,
    probe_number: int,
    started_at: float,
    steps: List[Dict[str, Any]],
    oracles: Dict[str, Any],
    error: Optional[str] = None,
    extra: Optional[Dict[str, Any]] = None,
) -> Dict[str, Any]:
    all_steps_ok = bool(steps) and all(bool(s.get("ok")) for s in steps)
    all_oracles_ok = bool(oracles) and all(
        isinstance(v, dict) and bool(v.get("ok")) for v in oracles.values()
    )
    overall_ok = bool(error is None and all_steps_ok and all_oracles_ok)
    report: Dict[str, Any] = {
        "schema_version": 1,
        "issue": 1241,
        "probe_id": probe_id,
        "probe_number": probe_number,
        "ok": overall_ok,
        "verdict": "PASS" if overall_ok else "FAIL",
        "elapsed_sec": round(max(0.0, time.time() - started_at), 3),
        "timestamp_utc": utc_now_iso(),
        "error": error,
        "steps": steps,
        "oracles": pd.to_json_safe(oracles),
    }
    if extra:
        report.update(pd.to_json_safe(extra))
    return report


# ---------------------------------------------------------------------------
# Probe 10 Runner: P2P Station Trade + Mid-Trade Disconnect Rollback
# ---------------------------------------------------------------------------


def run_probe_10_trade_and_disconnect_rollback(
    primary: pd.PartnerDriver,
    partner: pd.PartnerDriver,
    *,
    spec: Optional[Dict[str, Any]] = None,
    station_id: Optional[int] = None,
    trade1_item_id: Optional[int] = None,
    trade1_item_type_id: Optional[int] = None,
    trade1_item_qty: Optional[int] = None,
    trade1_primary_offer_isk: Optional[float] = None,
    trade1_partner_offer_isk: Optional[float] = None,
    trade2_item_id: Optional[int] = None,
    trade2_item_type_id: Optional[int] = None,
    trade2_item_qty: Optional[int] = None,
    trade2_offer_isk: Optional[float] = None,
    tolerance_isk: Optional[float] = None,
    event_wait_timeout: Optional[float] = None,
    verify_post_rollback_trade_lock: Optional[bool] = None,
) -> Dict[str, Any]:
    """Executes Probe 10 end-to-end across two `PartnerDriver` sessions.

    Fails closed on any RPC failure, missing `#1188` `OnTradeInitiate` bound
    session, missing `OnTradeComplete`/`OnTradeCancel`, ISK/item/itemID
    non-conservation, item duplication, or stuck escrow.
    """
    started = time.time()
    loaded_spec = validate_probe_spec(spec) if spec is not None else load_probe_spec(PROBE_10_ID)
    params = loaded_spec["parameters"]
    start_state = loaded_spec["starting_state"]

    st_id = _coerce_positive_int(
        station_id if station_id is not None else start_state["station_id"],
        "station_id",
    )
    t1_type_id = _coerce_positive_int(
        trade1_item_type_id if trade1_item_type_id is not None else params["trade1_primary_item_type_id"],
        "trade1_item_type_id",
    )
    t1_qty = _coerce_positive_int(
        trade1_item_qty if trade1_item_qty is not None else params["trade1_primary_item_qty"],
        "trade1_item_qty",
    )
    t1_p_isk = _coerce_non_negative_float(
        trade1_primary_offer_isk if trade1_primary_offer_isk is not None else params["trade1_primary_offer_isk"],
        "trade1_primary_offer_isk",
    )
    t1_b_isk = _coerce_non_negative_float(
        trade1_partner_offer_isk if trade1_partner_offer_isk is not None else params["trade1_partner_offer_isk"],
        "trade1_partner_offer_isk",
    )
    t2_type_id = _coerce_positive_int(
        trade2_item_type_id if trade2_item_type_id is not None else params["trade2_staged_item_type_id"],
        "trade2_item_type_id",
    )
    t2_qty = _coerce_positive_int(
        trade2_item_qty if trade2_item_qty is not None else params["trade2_staged_item_qty"],
        "trade2_item_qty",
    )
    t2_isk = _coerce_non_negative_float(
        trade2_offer_isk if trade2_offer_isk is not None else params["trade2_staged_offer_isk"],
        "trade2_offer_isk",
    )
    tol_isk = _coerce_non_negative_float(
        tolerance_isk if tolerance_isk is not None else params.get("tolerance_isk", 0.01),
        "tolerance_isk",
    )
    ev_timeout = _coerce_non_negative_float(
        event_wait_timeout if event_wait_timeout is not None else params.get("event_wait_timeout_sec", 3.0),
        "event_wait_timeout",
    )
    check_lock_free = (
        bool(verify_post_rollback_trade_lock)
        if verify_post_rollback_trade_lock is not None
        else bool(params.get("verify_post_rollback_trade_lock", True))
    )

    steps: List[Dict[str, Any]] = []
    oracles: Dict[str, Any] = {}
    snapshots: Dict[str, Any] = {}

    def _fail(step_id: str, msg: str, detail: Optional[Dict[str, Any]] = None) -> Dict[str, Any]:
        _record_step(steps, step_id, False, detail=detail, error=msg)
        return _finish_probe_report(
            PROBE_10_ID,
            10,
            started,
            steps,
            oracles,
            error=msg,
            extra={"station_id": st_id, "snapshots": snapshots},
        )

    # Step 1: Connect both sessions, verify docked in same station, capture t0
    r_p = primary.ensure_ready()
    if not r_p.get("ok"):
        return _fail("connect_and_snapshot_t0", "Primary ensure_ready failed: %s" % r_p.get("error"), r_p)
    r_b = partner.ensure_ready()
    if not r_b.get("ok"):
        return _fail("connect_and_snapshot_t0", "Partner ensure_ready failed: %s" % r_b.get("error"), r_b)
    if primary.char_id == partner.char_id:
        return _fail(
            "connect_and_snapshot_t0",
            "Primary and partner resolved to the same character_id=%d" % primary.char_id,
        )

    p_state = primary.get_state(station_id=st_id)
    b_state = partner.get_state(station_id=st_id)
    if not p_state.get("ok") or not b_state.get("ok"):
        return _fail(
            "connect_and_snapshot_t0",
            "Failed to query initial state (primary_ok=%r, partner_ok=%r)"
            % (p_state.get("ok"), b_state.get("ok")),
            {"primary": p_state, "partner": b_state},
        )
    p_loc = (p_state.get("state") or {}).get("location") or {}
    b_loc = (b_state.get("state") or {}).get("location") or {}
    p_cur_st = p_loc.get("station_id") or p_loc.get("structure_id")
    b_cur_st = b_loc.get("station_id") or b_loc.get("structure_id")
    if p_cur_st != st_id or b_cur_st != st_id:
        return _fail(
            "connect_and_snapshot_t0",
            "Both players must be docked at station_id=%d (primary=%r, partner=%r)"
            % (st_id, p_cur_st, b_cur_st),
        )

    try:
        a_t0 = pd.capture_party_inventory_and_wallet(primary.sm, station_id=st_id)
        b_t0 = pd.capture_party_inventory_and_wallet(partner.sm, station_id=st_id)
    except Exception as exc:
        return _fail("connect_and_snapshot_t0", "Failed to capture t0 snapshots: %s" % exc)
    snapshots["t0"] = {"primary": a_t0, "partner": b_t0}

    if pd.isk_to_cents(a_t0["isk"]) < pd.isk_to_cents(t1_p_isk):
        return _fail(
            "connect_and_snapshot_t0",
            "Primary ISK %.2f < required trade1_primary_offer_isk %.2f" % (a_t0["isk"], t1_p_isk),
        )
    if pd.isk_to_cents(b_t0["isk"]) < pd.isk_to_cents(t1_b_isk):
        return _fail(
            "connect_and_snapshot_t0",
            "Partner ISK %.2f < required trade1_partner_offer_isk %.2f" % (b_t0["isk"], t1_b_isk),
        )

    try:
        if trade1_item_id is not None:
            t1_iid = _coerce_positive_int(trade1_item_id, "trade1_item_id")
            a_ids0 = _normalize_items_by_id(a_t0.get("items_by_id"))
            if t1_iid not in a_ids0 or a_ids0[t1_iid]["qty"] < t1_qty:
                raise ValueError("Explicit trade1_item_id=%d unavailable with qty>=%d" % (t1_iid, t1_qty))
            t1_stack = {
                "item_id": t1_iid,
                "type_id": a_ids0[t1_iid]["type_id"],
                "available_qty": a_ids0[t1_iid]["qty"],
                "trade_qty": t1_qty,
            }
        else:
            t1_stack = select_trade_stack(a_t0, preferred_type_id=t1_type_id, required_qty=t1_qty)
    except ValueError as exc:
        return _fail("connect_and_snapshot_t0", str(exc))

    _record_step(
        steps,
        "connect_and_snapshot_t0",
        True,
        {
            "primary_char_id": primary.char_id,
            "partner_char_id": partner.char_id,
            "station_id": st_id,
            "trade1_stack": t1_stack,
            "t0_primary_isk": a_t0["isk"],
            "t0_partner_isk": b_t0["isk"],
        },
    )

    # Step 2: Trade 1 Initiate + verify #1188 OnTradeInitiate bound session on partner
    partner_init1_cur = partner._mark_cursor()
    init1 = primary.trade_initiate(partner.char_id, station_id=st_id)
    if not init1.get("ok"):
        return _fail("trade1_initiate", "Trade 1 InitiateTrade failed: %s" % init1.get("error"), init1)
    trade1_id = pd.extract_int_id(init1.get("trade_id"), default=0)
    primary_bound1_id = init1.get("bound_id")
    if trade1_id <= 0:
        return _fail("trade1_initiate", "Trade 1 returned invalid trade_id=%r" % (trade1_id,), init1)

    partner_bound1_id, init1_ev = wait_for_trade_initiate_bound_id(
        partner, primary.char_id, partner_init1_cur, timeout=ev_timeout
    )
    if init1_ev is None or partner_bound1_id is None:
        return _fail(
            "trade1_initiate",
            "Partner did not receive #1188 OnTradeInitiate with valid bound trade session",
            {"trade1_id": trade1_id, "partner_bound_id": partner_bound1_id},
        )
    _record_step(
        steps,
        "trade1_initiate",
        True,
        {
            "trade1_id": trade1_id,
            "primary_bound_id": primary_bound1_id,
            "partner_bound_id": partner_bound1_id,
        },
    )

    # Step 3: Primary offers stack + ISK
    add1 = primary.trade_add_item(
        trade_id=trade1_id,
        item_id=t1_stack["item_id"],
        qty=t1_stack["trade_qty"],
        bound_id=primary_bound1_id,
    )
    if not add1.get("ok"):
        return _fail(
            "trade1_primary_offer_stack_and_isk",
            "Primary Trade 1 AddItem failed: %s" % add1.get("error"),
            add1,
        )
    mon1_p = primary.trade_offer_money(
        trade_id=trade1_id,
        amount_isk=t1_p_isk,
        bound_id=primary_bound1_id,
    )
    if not mon1_p.get("ok"):
        return _fail(
            "trade1_primary_offer_stack_and_isk",
            "Primary Trade 1 OfferMoney failed: %s" % mon1_p.get("error"),
            mon1_p,
        )
    _record_step(
        steps,
        "trade1_primary_offer_stack_and_isk",
        True,
        {
            "item_id": t1_stack["item_id"],
            "type_id": t1_stack["type_id"],
            "qty": t1_stack["trade_qty"],
            "offer_isk": t1_p_isk,
        },
    )

    # Step 4: Partner offers ISK via bound session
    mon1_b = partner.trade_offer_money(
        trade_id=trade1_id,
        amount_isk=t1_b_isk,
        bound_id=partner_bound1_id,
    )
    if not mon1_b.get("ok"):
        return _fail(
            "trade1_partner_offer_isk",
            "Partner Trade 1 OfferMoney failed: %s" % mon1_b.get("error"),
            mon1_b,
        )
    _record_step(steps, "trade1_partner_offer_isk", True, {"offer_isk": t1_b_isk})

    # Step 5: Both Accept (`MakeOffer`)
    p_comp_cur = primary._mark_cursor()
    b_comp_cur = partner._mark_cursor()
    acc1_p = primary.trade_accept(
        trade_id=trade1_id,
        manifest=True,
        bound_id=primary_bound1_id,
        station_id=st_id,
        expect_complete=False,
        wait_timeout=ev_timeout,
    )
    if not acc1_p.get("ok"):
        return _fail("trade1_both_accept", "Primary Trade 1 MakeOffer failed: %s" % acc1_p.get("error"), acc1_p)
    if acc1_p.get("completed"):
        return _fail(
            "trade1_both_accept",
            "Trade 1 prematurely completed after only primary accepted",
            acc1_p,
        )

    acc1_b = partner.trade_accept(
        trade_id=trade1_id,
        manifest=True,
        bound_id=partner_bound1_id,
        station_id=st_id,
        expect_complete=True,
        wait_timeout=ev_timeout,
    )
    if not acc1_b.get("ok") or not acc1_b.get("completed"):
        return _fail(
            "trade1_both_accept",
            "Partner Trade 1 MakeOffer did not complete trade: %s" % acc1_b.get("error"),
            acc1_b,
        )

    p_comp_ev = wait_for_trade_event(primary, "OnTradeComplete", trade1_id, p_comp_cur, timeout=ev_timeout)
    b_comp_ev = wait_for_trade_event(partner, "OnTradeComplete", trade1_id, b_comp_cur, timeout=ev_timeout)
    if p_comp_ev is None or b_comp_ev is None:
        return _fail(
            "trade1_both_accept",
            "Missing OnTradeComplete notification (primary=%r, partner=%r)"
            % (p_comp_ev is not None, b_comp_ev is not None),
        )
    _record_step(
        steps,
        "trade1_both_accept",
        True,
        {
            "trade1_id": trade1_id,
            "completed": True,
            "primary_received_on_trade_complete": True,
            "partner_received_on_trade_complete": True,
        },
    )

    # Step 6: Capture t1 and run Trade 1 Conservation Oracle
    try:
        a_t1 = pd.capture_party_inventory_and_wallet(primary.sm, station_id=st_id)
        b_t1 = pd.capture_party_inventory_and_wallet(partner.sm, station_id=st_id)
    except Exception as exc:
        return _fail("trade1_verify_conservation", "Failed to capture t1 snapshots: %s" % exc)
    snapshots["t1"] = {"primary": a_t1, "partner": b_t1}

    trade1_oracle = verify_trade_completion_conservation(
        a_t0,
        a_t1,
        b_t0,
        b_t1,
        primary_offer_isk=t1_p_isk,
        partner_offer_isk=t1_b_isk,
        expected_a_to_b_by_type={t1_stack["type_id"]: t1_stack["trade_qty"]},
        tolerance_isk=tol_isk,
        partner_initiate_bound_id=partner_bound1_id,
        require_initiate_bound_id=True,
        primary_completed_notif=(p_comp_ev is not None),
        partner_completed_notif=(b_comp_ev is not None),
        require_complete_notifications=True,
    )
    oracles["trade1_conservation"] = trade1_oracle
    if not trade1_oracle["ok"]:
        return _fail(
            "trade1_verify_conservation",
            "; ".join(trade1_oracle.get("errors") or ["Trade 1 conservation oracle failed"]),
            trade1_oracle,
        )
    _record_step(steps, "trade1_verify_conservation", True, trade1_oracle)

    # Step 7: Trade 2 Initiate + stage item (+ optional ISK)
    try:
        if trade2_item_id is not None:
            t2_iid = _coerce_positive_int(trade2_item_id, "trade2_item_id")
            a_ids1 = _normalize_items_by_id(a_t1.get("items_by_id"))
            if t2_iid not in a_ids1 or a_ids1[t2_iid]["qty"] < t2_qty:
                raise ValueError("Explicit trade2_item_id=%d unavailable with qty>=%d" % (t2_iid, t2_qty))
            t2_stack = {
                "item_id": t2_iid,
                "type_id": a_ids1[t2_iid]["type_id"],
                "available_qty": a_ids1[t2_iid]["qty"],
                "trade_qty": t2_qty,
            }
        else:
            t2_stack = select_trade_stack(a_t1, preferred_type_id=t2_type_id, required_qty=t2_qty)
    except ValueError as exc:
        return _fail("trade2_initiate_and_stage", str(exc))

    partner_init2_cur = partner._mark_cursor()
    init2 = primary.trade_initiate(partner.char_id, station_id=st_id)
    if not init2.get("ok"):
        return _fail("trade2_initiate_and_stage", "Trade 2 InitiateTrade failed: %s" % init2.get("error"), init2)
    trade2_id = pd.extract_int_id(init2.get("trade_id"), default=0)
    primary_bound2_id = init2.get("bound_id")
    if trade2_id <= 0:
        return _fail("trade2_initiate_and_stage", "Trade 2 returned invalid trade_id=%r" % (trade2_id,), init2)

    partner_bound2_id, init2_ev = wait_for_trade_initiate_bound_id(
        partner, primary.char_id, partner_init2_cur, timeout=ev_timeout
    )
    if init2_ev is None or partner_bound2_id is None:
        return _fail(
            "trade2_initiate_and_stage",
            "Partner did not receive OnTradeInitiate for Trade 2",
            {"trade2_id": trade2_id, "partner_bound_id": partner_bound2_id},
        )

    add2 = primary.trade_add_item(
        trade_id=trade2_id,
        item_id=t2_stack["item_id"],
        qty=t2_stack["trade_qty"],
        bound_id=primary_bound2_id,
    )
    if not add2.get("ok"):
        return _fail(
            "trade2_initiate_and_stage",
            "Primary Trade 2 AddItem failed: %s" % add2.get("error"),
            add2,
        )
    if t2_isk > 0.0:
        mon2_p = primary.trade_offer_money(
            trade_id=trade2_id,
            amount_isk=t2_isk,
            bound_id=primary_bound2_id,
        )
        if not mon2_p.get("ok"):
            return _fail(
                "trade2_initiate_and_stage",
                "Primary Trade 2 OfferMoney failed: %s" % mon2_p.get("error"),
                mon2_p,
            )

    _record_step(
        steps,
        "trade2_initiate_and_stage",
        True,
        {
            "trade2_id": trade2_id,
            "primary_bound_id": primary_bound2_id,
            "partner_bound_id": partner_bound2_id,
            "staged_stack": t2_stack,
            "staged_offer_isk": t2_isk,
        },
    )

    # Step 8: Partner disconnects mid-trade (no accept, no abort)
    p_cancel_cur = primary._mark_cursor()
    disc = partner.trade_disconnect(trade_id=trade2_id, station_id=st_id)
    if not disc.get("ok"):
        return _fail(
            "trade2_partner_disconnect_mid_trade",
            "Partner trade_disconnect failed: %s" % disc.get("error"),
            disc,
        )
    p_cancel_ev = wait_for_trade_event(primary, "OnTradeCancel", trade2_id, p_cancel_cur, timeout=ev_timeout)
    if p_cancel_ev is None:
        return _fail(
            "trade2_partner_disconnect_mid_trade",
            "Primary did not receive OnTradeCancel(%d) after partner mid-trade disconnect" % trade2_id,
        )
    _record_step(
        steps,
        "trade2_partner_disconnect_mid_trade",
        True,
        {
            "trade2_id": trade2_id,
            "partner_disconnected": True,
            "primary_received_on_trade_cancel": True,
        },
    )

    # Step 9: Verify stale handle rejected, reconnect partner, snapshot t2, check zero escrow & lock-free
    stale_attempt = primary.trade_accept(
        trade_id=trade2_id,
        manifest=True,
        bound_id=primary_bound2_id,
        station_id=st_id,
        wait_timeout=ev_timeout,
    )
    stale_trade_rejected = not bool(stale_attempt.get("ok"))

    reconn = partner.reconnect()
    if not reconn.get("ok"):
        return _fail(
            "trade2_verify_rollback_and_zero_escrow",
            "Partner reconnect after mid-trade disconnect failed: %s" % reconn.get("error"),
            reconn,
        )

    lock_free_ok = True
    lock_free_detail: Dict[str, Any] = {}
    if check_lock_free:
        p_init3_cur = partner._mark_cursor()
        init3 = primary.trade_initiate(partner.char_id, station_id=st_id)
        if not init3.get("ok"):
            lock_free_ok = False
            lock_free_detail["initiate_error"] = init3.get("error")
        else:
            trade3_id = pd.extract_int_id(init3.get("trade_id"), default=0)
            p_b3 = init3.get("bound_id")
            b_b3, _ = wait_for_trade_initiate_bound_id(
                partner, primary.char_id, p_init3_cur, timeout=ev_timeout
            )
            b_c3_cur = partner._mark_cursor()
            abort3 = primary.trade_cancel(trade_id=trade3_id, bound_id=p_b3, station_id=st_id)
            b_c3_ev = wait_for_trade_event(partner, "OnTradeCancel", trade3_id, b_c3_cur, timeout=ev_timeout)
            lock_free_ok = bool(trade3_id > 0 and b_b3 is not None and abort3.get("ok") and b_c3_ev is not None)
            lock_free_detail = {
                "trade3_id": trade3_id,
                "partner_bound_id": b_b3,
                "abort_ok": bool(abort3.get("ok")),
                "partner_cancel_received": b_c3_ev is not None,
            }

    try:
        a_t2 = pd.capture_party_inventory_and_wallet(primary.sm, station_id=st_id)
        b_t2 = pd.capture_party_inventory_and_wallet(partner.sm, station_id=st_id)
    except Exception as exc:
        return _fail("trade2_verify_rollback_and_zero_escrow", "Failed to capture t2 snapshots: %s" % exc)
    snapshots["t2"] = {"primary": a_t2, "partner": b_t2}

    p_state_post = primary.get_state(station_id=st_id)
    b_state_post = partner.get_state(station_id=st_id)
    raw_rows_a = ((p_state_post.get("state") or {}).get("items") or {}).get("hangar_rows") or []
    raw_rows_b = ((b_state_post.get("state") or {}).get("items") or {}).get("hangar_rows") or []

    trade2_oracle = verify_trade_disconnect_rollback(
        a_t1,
        a_t2,
        b_t1,
        b_t2,
        trade_id=trade2_id,
        station_id=st_id,
        staged_item_id=t2_stack["item_id"],
        staged_by="primary",
        tolerance_isk=tol_isk,
        survivor_received_cancel_notif=(p_cancel_ev is not None),
        require_cancel_notif=True,
        stale_trade_rejected=stale_trade_rejected,
        require_stale_trade_rejected=True,
        lock_free_verified=lock_free_ok if check_lock_free else None,
        require_lock_free=check_lock_free,
        raw_items_after_a=raw_rows_a,
        raw_items_after_b=raw_rows_b,
    )
    oracles["trade2_disconnect_rollback"] = trade2_oracle
    if not trade2_oracle["ok"]:
        return _fail(
            "trade2_verify_rollback_and_zero_escrow",
            "; ".join(trade2_oracle.get("errors") or ["Trade 2 disconnect rollback oracle failed"]),
            {
                "oracle": trade2_oracle,
                "stale_attempt": stale_attempt,
                "lock_free_detail": lock_free_detail,
            },
        )
    _record_step(
        steps,
        "trade2_verify_rollback_and_zero_escrow",
        True,
        {
            "oracle": trade2_oracle,
            "stale_trade_error": stale_attempt.get("error"),
            "lock_free_detail": lock_free_detail,
        },
    )

    return _finish_probe_report(
        PROBE_10_ID,
        10,
        started,
        steps,
        oracles,
        error=None,
        extra={
            "station_id": st_id,
            "trade1_id": trade1_id,
            "trade2_id": trade2_id,
            "snapshots": snapshots,
        },
    )


# ---------------------------------------------------------------------------
# Probe 11 Runner: Fleet Hierarchy, Align-To Broadcast & Fleet Warp (#1175)
# ---------------------------------------------------------------------------


def _is_session_change_delay_error(err_text: Any) -> bool:
    low = str(err_text or "").lower()
    return "sessionchange" in low or "session change" in low


def run_probe_11_fleet_hierarchy_and_warp(
    primary: pd.PartnerDriver,
    partner: pd.PartnerDriver,
    *,
    spec: Optional[Dict[str, Any]] = None,
    solar_system_id: Optional[int] = None,
    staging_gate_id: Optional[int] = None,
    warp_destination_id: Optional[int] = None,
    warp_destination_type_id: Optional[int] = None,
    fleet_name: Optional[str] = None,
    fleet_motd: Optional[str] = None,
    wing_name: Optional[str] = None,
    squad_name: Optional[str] = None,
    broadcast_name: Optional[str] = None,
    broadcast_scope: Optional[int] = None,
    warp_min_range_m: Optional[float] = None,
    mid_warp_probes: Optional[int] = None,
    mid_warp_probe_delay_sec: Optional[float] = None,
    warp_completion_timeout_sec: Optional[float] = None,
    event_wait_timeout: Optional[float] = None,
    landing_distance_max_m: Optional[float] = None,
    fleet_warp_spread_max_m: Optional[float] = None,
    require_on_warp_finished: bool = False,
    cleanup_leave_fleet: Optional[bool] = None,
    session_change_retry_sec: float = 0.0,
    advance_staging_warp_fn: Optional[Callable[[], None]] = None,
    advance_fleet_warp_fn: Optional[Callable[[], None]] = None,
) -> Dict[str, Any]:
    """Executes Probe 11 end-to-end across two `PartnerDriver` sessions.

    Verifies fleet creation, invite/accept, wing + squad creation, promotion of
    partner to Squad Commander (role 3), undocking both to the same staging gate,
    `AlignTo` broadcast delivery, and `FleetWarp` with mid-warp `UpdateStateRequest`
    probes confirming the `#1175` `ctx.active_warps` contract (zero force-stop
    mid-tunnel and co-arrival on the destination gate grid).
    """
    started = time.time()
    loaded_spec = validate_probe_spec(spec) if spec is not None else load_probe_spec(PROBE_11_ID)
    params = loaded_spec["parameters"]
    start_state = loaded_spec["starting_state"]

    sys_id = _coerce_positive_int(
        solar_system_id if solar_system_id is not None else start_state["solar_system_id"],
        "solar_system_id",
    )
    gate_id = _coerce_positive_int(
        staging_gate_id if staging_gate_id is not None else params["staging_gate_id"],
        "staging_gate_id",
    )
    dest_id = _coerce_positive_int(
        warp_destination_id if warp_destination_id is not None else params["warp_destination_id"],
        "warp_destination_id",
    )
    dest_type_id = _coerce_positive_int(
        warp_destination_type_id if warp_destination_type_id is not None else params.get("warp_destination_type_id", DEFAULT_WARP_DEST_TYPE_ID),
        "warp_destination_type_id",
    )
    f_name = str(fleet_name if fleet_name is not None else params["fleet_name"])
    f_motd = str(fleet_motd if fleet_motd is not None else params.get("fleet_motd", ""))
    w_name = str(wing_name if wing_name is not None else params["wing_name"])
    s_name = str(squad_name if squad_name is not None else params["squad_name"])
    bc_name = str(broadcast_name if broadcast_name is not None else params["broadcast_name"])
    bc_scope = pd._coerce_int(
        broadcast_scope if broadcast_scope is not None else params.get("broadcast_scope", 0),
        "broadcast_scope",
    )
    min_rng = _coerce_non_negative_float(
        warp_min_range_m if warp_min_range_m is not None else params.get("warp_min_range_m", 0.0),
        "warp_min_range_m",
    )
    probe_count = _coerce_positive_int(
        mid_warp_probes if mid_warp_probes is not None else params.get("mid_warp_update_probes", 2),
        "mid_warp_probes",
    )
    probe_delay = _coerce_non_negative_float(
        mid_warp_probe_delay_sec if mid_warp_probe_delay_sec is not None else params.get("mid_warp_probe_delay_sec", 0.5),
        "mid_warp_probe_delay_sec",
    )
    warp_timeout = _coerce_non_negative_float(
        warp_completion_timeout_sec if warp_completion_timeout_sec is not None else params.get("warp_completion_timeout_sec", 90.0),
        "warp_completion_timeout_sec",
    )
    ev_timeout = _coerce_non_negative_float(
        event_wait_timeout if event_wait_timeout is not None else params.get("event_wait_timeout_sec", 3.0),
        "event_wait_timeout",
    )
    max_land = _coerce_non_negative_float(
        landing_distance_max_m if landing_distance_max_m is not None else params.get("landing_distance_max_m", DEFAULT_LANDING_DISTANCE_MAX_M),
        "landing_distance_max_m",
    )
    max_spread = _coerce_non_negative_float(
        fleet_warp_spread_max_m if fleet_warp_spread_max_m is not None else params.get("fleet_warp_spread_max_m", DEFAULT_FLEET_WARP_SPREAD_MAX_M),
        "fleet_warp_spread_max_m",
    )
    do_cleanup = (
        bool(cleanup_leave_fleet)
        if cleanup_leave_fleet is not None
        else bool(params.get("cleanup_leave_fleet", True))
    )

    steps: List[Dict[str, Any]] = []
    oracles: Dict[str, Any] = {}
    fleet_id = 0
    partner_joined = False
    cleanup_info: Dict[str, Any] = {}
    result_report: Optional[Dict[str, Any]] = None

    def _fail(step_id: str, msg: str, detail: Optional[Dict[str, Any]] = None) -> Dict[str, Any]:
        nonlocal result_report
        _record_step(steps, step_id, False, detail=detail, error=msg)
        result_report = _finish_probe_report(
            PROBE_11_ID,
            11,
            started,
            steps,
            oracles,
            error=msg,
            extra={
                "solar_system_id": sys_id,
                "fleet_id": fleet_id or None,
                "staging_gate_id": gate_id,
                "warp_destination_id": dest_id,
                "cleanup": cleanup_info,
            },
        )
        return result_report

    try:
        # Step 1: Connect & Form Fleet
        r_p = primary.ensure_ready()
        if not r_p.get("ok"):
            return _fail("connect_and_form_fleet", "Primary ensure_ready failed: %s" % r_p.get("error"), r_p)
        r_b = partner.ensure_ready()
        if not r_b.get("ok"):
            return _fail("connect_and_form_fleet", "Partner ensure_ready failed: %s" % r_b.get("error"), r_b)
        if primary.char_id == partner.char_id:
            return _fail(
                "connect_and_form_fleet",
                "Primary and partner resolved to the same character_id=%d" % primary.char_id,
            )

        p_state0 = primary.get_state()
        b_state0 = partner.get_state()
        if not p_state0.get("ok") or not b_state0.get("ok"):
            return _fail(
                "connect_and_form_fleet",
                "Failed to query initial character state (primary_ok=%r, partner_ok=%r)"
                % (p_state0.get("ok"), b_state0.get("ok")),
            )
        primary_ship_id = pd.extract_int_id((p_state0.get("state") or {}).get("ship"), ("ship_id",), default=0)
        partner_ship_id = pd.extract_int_id((b_state0.get("state") or {}).get("ship"), ("ship_id",), default=0)
        if primary_ship_id <= 0 or partner_ship_id <= 0:
            return _fail(
                "connect_and_form_fleet",
                "Invalid active ship IDs (primary=%r, partner=%r)" % (primary_ship_id, partner_ship_id),
            )

        fc_res = primary.fleet_create(fleet_name=f_name, motd=f_motd)
        if not fc_res.get("ok"):
            return _fail("connect_and_form_fleet", "fleetMgr.CreateFleet failed: %s" % fc_res.get("error"), fc_res)
        fleet_id = pd.extract_int_id(fc_res.get("fleet_id"), default=0)
        if fleet_id <= 0:
            return _fail("connect_and_form_fleet", "CreateFleet returned invalid fleet_id=%r" % (fleet_id,), fc_res)
        _record_step(
            steps,
            "connect_and_form_fleet",
            True,
            {
                "fleet_id": fleet_id,
                "primary_char_id": primary.char_id,
                "partner_char_id": partner.char_id,
                "primary_ship_id": primary_ship_id,
                "partner_ship_id": partner_ship_id,
            },
        )

        # Step 2: Invite & Accept Partner
        inv_cur = partner._mark_cursor()
        inv_res = primary.fleet_invite(partner.char_id, role=FLEET_ROLE_SQUAD_MEMBER)
        if not inv_res.get("ok"):
            return _fail("invite_and_accept_partner", "fleetMgr.Invite failed: %s" % inv_res.get("error"), inv_res)
        inv_ev = partner._wait_for_notifications(
            inv_cur,
            ("OnFleetInvite",),
            timeout=ev_timeout,
            predicate=lambda _n, args: (
                len(args) >= 2
                and pd.is_numeric(args[0])
                and int(args[0]) == fleet_id
                and pd.is_numeric(args[1])
                and int(args[1]) == primary.char_id
            ),
        )
        if inv_ev is None:
            return _fail(
                "invite_and_accept_partner",
                "Partner did not receive OnFleetInvite for fleet_id=%d from %d" % (fleet_id, primary.char_id),
            )
        acc_res = partner.fleet_accept_invite(fleet_id=fleet_id, wait_timeout=ev_timeout)
        if not acc_res.get("ok"):
            return _fail(
                "invite_and_accept_partner",
                "Partner fleetMgr.AcceptInvite failed: %s" % acc_res.get("error"),
                acc_res,
            )
        partner_joined = True
        _record_step(
            steps,
            "invite_and_accept_partner",
            True,
            {"fleet_id": fleet_id, "partner_joined": True},
        )

        # Step 3: Create Wing + Squad
        wing_res = primary.fleet_create_wing(name=w_name)
        if not wing_res.get("ok"):
            return _fail("create_wing_and_squad", "CreateWing failed: %s" % wing_res.get("error"), wing_res)
        wing_id = pd.extract_int_id(wing_res.get("wing_id"), default=0)
        if wing_id <= 0:
            return _fail("create_wing_and_squad", "CreateWing returned invalid wing_id=%r" % (wing_id,), wing_res)

        squad_res = primary.fleet_create_squad(wing_id=wing_id, name=s_name)
        if not squad_res.get("ok"):
            return _fail("create_wing_and_squad", "CreateSquad failed: %s" % squad_res.get("error"), squad_res)
        squad_id = pd.extract_int_id(squad_res.get("squad_id"), default=0)
        if squad_id <= 0:
            return _fail("create_wing_and_squad", "CreateSquad returned invalid squad_id=%r" % (squad_id,), squad_res)
        _record_step(
            steps,
            "create_wing_and_squad",
            True,
            {"wing_id": wing_id, "wing_name": w_name, "squad_id": squad_id, "squad_name": s_name},
        )

        # Step 4: Move partner to Squad Commander (role 3) & verify hierarchy on both sessions
        move_res = primary.fleet_move_member(
            partner.char_id, wing_id, squad_id, role=FLEET_ROLE_SQUAD_COMMANDER
        )
        if (
            not move_res.get("ok")
            and _is_session_change_delay_error(move_res.get("error"))
            and session_change_retry_sec > 0.0
        ):
            retry_deadline = time.time() + float(session_change_retry_sec)
            while not move_res.get("ok") and _is_session_change_delay_error(move_res.get("error")):
                rem = retry_deadline - time.time()
                if rem <= 0:
                    break
                primary._sleep(min(1.0, rem))
                move_res = primary.fleet_move_member(
                    partner.char_id, wing_id, squad_id, role=FLEET_ROLE_SQUAD_COMMANDER
                )
        if not move_res.get("ok"):
            return _fail(
                "promote_partner_to_squad_commander",
                "MoveMember to Squad Commander failed: %s" % move_res.get("error"),
                move_res,
            )

        p_fstate = primary.fleet_get_state()
        b_fstate = partner.fleet_get_state()
        hier_oracle = verify_fleet_hierarchy(
            p_fstate,
            b_fstate,
            expected_fleet_id=fleet_id,
            primary_char_id=primary.char_id,
            partner_char_id=partner.char_id,
            expected_wing_id=wing_id,
            expected_squad_id=squad_id,
            expected_partner_role=FLEET_ROLE_SQUAD_COMMANDER,
        )
        oracles["fleet_hierarchy"] = hier_oracle
        if not hier_oracle["ok"]:
            return _fail(
                "promote_partner_to_squad_commander",
                "; ".join(hier_oracle.get("errors") or ["Fleet hierarchy oracle failed"]),
                hier_oracle,
            )
        _record_step(steps, "promote_partner_to_squad_commander", True, hier_oracle)

        # Step 5: Undock both to same staging gate and confirm mutual grid visibility
        mv_p = primary.move_to_grid(solar_system_id=sys_id, target_item_id=gate_id, warp_range=0.0)
        if not mv_p.get("ok"):
            return _fail("undock_both_to_staging_gate", "Primary move_to_grid failed: %s" % mv_p.get("error"), mv_p)
        mv_b = partner.move_to_grid(solar_system_id=sys_id, target_item_id=gate_id, warp_range=0.0)
        if not mv_b.get("ok"):
            return _fail("undock_both_to_staging_gate", "Partner move_to_grid failed: %s" % mv_b.get("error"), mv_b)

        if advance_staging_warp_fn is not None:
            advance_staging_warp_fn()

        try:
            b_nav_p, _ = primary.sm.RemoteSvc("beyonce").MachoBindObject(sys_id, None)
            b_nav_b, _ = partner.sm.RemoteSvc("beyonce").MachoBindObject(sys_id, None)
        except Exception as exc:
            return _fail("undock_both_to_staging_gate", "Failed to bind beyonce in system %d: %s" % (sys_id, exc))

        p_grid_cur = primary._mark_cursor()
        b_grid_cur = partner._mark_cursor()
        p_stage_ok, p_stage_seen, _ = _poll_destiny_for_required_balls(
            primary, b_nav_p, p_grid_cur, (gate_id, partner_ship_id), timeout=warp_timeout
        )
        b_stage_ok, b_stage_seen, _ = _poll_destiny_for_required_balls(
            partner, b_nav_b, b_grid_cur, (gate_id, primary_ship_id), timeout=warp_timeout
        )

        p_space_st = primary.get_state()
        b_space_st = partner.get_state()
        p_docked = bool(((p_space_st.get("state") or {}).get("location") or {}).get("docked", True))
        b_docked = bool(((b_space_st.get("state") or {}).get("location") or {}).get("docked", True))
        p_cur_sys = pd.extract_int_id((p_space_st.get("state") or {}).get("location"), ("solar_system_id",), default=0)
        b_cur_sys = pd.extract_int_id((b_space_st.get("state") or {}).get("location"), ("solar_system_id",), default=0)

        stage_errors: List[str] = []
        if p_docked or b_docked:
            stage_errors.append("Expected both ships undocked (primary_docked=%r, partner_docked=%r)" % (p_docked, b_docked))
        if p_cur_sys != sys_id or b_cur_sys != sys_id:
            stage_errors.append("Ships not in expected system %d (primary=%d, partner=%d)" % (sys_id, p_cur_sys, b_cur_sys))
        if not p_stage_ok:
            stage_errors.append("Primary missing required staging balls %r (saw %r)" % ([gate_id, partner_ship_id], sorted(p_stage_seen)))
        if not b_stage_ok:
            stage_errors.append("Partner missing required staging balls %r (saw %r)" % ([gate_id, primary_ship_id], sorted(b_stage_seen)))

        staging_oracle = {
            "ok": not stage_errors,
            "staging_gate_id": gate_id,
            "primary_docked": p_docked,
            "partner_docked": b_docked,
            "primary_saw_balls": sorted(p_stage_seen),
            "partner_saw_balls": sorted(b_stage_seen),
            "errors": stage_errors,
        }
        oracles["staging_on_same_gate"] = staging_oracle
        if not staging_oracle["ok"]:
            return _fail("undock_both_to_staging_gate", "; ".join(stage_errors), staging_oracle)
        _record_step(steps, "undock_both_to_staging_gate", True, staging_oracle)

        # Step 6: Send AlignTo Broadcast & verify partner delivery
        bc_cur = partner._mark_cursor()
        bc_res = send_fleet_broadcast(
            primary,
            broadcast_name=bc_name,
            scope=bc_scope,
            item_id=dest_id,
            type_id=dest_type_id,
        )
        if not bc_res.get("ok"):
            return _fail("send_align_to_broadcast", "SendBroadcast failed: %s" % bc_res.get("error"), bc_res)
        partner._wait_for_notifications(
            bc_cur,
            ("OnFleetBroadcast",),
            timeout=ev_timeout,
            predicate=lambda _n, args: (
                len(args) >= 5
                and str(args[0]) == bc_name
                and pd.is_numeric(args[2])
                and int(args[2]) == primary.char_id
                and pd.is_numeric(args[4])
                and int(args[4]) == dest_id
            ),
        )
        bc_events = partner._raw_events_since(bc_cur)
        bc_oracle = verify_align_to_broadcast(
            bc_res.get("server_reply"),
            bc_events,
            sender_char_id=primary.char_id,
            partner_char_id=partner.char_id,
            solar_system_id=sys_id,
            expected_item_id=dest_id,
            expected_type_id=dest_type_id,
            expected_name=bc_name,
        )
        oracles["align_to_broadcast"] = bc_oracle
        if not bc_oracle["ok"]:
            return _fail(
                "send_align_to_broadcast",
                "; ".join(bc_oracle.get("errors") or ["AlignTo broadcast oracle failed"]),
                bc_oracle,
            )
        _record_step(steps, "send_align_to_broadcast", True, bc_oracle)

        # Step 7: Execute FleetWarp
        fw_res = primary.fleet_warp(destination_id=dest_id, min_range=min_rng)
        if not fw_res.get("ok"):
            return _fail("execute_fleet_warp", "fleetMgr.FleetWarp failed: %s" % fw_res.get("error"), fw_res)
        fw_reply = fw_res.get("server_reply")
        _record_step(
            steps,
            "execute_fleet_warp",
            True,
            {"destination_id": dest_id, "server_reply": fw_reply},
        )

        # Step 8: Mid-warp UpdateStateRequest probes (#1175 ctx.active_warps contract)
        p_mid_cur = primary._mark_cursor()
        b_mid_cur = partner._mark_cursor()
        dest_pos, _ = _extract_landing_positions_from_reply(fw_reply)
        for idx in range(probe_count):
            if probe_delay > 0.0:
                partner._sleep(probe_delay)
            try:
                b_nav_b.UpdateStateRequest()
                b_nav_p.UpdateStateRequest()
            except Exception as exc:
                return _fail(
                    "mid_warp_update_state_probe",
                    "Mid-warp UpdateStateRequest probe #%d raised: %s" % (idx + 1, exc),
                )
            mid_p_so_far = primary._raw_events_since(p_mid_cur)
            mid_b_so_far = partner._raw_events_since(b_mid_cur)
            chk_p = inspect_mid_warp_destiny_events(
                mid_p_so_far,
                ship_id=primary_ship_id,
                warp_destination_id=dest_id,
                destination_pos=dest_pos,
                landing_distance_max_m=max_land,
            )
            chk_b = inspect_mid_warp_destiny_events(
                mid_b_so_far,
                ship_id=partner_ship_id,
                warp_destination_id=dest_id,
                destination_pos=dest_pos,
                landing_distance_max_m=max_land,
            )
            if not chk_p["ok"] or not chk_b["ok"]:
                oracles["fleet_warp_active_warps_contract"] = {
                    "ok": False,
                    "primary_mid_warp": chk_p,
                    "partner_mid_warp": chk_b,
                    "errors": chk_p["errors"] + chk_b["errors"],
                }
                return _fail(
                    "mid_warp_update_state_probe",
                    "; ".join(chk_p["errors"] + chk_b["errors"]),
                    {"probe_index": idx + 1, "primary": chk_p, "partner": chk_b},
                )

        p_mid_events = primary._raw_events_since(p_mid_cur)
        b_mid_events = partner._raw_events_since(b_mid_cur)
        _record_step(
            steps,
            "mid_warp_update_state_probe",
            True,
            {
                "probes_executed": probe_count,
                "primary_mid_warp_events": len(p_mid_events),
                "partner_mid_warp_events": len(b_mid_events),
            },
        )

        # Step 9: Wait for warp completion and verify both arrive together at destination
        p_arr_cur = primary._mark_cursor()
        b_arr_cur = partner._mark_cursor()
        if advance_fleet_warp_fn is not None:
            advance_fleet_warp_fn()

        deadline = time.time() + warp_timeout
        p_arr_events: List[Tuple[str, Tuple[Any, ...]]] = []
        b_arr_events: List[Tuple[str, Tuple[Any, ...]]] = []
        while True:
            try:
                b_nav_p.UpdateStateRequest()
            except Exception:
                pass
            try:
                b_nav_b.UpdateStateRequest()
            except Exception:
                pass
            p_arr_events = primary._raw_events_since(p_arr_cur)
            b_arr_events = partner._raw_events_since(b_arr_cur)
            p_ready = destiny_events_co_locate_balls(p_arr_events, (dest_id, partner_ship_id))
            b_ready = destiny_events_co_locate_balls(b_arr_events, (dest_id, primary_ship_id))
            if p_ready and b_ready:
                break
            rem = deadline - time.time()
            if rem <= 0:
                break
            primary._sleep(min(max(primary.config.poll_interval, 0.1), max(0.01, rem)))

        warp_oracle = verify_fleet_warp_and_arrival(
            fw_reply,
            p_mid_events,
            b_mid_events,
            p_arr_events,
            b_arr_events,
            fleet_id=fleet_id,
            primary_char_id=primary.char_id,
            partner_char_id=partner.char_id,
            primary_ship_id=primary_ship_id,
            partner_ship_id=partner_ship_id,
            warp_destination_id=dest_id,
            landing_distance_max_m=max_land,
            fleet_warp_spread_max_m=max_spread,
            require_on_warp_finished=require_on_warp_finished,
        )
        oracles["fleet_warp_active_warps_contract"] = warp_oracle
        if not warp_oracle["ok"]:
            return _fail(
                "verify_fleet_warp_arrival_together",
                "; ".join(warp_oracle.get("errors") or ["Fleet warp arrival oracle failed"]),
                warp_oracle,
            )
        _record_step(steps, "verify_fleet_warp_arrival_together", True, warp_oracle)

        result_report = _finish_probe_report(
            PROBE_11_ID,
            11,
            started,
            steps,
            oracles,
            error=None,
            extra={
                "solar_system_id": sys_id,
                "fleet_id": fleet_id,
                "wing_id": wing_id,
                "squad_id": squad_id,
                "staging_gate_id": gate_id,
                "warp_destination_id": dest_id,
                "cleanup": cleanup_info,
            },
        )
        return result_report
    finally:
        if do_cleanup and fleet_id > 0:
            if partner_joined:
                try:
                    cleanup_info["partner_leave_ok"] = bool(partner.fleet_leave().get("ok"))
                except Exception as exc:
                    cleanup_info["partner_leave_error"] = str(exc)
            try:
                cleanup_info["primary_leave_ok"] = bool(primary.fleet_leave().get("ok"))
            except Exception as exc:
                cleanup_info["primary_leave_error"] = str(exc)
        if result_report is not None:
            result_report["cleanup"] = pd.to_json_safe(cleanup_info)


# ---------------------------------------------------------------------------
# CLI Entry Point & Machine-Readable Verdict Writer
# ---------------------------------------------------------------------------


def parse_args(argv: Optional[Sequence[str]] = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Run EvoMu 2-player Probe 10 (Station Trade + Disconnect Rollback) and Probe 11 (Fleet Hierarchy + Fleet Warp)."
    )
    parser.add_argument(
        "--probe",
        choices=("10", "11", "all", PROBE_10_ID, PROBE_11_ID),
        default="all",
        help="Which probe(s) to execute (default: all).",
    )
    parser.add_argument("--host", default="127.0.0.1", help="EvoMu bridge host (default: 127.0.0.1).")
    parser.add_argument("--bridge-port", type=int, default=26002, help="EvoMu bridge port (default: 26002).")
    parser.add_argument("--primary-user", default="demo", help="Primary account username (default: demo).")
    parser.add_argument("--primary-password", default="demo-secret", help="Primary account password.")
    parser.add_argument("--primary-char-id", type=int, default=90000001, help="Primary character ID (default: 90000001).")
    parser.add_argument("--partner-user", default="other", help="Partner account username (default: other).")
    parser.add_argument("--partner-password", default="other-secret", help="Partner account password.")
    parser.add_argument("--partner-char-id", type=int, default=90000002, help="Partner character ID (default: 90000002).")
    parser.add_argument("--station-id", type=int, default=None, help="Override trade station ID.")
    parser.add_argument("--solar-system-id", type=int, default=None, help="Override solar system ID.")
    parser.add_argument("--staging-gate-id", type=int, default=None, help="Override Probe 11 staging gate ID.")
    parser.add_argument("--warp-destination-id", type=int, default=None, help="Override Probe 11 warp destination ID.")
    parser.add_argument("--spec", default=None, help="Optional explicit JSON probe spec path (for single-probe runs).")
    parser.add_argument("--rpc-timeout", type=float, default=30.0, help="Bridge RPC timeout in seconds.")
    parser.add_argument("--event-timeout", type=float, default=3.0, help="Notification wait timeout in seconds.")
    parser.add_argument("--warp-timeout", type=float, default=90.0, help="Warp completion timeout in seconds.")
    parser.add_argument(
        "--session-change-retry-sec",
        type=float,
        default=12.0,
        help="Bounded wait/retry for live session-change timer on fleet MoveMember (default: 12.0s).",
    )
    parser.add_argument(
        "--validate-specs-only",
        action="store_true",
        help="Validate declarative Probe 10/11 JSON specs statically and exit without connecting to a server.",
    )
    parser.add_argument("--out", default=None, help="Write machine-readable JSON verdict report to this file.")
    return parser.parse_args(argv)


def _selected_probe_ids(selector: str) -> List[str]:
    if selector in ("10", PROBE_10_ID):
        return [PROBE_10_ID]
    if selector in ("11", PROBE_11_ID):
        return [PROBE_11_ID]
    return [PROBE_10_ID, PROBE_11_ID]


def _write_json_report(out_path: str, payload: Dict[str, Any]) -> None:
    target = Path(out_path)
    target.parent.mkdir(parents=True, exist_ok=True)
    tmp_path = target.with_suffix(target.suffix + ".tmp")
    tmp_path.write_text(json.dumps(payload, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    os.replace(str(tmp_path), str(target))


def main(
    argv: Optional[Sequence[str]] = None,
    *,
    bridge_installer: Optional[Callable[..., Any]] = None,
    sleep_fn: Optional[Callable[[float], None]] = None,
) -> int:
    args = parse_args(argv)
    probe_ids = _selected_probe_ids(args.probe)
    if args.spec and len(probe_ids) != 1:
        verdict = {
            "schema_version": 1,
            "issue": 1241,
            "timestamp_utc": utc_now_iso(),
            "ok": False,
            "verdict": "FAIL",
            "error": "--spec can only be used with a single --probe selection",
            "probes": {},
        }
        if args.out:
            _write_json_report(args.out, verdict)
        print(json.dumps(verdict, indent=2, sort_keys=True))
        return 1

    if args.validate_specs_only:
        spec_results: Dict[str, Any] = {}
        all_ok = True
        for pid in probe_ids:
            ref: Union[str, Path] = args.spec if args.spec else pid
            try:
                loaded = load_probe_spec(ref)
                spec_results[pid] = {
                    "ok": True,
                    "probe_number": loaded["probe_number"],
                    "steps": len(loaded["steps"]),
                    "oracles": sorted(loaded["oracles"].keys()),
                }
            except Exception as exc:
                all_ok = False
                spec_results[pid] = {"ok": False, "error": str(exc)}
        verdict = {
            "schema_version": 1,
            "issue": 1241,
            "mode": "validate_specs_only",
            "timestamp_utc": utc_now_iso(),
            "ok": all_ok,
            "verdict": "PASS" if all_ok else "FAIL",
            "probes": spec_results,
        }
        if args.out:
            _write_json_report(args.out, verdict)
        print(json.dumps(verdict, indent=2, sort_keys=True))
        return 0 if all_ok else 1

    p_cfg = pd.PartnerConfig(
        host=args.host,
        bridge_port=args.bridge_port,
        username=args.primary_user,
        password=args.primary_password,
        character_id=args.primary_char_id,
        is_gm=False,
        rpc_timeout=args.rpc_timeout,
        event_wait_timeout=args.event_timeout,
    )
    b_cfg = pd.PartnerConfig(
        host=args.host,
        bridge_port=args.bridge_port,
        username=args.partner_user,
        password=args.partner_password,
        character_id=args.partner_char_id,
        is_gm=False,
        rpc_timeout=args.rpc_timeout,
        event_wait_timeout=args.event_timeout,
    )

    primary = create_player_driver(p_cfg, bridge_installer=bridge_installer, sleep_fn=sleep_fn)
    partner = create_player_driver(b_cfg, bridge_installer=bridge_installer, sleep_fn=sleep_fn)

    probe_reports: Dict[str, Any] = {}
    try:
        for pid in probe_ids:
            loaded_spec = load_probe_spec(args.spec if args.spec else pid)
            if pid == PROBE_10_ID:
                probe_reports[pid] = run_probe_10_trade_and_disconnect_rollback(
                    primary,
                    partner,
                    spec=loaded_spec,
                    station_id=args.station_id,
                    event_wait_timeout=args.event_timeout,
                )
            elif pid == PROBE_11_ID:
                probe_reports[pid] = run_probe_11_fleet_hierarchy_and_warp(
                    primary,
                    partner,
                    spec=loaded_spec,
                    solar_system_id=args.solar_system_id,
                    staging_gate_id=args.staging_gate_id,
                    warp_destination_id=args.warp_destination_id,
                    event_wait_timeout=args.event_timeout,
                    warp_completion_timeout_sec=args.warp_timeout,
                    session_change_retry_sec=args.session_change_retry_sec,
                )
    finally:
        primary.close()
        partner.close()

    passed_count = sum(1 for r in probe_reports.values() if isinstance(r, dict) and r.get("ok"))
    total_count = len(probe_reports)
    overall_ok = total_count > 0 and passed_count == total_count
    verdict = {
        "schema_version": 1,
        "issue": 1241,
        "mode": "live_probes",
        "timestamp_utc": utc_now_iso(),
        "ok": overall_ok,
        "verdict": "PASS" if overall_ok else "FAIL",
        "summary": {
            "passed": passed_count,
            "failed": total_count - passed_count,
            "total": total_count,
        },
        "probes": probe_reports,
    }
    if args.out:
        _write_json_report(args.out, verdict)
    print(json.dumps(verdict, indent=2, sort_keys=True))
    return 0 if overall_ok else 1


if __name__ == "__main__":
    sys.exit(main())
