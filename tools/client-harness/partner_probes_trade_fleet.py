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
import struct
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
DEFAULT_STAGING_DISTANCE_MAX_M = 250_000.0
DEFAULT_FLEET_WARP_SPREAD_MAX_M = 250_000.0
DEFAULT_SESSION_CHANGE_RETRY_SEC = 15.0

# Exact Destiny wire constants (`crates/eve-destiny/src/wire.rs:12-47`).
DST_BALL_GOTO = 0
DST_BALL_FOLLOW = 1
DST_BALL_STOP = 2
DST_BALL_WARP = 3
DST_BALL_ORBIT = 4
DST_BALL_MISSILE = 5
DST_BALL_MUSHROOM = 6
DST_BALL_BOID = 7
DST_BALL_TROLL = 8
DST_BALL_MINIBALL = 9
DST_BALL_FIELD = 10
DST_BALL_RIGID = 11
DST_BALL_FORMATION = 12

BALL_FLAG_IS_FREE = 0x01
BALL_FLAG_IS_GLOBAL = 0x02
BALL_FLAG_IS_MASSIVE = 0x04
BALL_FLAG_IS_INTERACTIVE = 0x08

FORBIDDEN_PROBE_ACTIONS = frozenset(
    {
        "slash_command",
        "run_slash",
        "train_skill",
        "open_structure_cosmetics",
        "advance_server_time",
        "advance_upwell_timer",
        "complete_industry_jobs",
        "complete_skills",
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


def normalize_probe_id(probe_ref: Optional[str]) -> Optional[str]:
    """Normalizes `'10'`/`'11'` or full probe ID string into canonical probe ID."""
    if probe_ref is None:
        return None
    raw = str(probe_ref).strip()
    if raw in ("10", PROBE_10_ID):
        return PROBE_10_ID
    if raw in ("11", PROBE_11_ID):
        return PROBE_11_ID
    raise ProbeSpecValidationError("Unknown expected_probe_id: %r" % (probe_ref,))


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


def validate_probe_spec(
    spec: Dict[str, Any],
    expected_probe_id: Optional[str] = None,
    *,
    run_playtester_validator: bool = True,
) -> Dict[str, Any]:
    """Validates a Probe 10 or Probe 11 declarative JSON contract fail-closed."""
    if not isinstance(spec, dict):
        raise ProbeSpecValidationError("Probe spec must be a JSON object")
    if spec.get("schema_version") != 1:
        raise ProbeSpecValidationError("schema_version must be 1, got %r" % (spec.get("schema_version"),))
    probe_id = str(spec.get("id") or "").strip()
    if probe_id not in (PROBE_10_ID, PROBE_11_ID):
        raise ProbeSpecValidationError("Unsupported probe id: %r" % (probe_id,))
    exp_id = normalize_probe_id(expected_probe_id)
    if exp_id is not None and probe_id != exp_id:
        raise ProbeSpecValidationError(
            "Probe spec id %r does not match expected probe %r" % (probe_id, exp_id)
        )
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
            t1_oracle = oracles["trade1_conservation"]
            if t1_oracle.get("stated_fees_isk") is not None:
                t1_fees = _coerce_non_negative_float(
                    t1_oracle.get("stated_fees_isk"),
                    "oracles.trade1_conservation.stated_fees_isk",
                )
                if pd.isk_to_cents(t1_fees) != 0:
                    raise ProbeSpecValidationError(
                        "oracles.trade1_conservation.stated_fees_isk must be 0.0 for zero-sum P2P trade, got %r"
                        % (t1_fees,)
                    )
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
            _coerce_non_negative_float(params.get("staging_distance_max_m", DEFAULT_STAGING_DISTANCE_MAX_M), "staging_distance_max_m")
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
            hier_role = oracles["fleet_hierarchy"].get("partner_role_equals")
            if hier_role is not None and pd._coerce_int(hier_role, "oracles.fleet_hierarchy.partner_role_equals") != role_i:
                raise ProbeSpecValidationError(
                    "oracles.fleet_hierarchy.partner_role_equals (%r) != parameters.partner_target_role (%r)"
                    % (hier_role, role_i)
                )
            start_sys_id = _coerce_positive_int(
                start.get("solar_system_id"),
                "starting_state.solar_system_id",
            )
            stage_sys_id = oracles["staging_on_same_gate"].get("same_solar_system_id")
            if stage_sys_id is not None:
                coerced_stage_sys = _coerce_positive_int(
                    stage_sys_id,
                    "oracles.staging_on_same_gate.same_solar_system_id",
                )
                if coerced_stage_sys != start_sys_id:
                    raise ProbeSpecValidationError(
                        "oracles.staging_on_same_gate.same_solar_system_id (%r) != starting_state.solar_system_id (%r)"
                        % (coerced_stage_sys, start_sys_id)
                    )
            bc_oracle_name = oracles["align_to_broadcast"].get("broadcast_name")
            if bc_oracle_name is not None and str(bc_oracle_name).strip() != str(params.get("broadcast_name") or "").strip():
                raise ProbeSpecValidationError(
                    "oracles.align_to_broadcast.broadcast_name (%r) != parameters.broadcast_name (%r)"
                    % (bc_oracle_name, params.get("broadcast_name"))
                )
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
        if step.get("setup") or step.get("time_control"):
            raise ProbeSpecValidationError(
                "step %r declares forbidden setup/time_control bypass in non-GM probe" % (sid,)
            )
        act_obj = step.get("action")
        if not isinstance(act_obj, dict):
            raise ProbeSpecValidationError(
                "step %r action must be a playtester-compatible object with 'type'" % (sid,)
            )
        act_type = str(act_obj.get("type") or "").strip()
        if not act_type:
            raise ProbeSpecValidationError("step %r missing action.type" % (sid,))
        for act_field in ("command", "slash_cmd", "target", "text"):
            raw_val = act_obj.get(act_field)
            if isinstance(raw_val, str) and raw_val.strip().startswith("/"):
                raise ProbeSpecValidationError(
                    "step %r uses forbidden slash command in action.%s: %r" % (sid, act_field, raw_val)
                )
        if act_type.lower() in FORBIDDEN_PROBE_ACTIONS or act_type.startswith("/"):
            raise ProbeSpecValidationError(
                "step %r uses forbidden GM/time-control action %r" % (sid, act_type)
            )
        probe_op = str(step.get("probe_op") or "").strip()
        if not probe_op:
            raise ProbeSpecValidationError("step %r missing probe_op" % (sid,))
        if probe_op.lower() in FORBIDDEN_PROBE_ACTIONS or probe_op.startswith("/"):
            raise ProbeSpecValidationError(
                "step %r uses forbidden GM/time-control probe_op %r" % (sid, probe_op)
            )
        checks = step.get("checks")
        if not isinstance(checks, dict) or not checks:
            raise ProbeSpecValidationError("step %r must declare non-empty checks" % (sid,))
        probe_checks = step.get("probe_checks")
        if not isinstance(probe_checks, dict) or not probe_checks:
            raise ProbeSpecValidationError("step %r must declare non-empty probe_checks" % (sid,))

    if run_playtester_validator:
        import playtester  # noqa: E402

        try:
            playtester.validate_scenario(spec, source_name=probe_id)
        except playtester.ScenarioValidationError as exc:
            raise ProbeSpecValidationError(str(exc)) from exc

    return dict(spec)


def load_probe_spec(
    path_or_id: Union[str, os.PathLike],
    expected_probe_id: Optional[str] = None,
) -> Dict[str, Any]:
    path = resolve_probe_spec_path(path_or_id)
    try:
        raw = json.loads(path.read_text(encoding="utf-8"))
    except Exception as exc:
        raise ProbeSpecValidationError("Failed to load probe spec %s: %s" % (path, exc)) from exc
    return validate_probe_spec(raw, expected_probe_id=expected_probe_id)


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
    stated_fees_isk: float = 0.0,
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
        fees_val = _coerce_non_negative_float(stated_fees_isk, "stated_fees_isk")
        fees_cents = pd.isk_to_cents(fees_val)
        if fees_cents != 0:
            errors.append(
                "P2P station trade requires zero fees (stated_fees_isk=%.2f != 0.0) for zero-sum ISK conservation"
                % (fees_cents / 100.0)
            )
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
            if partner_initiate_bound_id is None or isinstance(partner_initiate_bound_id, bool) or int(partner_initiate_bound_id) <= 0:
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
            "isk_conserved": bool(base.get("isk_conserved") and fees_cents == 0),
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
        # Cross-check wings/squads collections when present in GetInitState().
        # Real `eve-server` returns `wings` as `Dict[wingID -> KeyVal(..., squads: Dict[squadID -> KeyVal])]`
        # and `squads` as `PyRep::Rowset` (hydrated by `evomu_bridge.py` as `LocalRowset(list)` of KeyVals).
        reply_obj = state.get("server_reply")
        wings_obj = pd.get_field(reply_obj, "wings", None)
        if isinstance(wings_obj, dict) and wings_obj:
            wing_entry = wings_obj.get(wid_exp)
            if wing_entry is None:
                wing_entry = wings_obj.get(str(wid_exp))
            if wing_entry is None:
                errors.append("%s GetInitState wings missing expected wingID=%d" % (label, wid_exp))
            else:
                nested_squads = pd.get_field(wing_entry, "squads", None)
                if isinstance(nested_squads, dict) and nested_squads:
                    nsq = nested_squads.get(sid_exp)
                    if nsq is None:
                        nsq = nested_squads.get(str(sid_exp))
                    if nsq is None:
                        errors.append(
                            "%s GetInitState wing %d nested squads missing expected squadID=%d"
                            % (label, wid_exp, sid_exp)
                        )
                    else:
                        nsq_wid = pd.extract_int_id(nsq, ("wingID",), default=0)
                        if nsq_wid > 0 and nsq_wid != wid_exp:
                            errors.append(
                                "%s GetInitState wing %d nested squad %d parent wingID=%d != expected %d"
                                % (label, wid_exp, sid_exp, nsq_wid, wid_exp)
                            )
        squads_obj = pd.get_field(reply_obj, "squads", None)
        if isinstance(squads_obj, dict) and squads_obj:
            sq_entry = squads_obj.get(sid_exp)
            if sq_entry is None:
                sq_entry = squads_obj.get(str(sid_exp))
            if sq_entry is None:
                errors.append("%s GetInitState squads missing expected squadID=%d" % (label, sid_exp))
            elif isinstance(sq_entry, dict):
                sq_wid = pd.extract_int_id(sq_entry, ("wingID",), default=0)
                if sq_wid > 0 and sq_wid != wid_exp:
                    errors.append(
                        "%s GetInitState squad %d parent wingID=%d != expected %d"
                        % (label, sid_exp, sq_wid, wid_exp)
                    )
        elif isinstance(squads_obj, (list, tuple)) and squads_obj:
            matched_sq = None
            for row in squads_obj:
                if pd.extract_int_id(row, ("squadID",), default=0) == sid_exp:
                    matched_sq = row
                    break
            if matched_sq is None:
                errors.append("%s GetInitState squads rowset missing expected squadID=%d" % (label, sid_exp))
            else:
                sq_wid = pd.extract_int_id(matched_sq, ("wingID",), default=0)
                if sq_wid > 0 and sq_wid != wid_exp:
                    errors.append(
                        "%s GetInitState squad %d parent wingID=%d != expected %d"
                        % (label, sid_exp, sq_wid, wid_exp)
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
    require_reply_recipient: bool = True,
    require_partner_notification: bool = True,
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
        if require_reply_recipient and partner_id not in recipient_ids:
            errors.append(
                "SendBroadcast recipientIDs %r did not include partner char_id=%d"
                % (recipient_ids, partner_id)
            )
    elif require_reply_recipient:
        errors.append(
            "SendBroadcast reply missing required recipientIDs list (got %r)"
            % (pd.to_json_safe(send_reply),)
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
    if require_partner_notification and matched is None:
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


def _coerce_state_bytes(raw_state: Any) -> bytes:
    """Normalizes real `SetState['state']` wire bytes (or serialized hex dict) to `bytes`."""
    if isinstance(raw_state, bytes):
        return raw_state
    if isinstance(raw_state, bytearray):
        return bytes(raw_state)
    if isinstance(raw_state, memoryview):
        return raw_state.tobytes()
    if isinstance(raw_state, dict) and isinstance(raw_state.get("__bytes_hex__"), str):
        try:
            return bytes.fromhex(raw_state["__bytes_hex__"])
        except ValueError as exc:
            raise ValueError("Invalid __bytes_hex__ in SetState state buffer: %s" % exc) from exc
    raise ValueError("SetState missing binary 'state' bytes buffer (got %s)" % type(raw_state).__name__)


def _unpack_from_checked(fmt: str, buf: bytes, offset: int) -> Tuple[Tuple[Any, ...], int]:
    size = struct.calcsize(fmt)
    if offset + size > len(buf):
        raise ValueError(
            "Unexpected EOF decoding Destiny buffer (%s requires %d bytes at offset %d, len=%d)"
            % (fmt, size, offset, len(buf))
        )
    return struct.unpack_from(fmt, buf, offset), offset + size


def decode_destiny_state_buffer(raw_state: Any) -> Tuple[int, int, Dict[int, Dict[str, Any]]]:
    """Decodes an EvoMu binary `SetState` / `AddBalls` buffer (`wire_decode.rs:40-255`).

    Returns `(packet_type, stamp, balls_by_id)` where every ball record contains
    exact decoded `id`, `mode`, `radius`, `position`, `flags`, optional Mass/Data
    sector fields, `formation_id`, and mode-specific tail fields.
    """
    buf = _coerce_state_bytes(raw_state)
    if len(buf) < 5:
        raise ValueError("Destiny buffer too short for 5-byte header: %d bytes" % len(buf))
    (packet_type, stamp), offset = _unpack_from_checked("<BI", buf, 0)
    balls: Dict[int, Dict[str, Any]] = {}

    while offset < len(buf):
        (ball_id, mode, radius, px, py, pz, flags), offset = _unpack_from_checked("<qBfdddB", buf, offset)
        is_rigid = mode == DST_BALL_RIGID

        mass = None
        cloak = None
        alliance_id = None
        corp_id = None
        harmonic = None
        if not is_rigid:
            (mass, cloak, alliance_id, corp_id, harmonic), offset = _unpack_from_checked("<dBqii", buf, offset)

        max_velocity = None
        velocity = None
        inertia = None
        speed_fraction = None
        if not is_rigid and (flags & BALL_FLAG_IS_FREE) != 0:
            (max_velocity, vx, vy, vz, inertia, speed_fraction), offset = _unpack_from_checked("<fdddff", buf, offset)
            velocity = (vx, vy, vz)

        (formation_id,), offset = _unpack_from_checked("<B", buf, offset)
        direction = None
        target_id = None
        follow_range = None
        owner_id = None
        effect_stamp = None
        warp_destination = None
        warp_speed_milli_au_s = None

        if mode == DST_BALL_GOTO:
            (dx, dy, dz), offset = _unpack_from_checked("<ddd", buf, offset)
            raw_len = math.sqrt(dx * dx + dy * dy + dz * dz)
            if (
                math.isfinite(dx)
                and math.isfinite(dy)
                and math.isfinite(dz)
                and math.isfinite(px)
                and math.isfinite(py)
                and math.isfinite(pz)
                and (max(abs(dx), abs(dy), abs(dz)) > 2.0 or raw_len > 2.0)
            ):
                rx, ry, rz = dx - px, dy - py, dz - pz
                rlen = math.sqrt(rx * rx + ry * ry + rz * rz)
                direction = (rx / rlen, ry / rlen, rz / rlen) if rlen > 0.0 else (0.0, 0.0, 0.0)
            else:
                direction = (dx, dy, dz)
        elif mode in (DST_BALL_FOLLOW, DST_BALL_ORBIT):
            (target_id, follow_range), offset = _unpack_from_checked("<qf", buf, offset)
        elif mode == DST_BALL_WARP:
            (wx, wy, wz, effect_stamp, _total_dist, _stop_dist, ws_raw), offset = _unpack_from_checked(
                "<dddiddq", buf, offset
            )
            warp_destination = (wx, wy, wz)
            warp_speed_milli_au_s = int(ws_raw) & 0xFFFFFFFF
        elif mode == DST_BALL_MISSILE:
            (target_id, follow_range, owner_id, effect_stamp, mx, my, mz), offset = _unpack_from_checked(
                "<qfqiddd", buf, offset
            )
            direction = (mx, my, mz)
        elif mode == DST_BALL_MUSHROOM:
            (follow_range, _u125, effect_stamp, owner_id), offset = _unpack_from_checked("<fdiq", buf, offset)
        elif mode == DST_BALL_TROLL:
            (effect_stamp,), offset = _unpack_from_checked("<i", buf, offset)
        elif mode == DST_BALL_FORMATION:
            (target_id, follow_range, effect_stamp), offset = _unpack_from_checked("<qfi", buf, offset)
        elif mode in (DST_BALL_STOP, DST_BALL_BOID, DST_BALL_MINIBALL, DST_BALL_FIELD, DST_BALL_RIGID):
            pass
        else:
            raise ValueError("Unknown Destiny ball mode byte %d" % mode)

        balls[int(ball_id)] = {
            "id": int(ball_id),
            "mode": int(mode),
            "radius": float(radius),
            "position": (float(px), float(py), float(pz)),
            "flags": int(flags),
            "mass": mass,
            "cloak": cloak,
            "alliance_id": alliance_id,
            "corp_id": corp_id,
            "harmonic": harmonic,
            "max_velocity": max_velocity,
            "velocity": velocity,
            "inertia": inertia,
            "speed_fraction": speed_fraction,
            "formation_id": int(formation_id),
            "direction": direction,
            "target_id": target_id,
            "follow_range": follow_range,
            "owner_id": owner_id,
            "effect_stamp": effect_stamp,
            "warp_destination": warp_destination,
            "warp_speed_milli_au_s": warp_speed_milli_au_s,
        }

    return int(packet_type), int(stamp), balls


def encode_destiny_state_buffer(
    balls: Sequence[Dict[str, Any]],
    *,
    packet_type: int = 0,
    stamp: int = 1,
) -> bytes:
    """Encodes ball specs into an EvoMu binary `SetState` / `AddBalls` buffer (`wire.rs:64-314`)."""
    chunks: List[bytes] = [struct.pack("<BI", int(packet_type) & 0xFF, int(stamp) & 0xFFFFFFFF)]
    for ball in balls:
        ball_id = pd._coerce_int(ball["id"], "ball.id")
        mode = pd._coerce_int(ball.get("mode", DST_BALL_STOP), "ball.mode")
        radius = float(ball.get("radius", 50.0))
        pos = _extract_vec3(ball.get("position"))
        if pos is None:
            raise ValueError("Ball %d missing valid 3D position" % ball_id)
        is_rigid = mode == DST_BALL_RIGID
        default_flags = (
            BALL_FLAG_IS_GLOBAL
            if mode in (DST_BALL_RIGID, DST_BALL_FIELD)
            else (BALL_FLAG_IS_FREE | BALL_FLAG_IS_MASSIVE | BALL_FLAG_IS_INTERACTIVE)
        )
        flags = int(ball.get("flags", default_flags)) & 0xFF
        chunks.append(struct.pack("<qBfdddB", ball_id, mode, radius, pos[0], pos[1], pos[2], flags))

        if not is_rigid:
            chunks.append(
                struct.pack(
                    "<dBqii",
                    float(ball.get("mass", 1_000_000.0)),
                    int(ball.get("cloak", 0)) & 0xFF,
                    int(ball.get("alliance_id", -1)),
                    int(ball.get("corp_id", 0)),
                    int(ball.get("harmonic", -1)),
                )
            )
        if not is_rigid and (flags & BALL_FLAG_IS_FREE) != 0:
            vel = _extract_vec3(ball.get("velocity")) or (0.0, 0.0, 0.0)
            chunks.append(
                struct.pack(
                    "<fdddff",
                    float(ball.get("max_velocity", 300.0)),
                    vel[0],
                    vel[1],
                    vel[2],
                    float(ball.get("inertia", 1.0)),
                    float(ball.get("speed_fraction", 0.0)),
                )
            )

        formation_id = int(ball.get("formation_id", 0xFF)) & 0xFF
        chunks.append(struct.pack("<B", formation_id))

        if mode == DST_BALL_GOTO:
            gdir = _extract_vec3(ball.get("direction")) or (1.0, 0.0, 0.0)
            chunks.append(struct.pack("<ddd", gdir[0], gdir[1], gdir[2]))
        elif mode in (DST_BALL_FOLLOW, DST_BALL_ORBIT):
            chunks.append(struct.pack("<qf", int(ball.get("target_id", 0)), float(ball.get("follow_range", 0.0))))
        elif mode == DST_BALL_WARP:
            wdest = _extract_vec3(ball.get("warp_destination")) or pos
            chunks.append(
                struct.pack(
                    "<dddiddq",
                    wdest[0],
                    wdest[1],
                    wdest[2],
                    int(ball.get("effect_stamp", stamp)),
                    float(ball.get("total_distance", _distance_3d(pos, wdest))),
                    float(ball.get("stop_distance", 0.0)),
                    int(ball.get("warp_speed_milli_au_s", 3000)),
                )
            )
        elif mode == DST_BALL_MISSILE:
            mdir = _extract_vec3(ball.get("direction")) or (0.0, 0.0, 0.0)
            chunks.append(
                struct.pack(
                    "<qfqiddd",
                    int(ball.get("target_id", 0)),
                    float(ball.get("follow_range", 0.0)),
                    int(ball.get("owner_id", 1)),
                    int(ball.get("effect_stamp", stamp)),
                    mdir[0],
                    mdir[1],
                    mdir[2],
                )
            )
        elif mode == DST_BALL_MUSHROOM:
            chunks.append(
                struct.pack(
                    "<fdiq",
                    float(ball.get("follow_range", radius)),
                    float(ball.get("duration_s", 1.0)),
                    int(ball.get("effect_stamp", stamp)),
                    int(ball.get("owner_id", 1)),
                )
            )
        elif mode == DST_BALL_TROLL:
            chunks.append(struct.pack("<i", int(ball.get("effect_stamp", stamp))))
        elif mode == DST_BALL_FORMATION:
            chunks.append(
                struct.pack(
                    "<qfi",
                    int(ball.get("target_id", 0)),
                    float(ball.get("follow_range", 0.0)),
                    int(ball.get("effect_stamp", stamp)),
                )
            )
        elif mode in (DST_BALL_STOP, DST_BALL_BOID, DST_BALL_MINIBALL, DST_BALL_FIELD, DST_BALL_RIGID):
            pass
        else:
            raise ValueError("Unsupported Destiny ball mode %d" % mode)
    return b"".join(chunks)


def decode_set_state_balls(kv: Any) -> Tuple[Optional[Dict[int, Dict[str, Any]]], Optional[str]]:
    """Decodes real binary `SetState['state']` bytes strictly (never reading invented dict keys)."""
    raw_state = pd.get_field(kv, "state", None)
    try:
        _ptype, _stamp, balls = decode_destiny_state_buffer(raw_state)
        return balls, None
    except ValueError as exc:
        return None, str(exc)


def extract_latest_set_state_balls(
    events: Sequence[Tuple[str, Tuple[Any, ...]]],
    ego_ship_id: Optional[int] = None,
) -> Tuple[Optional[Dict[int, Dict[str, Any]]], Optional[str]]:
    """Extracts the latest decoded binary `SetState['state']` ball map from `DoDestinyUpdate` events."""
    latest_balls: Optional[Dict[int, Dict[str, Any]]] = None
    last_err: Optional[str] = None
    saw_matching_set_state = False
    for act in extract_destiny_actions(events):
        if act["action"] != "SetState":
            continue
        kv = _extract_set_state_kv(act["args"])
        ego = pd.get_field(kv, "ego", None)
        if ego_ship_id is not None and pd.is_numeric(ego) and int(ego) != ego_ship_id:
            continue
        saw_matching_set_state = True
        balls, err = decode_set_state_balls(kv)
        if err is not None:
            last_err = err
        elif balls is not None:
            latest_balls = balls
            last_err = None
    if latest_balls is not None:
        return latest_balls, None
    if saw_matching_set_state and last_err is not None:
        return None, last_err
    return None, "No SetState with binary state buffer observed"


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
        calls `force_stop_warp(ship_id)` and pushes a `SetState` (with packed binary
        `state` showing `mode != DST_BALL_WARP` at deep-space coordinates far from
        `warp_destination_id`, and/or `Stop(ship_id)`) without `OnWarpFinished`.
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
            balls, decode_err = decode_set_state_balls(kv)
            if decode_err is not None or balls is None:
                if sid not in warp_finished_ids:
                    force_stopped = True
                    saw_premature_set_state = True
                    errors.append(
                        "Mid-warp force-stop detected (#1175): SetState for ship %d had undecodable binary state (%s) without OnWarpFinished"
                        % (sid, decode_err)
                    )
                continue
            ship_ball = balls.get(sid)
            if ship_ball is None:
                force_stopped = True
                saw_premature_set_state = True
                errors.append(
                    "Mid-warp SetState binary state missing ego ship %d" % sid
                )
                continue
            mode = ship_ball["mode"]
            pos = ship_ball["position"]
            if mode == DST_BALL_WARP:
                continue

            dest_ball = balls.get(dest_id)
            eff_dest_pos = dest_ball["position"] if dest_ball is not None else destination_pos
            if eff_dest_pos is not None:
                dist_m = _distance_3d(pos, eff_dest_pos)
                if dist_m > max_dist:
                    force_stopped = True
                    saw_premature_set_state = True
                    errors.append(
                        "Mid-warp force-stop detected (#1175): ship %d in non-warp mode=%d at %.1f m from destination %d (max %.1f m)"
                        % (sid, mode, dist_m, dest_id, max_dist)
                    )
                    continue
            if sid not in warp_finished_ids:
                force_stopped = True
                saw_premature_set_state = True
                errors.append(
                    "Mid-warp force-stop detected (#1175): UpdateStateRequest pushed non-warp SetState (mode=%d) for ship %d without OnWarpFinished"
                    % (mode, sid)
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


def verify_staging_on_gate(
    primary_events: Sequence[Tuple[str, Tuple[Any, ...]]],
    partner_events: Sequence[Tuple[str, Tuple[Any, ...]]],
    *,
    primary_ship_id: int,
    partner_ship_id: int,
    staging_gate_id: int,
    staging_distance_max_m: float = DEFAULT_STAGING_DISTANCE_MAX_M,
    fleet_warp_spread_max_m: float = DEFAULT_FLEET_WARP_SPREAD_MAX_M,
    require_mutual_visibility: bool = True,
) -> Dict[str, Any]:
    """Verifies BOTH ships actually warped onto `staging_gate_id` via decoded binary `SetState['state']`."""
    p_sid = _coerce_positive_int(primary_ship_id, "primary_ship_id")
    b_sid = _coerce_positive_int(partner_ship_id, "partner_ship_id")
    gate_id = _coerce_positive_int(staging_gate_id, "staging_gate_id")
    max_stage = _coerce_non_negative_float(staging_distance_max_m, "staging_distance_max_m")
    max_spread = _coerce_non_negative_float(fleet_warp_spread_max_m, "fleet_warp_spread_max_m")

    errors: List[str] = []
    p_balls, p_err = extract_latest_set_state_balls(primary_events, ego_ship_id=p_sid)
    b_balls, b_err = extract_latest_set_state_balls(partner_events, ego_ship_id=b_sid)
    if p_balls is None:
        errors.append("Primary staging SetState binary decode failed: %s" % p_err)
    if b_balls is None:
        errors.append("Partner staging SetState binary decode failed: %s" % b_err)

    distances_m: Dict[str, float] = {}
    p_pos = None
    b_pos = None
    gate_pos = None
    p_saw_partner = False
    b_saw_primary = False
    p_mode = None
    b_mode = None

    if p_balls is not None:
        p_ball = p_balls.get(p_sid)
        p_gate = p_balls.get(gate_id)
        p_saw_partner = b_sid in p_balls
        if p_ball is None:
            errors.append("Primary staging SetState missing own ship %d" % p_sid)
        else:
            p_pos = p_ball["position"]
            p_mode = p_ball["mode"]
            if p_mode == DST_BALL_WARP:
                errors.append("Primary ship %d still in DST_BALL_WARP at staging gate %d" % (p_sid, gate_id))
        if p_gate is None:
            errors.append("Primary staging SetState missing staging gate %d" % gate_id)
        else:
            gate_pos = p_gate["position"]
        if require_mutual_visibility and not p_saw_partner:
            errors.append("Primary staging SetState missing partner ship %d in same bubble" % b_sid)

    if b_balls is not None:
        b_ball = b_balls.get(b_sid)
        b_gate = b_balls.get(gate_id)
        b_saw_primary = p_sid in b_balls
        if b_ball is None:
            errors.append("Partner staging SetState missing own ship %d" % b_sid)
        else:
            b_pos = b_ball["position"]
            b_mode = b_ball["mode"]
            if b_mode == DST_BALL_WARP:
                errors.append("Partner ship %d still in DST_BALL_WARP at staging gate %d" % (b_sid, gate_id))
        if b_gate is None:
            errors.append("Partner staging SetState missing staging gate %d" % gate_id)
        elif gate_pos is None:
            gate_pos = b_gate["position"]
        if require_mutual_visibility and not b_saw_primary:
            errors.append("Partner staging SetState missing primary ship %d in same bubble" % p_sid)

    if gate_pos is not None and p_pos is not None:
        d_p = _distance_3d(p_pos, gate_pos)
        if math.isfinite(d_p):
            distances_m["primary_to_staging_gate_m"] = round(d_p, 2)
        if not (math.isfinite(d_p) and d_p <= max_stage):
            errors.append(
                "Primary ship %d is %.1f m from staging gate %d (max %.1f m — did not reach gate)"
                % (p_sid, d_p, gate_id, max_stage)
            )
    if gate_pos is not None and b_pos is not None:
        d_b = _distance_3d(b_pos, gate_pos)
        if math.isfinite(d_b):
            distances_m["partner_to_staging_gate_m"] = round(d_b, 2)
        if not (math.isfinite(d_b) and d_b <= max_stage):
            errors.append(
                "Partner ship %d is %.1f m from staging gate %d (max %.1f m — did not reach gate)"
                % (b_sid, d_b, gate_id, max_stage)
            )
    if p_pos is not None and b_pos is not None:
        spread = _distance_3d(p_pos, b_pos)
        if math.isfinite(spread):
            distances_m["staging_inter_ship_spread_m"] = round(spread, 2)
        if not (math.isfinite(spread) and spread <= max_spread):
            errors.append(
                "Staging inter-ship spread %.1f m exceeds max %.1f m" % (spread, max_spread)
            )

    return {
        "ok": not errors,
        "staging_gate_id": gate_id,
        "primary_mode": p_mode,
        "partner_mode": b_mode,
        "primary_saw_partner": p_saw_partner,
        "partner_saw_primary": b_saw_primary,
        "distances_m": distances_m,
        "errors": errors,
    }


def validate_fleet_warp_reply(
    fleet_warp_reply: Any,
    *,
    fleet_id: int,
    primary_char_id: int,
    partner_char_id: int,
    expected_status: str = "FleetWarpInitiated",
    require_both_chars_warped: bool = True,
) -> Dict[str, Any]:
    """Validates `fleetMgr.FleetWarp` reply immediately at Step 7 and in the Step 9 oracle."""
    errors: List[str] = []
    fid = _coerce_positive_int(fleet_id, "fleet_id")
    p_cid = _coerce_positive_int(primary_char_id, "primary_char_id")
    b_cid = _coerce_positive_int(partner_char_id, "partner_char_id")
    exp_status = str(expected_status or "FleetWarpInitiated")

    status = pd.get_field(fleet_warp_reply, "status", None)
    fleet_warp_initiated = str(status or "") == exp_status
    if not fleet_warp_initiated:
        errors.append("FleetWarp reply status=%r != %r" % (status, exp_status))

    rep_fid = pd.extract_int_id(fleet_warp_reply, ("fleetID",), default=0)
    if rep_fid > 0 and rep_fid != fid:
        errors.append("FleetWarp reply fleetID=%d != expected %d" % (rep_fid, fid))

    raw_warped = pd.get_field(fleet_warp_reply, "warpedMemberIDs", None)
    warped_ids: List[int] = []
    if isinstance(raw_warped, (list, tuple)):
        warped_ids = [int(x) for x in raw_warped if pd.is_numeric(x)]
        if require_both_chars_warped:
            if p_cid not in warped_ids:
                errors.append("FleetWarp warpedMemberIDs %r missing primary char_id=%d" % (warped_ids, p_cid))
            if b_cid not in warped_ids:
                errors.append("FleetWarp warpedMemberIDs %r missing partner char_id=%d" % (warped_ids, b_cid))
    elif require_both_chars_warped:
        errors.append("FleetWarp reply missing warpedMemberIDs list: %r" % (pd.to_json_safe(fleet_warp_reply),))

    warp_count = pd.get_field(fleet_warp_reply, "warpCount", None)
    if require_both_chars_warped and warp_count is not None and (not pd.is_numeric(warp_count) or int(warp_count) < 2):
        errors.append("FleetWarp warpCount=%r < 2" % (warp_count,))

    raw_skipped = pd.get_field(fleet_warp_reply, "skippedOptOutMemberIDs", None)
    if isinstance(raw_skipped, (list, tuple)):
        skipped_ids = [int(x) for x in raw_skipped if pd.is_numeric(x)]
        for cid_chk in (p_cid, b_cid):
            if cid_chk in skipped_ids:
                errors.append("FleetWarp unexpectedly skipped char_id=%d as opt-out" % cid_chk)

    return {
        "ok": not errors,
        "fleet_warp_initiated": fleet_warp_initiated,
        "warped_member_ids": warped_ids,
        "errors": errors,
    }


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
    expected_status: str = "FleetWarpInitiated",
    require_both_chars_warped: bool = True,
    require_mid_warp_no_force_stop: bool = True,
    require_arrived_together: bool = True,
    require_on_warp_finished: bool = True,
) -> Dict[str, Any]:
    """Full Probe 11 FleetWarp + #1175 `ctx.active_warps` + binary `SetState` co-arrival oracle.

    Decodes actual post-warp `(mode, position)` strictly from `SetState['state']`
    binary buffers and NEVER falls back silently to pre-warp `planned_landings`.
    """
    errors: List[str] = []
    fid = _coerce_positive_int(fleet_id, "fleet_id")
    p_cid = _coerce_positive_int(primary_char_id, "primary_char_id")
    b_cid = _coerce_positive_int(partner_char_id, "partner_char_id")
    p_sid = _coerce_positive_int(primary_ship_id, "primary_ship_id")
    b_sid = _coerce_positive_int(partner_ship_id, "partner_ship_id")
    dest_id = _coerce_positive_int(warp_destination_id, "warp_destination_id")
    max_land = _coerce_non_negative_float(landing_distance_max_m, "landing_distance_max_m")
    max_spread = _coerce_non_negative_float(fleet_warp_spread_max_m, "fleet_warp_spread_max_m")

    fw_check = validate_fleet_warp_reply(
        fleet_warp_reply,
        fleet_id=fid,
        primary_char_id=p_cid,
        partner_char_id=b_cid,
        expected_status=expected_status,
        require_both_chars_warped=require_both_chars_warped,
    )
    fleet_warp_initiated = fw_check["fleet_warp_initiated"]
    warped_ids = fw_check["warped_member_ids"]
    errors.extend(fw_check["errors"])

    reply_dest_pos, _planned_landings = _extract_landing_positions_from_reply(fleet_warp_reply)

    primary_mid = inspect_mid_warp_destiny_events(
        primary_mid_warp_events,
        ship_id=p_sid,
        warp_destination_id=dest_id,
        destination_pos=reply_dest_pos,
        landing_distance_max_m=max_land,
    )
    partner_mid = inspect_mid_warp_destiny_events(
        partner_mid_warp_events,
        ship_id=b_sid,
        warp_destination_id=dest_id,
        destination_pos=reply_dest_pos,
        landing_distance_max_m=max_land,
    )
    if require_mid_warp_no_force_stop:
        if not primary_mid["ok"]:
            errors.extend("primary: %s" % e for e in primary_mid["errors"])
        if not partner_mid["ok"]:
            errors.extend("partner: %s" % e for e in partner_mid["errors"])

    # Post-warp arrival checks from REAL binary SetState["state"] buffers
    p_all_post = list(primary_mid_warp_events) + list(primary_arrival_events)
    b_all_post = list(partner_mid_warp_events) + list(partner_arrival_events)
    p_wf = p_sid in extract_on_warp_finished_ship_ids(p_all_post)
    b_wf = b_sid in extract_on_warp_finished_ship_ids(b_all_post)

    if require_on_warp_finished:
        if not p_wf:
            errors.append("Primary ship %d did not receive OnWarpFinished" % p_sid)
        if not b_wf:
            errors.append("Partner ship %d did not receive OnWarpFinished" % b_sid)

    p_balls, p_decode_err = extract_latest_set_state_balls(p_all_post, ego_ship_id=p_sid)
    b_balls, b_decode_err = extract_latest_set_state_balls(b_all_post, ego_ship_id=b_sid)
    if p_balls is None:
        errors.append("Primary post-warp SetState binary decode failed: %s" % p_decode_err)
    if b_balls is None:
        errors.append("Partner post-warp SetState binary decode failed: %s" % b_decode_err)

    p_saw_dest = bool(p_balls is not None and dest_id in p_balls)
    b_saw_dest = bool(b_balls is not None and dest_id in b_balls)
    p_saw_partner = bool(p_balls is not None and b_sid in p_balls)
    b_saw_primary = bool(b_balls is not None and p_sid in b_balls)
    p_co_located = bool(p_balls is not None and p_sid in p_balls and b_sid in p_balls and dest_id in p_balls)
    b_co_located = bool(b_balls is not None and b_sid in b_balls and p_sid in b_balls and dest_id in b_balls)

    p_pos: Optional[Tuple[float, float, float]] = None
    b_pos: Optional[Tuple[float, float, float]] = None
    p_mode: Optional[int] = None
    b_mode: Optional[int] = None
    dest_pos: Optional[Tuple[float, float, float]] = None

    if p_balls is not None:
        p_ball = p_balls.get(p_sid)
        if p_ball is None:
            errors.append("Primary post-warp SetState binary buffer missing own ship %d" % p_sid)
        else:
            p_pos = p_ball["position"]
            p_mode = p_ball["mode"]
            if p_mode == DST_BALL_WARP:
                errors.append("Primary ship %d still in DST_BALL_WARP after arrival wait" % p_sid)
        if dest_id in p_balls:
            dest_pos = p_balls[dest_id]["position"]
        else:
            errors.append("Primary post-warp SetState binary buffer missing destination gate %d" % dest_id)
        if require_arrived_together and not p_saw_partner:
            errors.append("Primary post-warp SetState binary buffer missing partner ship %d in same bubble" % b_sid)

    if b_balls is not None:
        b_ball = b_balls.get(b_sid)
        if b_ball is None:
            errors.append("Partner post-warp SetState binary buffer missing own ship %d" % b_sid)
        else:
            b_pos = b_ball["position"]
            b_mode = b_ball["mode"]
            if b_mode == DST_BALL_WARP:
                errors.append("Partner ship %d still in DST_BALL_WARP after arrival wait" % b_sid)
        if dest_id in b_balls:
            if dest_pos is None:
                dest_pos = b_balls[dest_id]["position"]
        else:
            errors.append("Partner post-warp SetState binary buffer missing destination gate %d" % dest_id)
        if require_arrived_together and not b_saw_primary:
            errors.append("Partner post-warp SetState binary buffer missing primary ship %d in same bubble" % p_sid)

    if dest_pos is None:
        dest_pos = reply_dest_pos

    distances_m: Dict[str, float] = {}
    if dest_pos is None:
        errors.append("Unable to resolve destination %d coordinates from SetState or FleetWarp reply" % dest_id)
    if p_pos is None:
        errors.append("Missing actual post-warp position for primary ship %d from binary SetState" % p_sid)
    if b_pos is None:
        errors.append("Missing actual post-warp position for partner ship %d from binary SetState" % b_sid)

    p_within_dest = False
    b_within_dest = False
    within_spread = False
    if dest_pos is not None and p_pos is not None:
        d_p = _distance_3d(p_pos, dest_pos)
        if math.isfinite(d_p):
            distances_m["primary_to_dest_m"] = round(d_p, 2)
        p_within_dest = bool(math.isfinite(d_p) and d_p <= max_land)
        if not p_within_dest:
            errors.append(
                "Primary landed %.1f m from destination %d (max %.1f m)" % (d_p, dest_id, max_land)
            )
    if dest_pos is not None and b_pos is not None:
        d_b = _distance_3d(b_pos, dest_pos)
        if math.isfinite(d_b):
            distances_m["partner_to_dest_m"] = round(d_b, 2)
        b_within_dest = bool(math.isfinite(d_b) and d_b <= max_land)
        if not b_within_dest:
            errors.append(
                "Partner landed %.1f m from destination %d (max %.1f m)" % (d_b, dest_id, max_land)
            )
    if p_pos is not None and b_pos is not None:
        spread = _distance_3d(p_pos, b_pos)
        if math.isfinite(spread):
            distances_m["inter_ship_spread_m"] = round(spread, 2)
        within_spread = bool(math.isfinite(spread) and spread <= max_spread)
        if require_arrived_together and not within_spread:
            errors.append(
                "Fleet arrival spread %.1f m exceeds max %.1f m (ships did not arrive together)"
                % (spread, max_spread)
            )

    primary_arrived = bool(
        p_saw_dest
        and p_within_dest
        and p_mode is not None
        and p_mode != DST_BALL_WARP
        and (primary_mid["ok"] or not require_mid_warp_no_force_stop)
        and (p_wf or not require_on_warp_finished)
    )
    partner_arrived = bool(
        b_saw_dest
        and b_within_dest
        and b_mode is not None
        and b_mode != DST_BALL_WARP
        and (partner_mid["ok"] or not require_mid_warp_no_force_stop)
        and (b_wf or not require_on_warp_finished)
    )
    arrived_together = bool(
        primary_arrived and partner_arrived and p_co_located and b_co_located and within_spread
    )

    return {
        "ok": bool(
            fleet_warp_initiated
            and primary_arrived
            and partner_arrived
            and (arrived_together or not require_arrived_together)
            and not errors
        ),
        "fleet_warp_initiated": fleet_warp_initiated,
        "warped_member_ids": warped_ids,
        "primary_mid_warp": primary_mid,
        "partner_mid_warp": partner_mid,
        "primary_on_warp_finished": p_wf,
        "partner_on_warp_finished": b_wf,
        "primary_mode": p_mode,
        "partner_mode": b_mode,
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


def _poll_destiny_for_gate_arrival(
    driver: pd.PartnerDriver,
    beyonce_bound: Any,
    cursor: int,
    *,
    own_ship_id: int,
    peer_ship_id: int,
    gate_id: int,
    max_distance_m: float,
    timeout: float = 3.0,
    fallback_gate_pos: Optional[Tuple[float, float, float]] = None,
    require_mutual_visibility: bool = True,
    require_on_warp_finished: bool = False,
    prior_events: Optional[Sequence[Tuple[str, Tuple[Any, ...]]]] = None,
) -> Tuple[bool, List[Tuple[str, Tuple[Any, ...]]], Optional[str]]:
    """Polls `UpdateStateRequest()` until decoded binary `SetState['state']` proves arrival at `gate_id`."""
    wait_s = _coerce_non_negative_float(timeout, "timeout")
    deadline = time.time() + wait_s
    last_rpc_error: Optional[str] = None
    events: List[Tuple[str, Tuple[Any, ...]]] = []
    while True:
        try:
            beyonce_bound.UpdateStateRequest()
        except Exception as exc:
            last_rpc_error = "%s: %s" % (type(exc).__name__, exc)
        events = driver._raw_events_since(cursor)
        balls, _err = extract_latest_set_state_balls(events, ego_ship_id=own_ship_id)
        if balls is not None and own_ship_id in balls:
            own_ball = balls[own_ship_id]
            gate_ball = balls.get(gate_id)
            g_pos = gate_ball["position"] if gate_ball is not None else fallback_gate_pos
            peer_ok = (not require_mutual_visibility) or (
                peer_ship_id in balls and balls[peer_ship_id]["mode"] != DST_BALL_WARP
            )
            wf_ok = True
            if require_on_warp_finished:
                all_ev = list(prior_events or ()) + list(events)
                wf_ok = own_ship_id in extract_on_warp_finished_ship_ids(all_ev)
            if (
                own_ball["mode"] != DST_BALL_WARP
                and g_pos is not None
                and _distance_3d(own_ball["position"], g_pos) <= max_distance_m
                and peer_ok
                and wf_ok
            ):
                return True, events, last_rpc_error
        rem = deadline - time.time()
        if rem <= 0:
            return False, events, last_rpc_error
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
    loaded_spec = (
        validate_probe_spec(spec, expected_probe_id=PROBE_10_ID)
        if spec is not None
        else load_probe_spec(PROBE_10_ID, expected_probe_id=PROBE_10_ID)
    )
    params = loaded_spec["parameters"]
    start_state = loaded_spec["starting_state"]
    oracle_cfg = loaded_spec["oracles"]
    t1_oracle_cfg = oracle_cfg.get("trade1_conservation") or {}
    t2_oracle_cfg = oracle_cfg.get("trade2_disconnect_rollback") or {}

    t1_stated_fees = _coerce_non_negative_float(t1_oracle_cfg.get("stated_fees_isk", 0.0), "oracles.trade1_conservation.stated_fees_isk")
    t1_require_init_bound = bool(t1_oracle_cfg.get("require_on_trade_initiate_bound_session", True))
    t1_require_complete_notifs = bool(t1_oracle_cfg.get("require_on_trade_complete_both_parties", True))
    t2_require_cancel_notif = bool(t2_oracle_cfg.get("require_on_trade_cancel_for_survivor", True))
    t2_require_stale_rejected = bool(t2_oracle_cfg.get("require_stale_trade_rejected", True))
    t2_require_lock_free_oracle = bool(t2_oracle_cfg.get("require_post_rollback_lock_free", True))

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
        else bool(params.get("verify_post_rollback_trade_lock", True) or t2_require_lock_free_oracle)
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
    if t1_require_init_bound and (init1_ev is None or partner_bound1_id is None):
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
            "on_trade_initiate_received": init1_ev is not None,
        },
    )

    # Step 3: Primary offers stack + ISK
    b_offer_cur = partner._mark_cursor()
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
    reset_ev = wait_for_trade_event(partner, "OnTradeOfferReset", trade1_id, b_offer_cur, timeout=ev_timeout)
    if reset_ev is None:
        return _fail(
            "trade1_primary_offer_stack_and_isk",
            "Partner did not receive OnTradeOfferReset(%d) after primary AddItem" % trade1_id,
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
    money_ev_p = wait_for_trade_event(partner, "OnTradeMoneyOffer", trade1_id, b_offer_cur, timeout=ev_timeout)
    if money_ev_p is None:
        return _fail(
            "trade1_primary_offer_stack_and_isk",
            "Partner did not receive OnTradeMoneyOffer(%d) after primary OfferMoney" % trade1_id,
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
            "partner_received_on_trade_offer_reset": True,
            "partner_received_on_trade_money_offer": True,
        },
    )

    # Step 4: Partner offers ISK via bound session
    p_mon_cur = primary._mark_cursor()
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
    money_ev_b = wait_for_trade_event(primary, "OnTradeMoneyOffer", trade1_id, p_mon_cur, timeout=ev_timeout)
    if money_ev_b is None:
        return _fail(
            "trade1_partner_offer_isk",
            "Primary did not receive OnTradeMoneyOffer(%d) after partner OfferMoney" % trade1_id,
        )
    _record_step(
        steps,
        "trade1_partner_offer_isk",
        True,
        {"offer_isk": t1_b_isk, "primary_received_on_trade_money_offer": True},
    )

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
    if t1_require_complete_notifs and (p_comp_ev is None or b_comp_ev is None):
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
            "primary_received_on_trade_complete": p_comp_ev is not None,
            "partner_received_on_trade_complete": b_comp_ev is not None,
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
        stated_fees_isk=t1_stated_fees,
        expected_a_to_b_by_type={t1_stack["type_id"]: t1_stack["trade_qty"]},
        tolerance_isk=tol_isk,
        partner_initiate_bound_id=partner_bound1_id,
        require_initiate_bound_id=t1_require_init_bound,
        primary_completed_notif=(p_comp_ev is not None),
        partner_completed_notif=(b_comp_ev is not None),
        require_complete_notifications=t1_require_complete_notifs,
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
    if t2_require_cancel_notif and p_cancel_ev is None:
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
            "primary_received_on_trade_cancel": p_cancel_ev is not None,
        },
    )

    # Step 9: Verify stale handle rejected, reconnect partner, snapshot t2 immediately, check zero escrow & lock-free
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

    # Capture t2 immediately after reconnect (before Trade 3 lock-free probe)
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
            # Re-stage previously staged item to verify per-item unlock (`is_item_locked_excluding_trade`)
            restage3 = primary.trade_add_item(
                trade_id=trade3_id,
                item_id=t2_stack["item_id"],
                qty=1,
                bound_id=p_b3,
            )
            b_c3_cur = partner._mark_cursor()
            abort3 = primary.trade_cancel(trade_id=trade3_id, bound_id=p_b3, station_id=st_id)
            b_c3_ev = wait_for_trade_event(partner, "OnTradeCancel", trade3_id, b_c3_cur, timeout=ev_timeout)
            lock_free_ok = bool(
                trade3_id > 0
                and b_b3 is not None
                and restage3.get("ok")
                and abort3.get("ok")
                and b_c3_ev is not None
            )
            lock_free_detail = {
                "trade3_id": trade3_id,
                "partner_bound_id": b_b3,
                "restage_item_ok": bool(restage3.get("ok")),
                "restage_item_error": restage3.get("error"),
                "abort_ok": bool(abort3.get("ok")),
                "partner_cancel_received": b_c3_ev is not None,
            }
            try:
                a_t2_after_probe = pd.capture_party_inventory_and_wallet(primary.sm, station_id=st_id)
                b_t2_after_probe = pd.capture_party_inventory_and_wallet(partner.sm, station_id=st_id)
                if a_t2_after_probe != a_t2 or b_t2_after_probe != b_t2:
                    lock_free_ok = False
                    lock_free_detail["post_trade3_drift"] = True
            except Exception as exc:
                lock_free_ok = False
                lock_free_detail["post_trade3_snapshot_error"] = str(exc)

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
        require_cancel_notif=t2_require_cancel_notif,
        stale_trade_rejected=stale_trade_rejected,
        require_stale_trade_rejected=t2_require_stale_rejected,
        lock_free_verified=lock_free_ok if check_lock_free else None,
        require_lock_free=bool(check_lock_free and t2_require_lock_free_oracle),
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


def _call_with_session_change_retry(
    call_fn: Callable[[], Dict[str, Any]],
    sleep_fn: Callable[[float], None],
    retry_sec: float,
) -> Tuple[Dict[str, Any], int]:
    """Retries transient `SessionChangeTimerActive` / `SessionChangeDelay` RPC errors.

    Tracks both wall-clock deadline and cumulative requested sleep (`slept`) so
    no-op `sleep_fn` stubs in fast unit tests terminate deterministically once
    the virtual budget expires instead of spinning for wall-clock seconds.
    """
    budget = _coerce_non_negative_float(retry_sec, "session_change_retry_sec")
    attempts = 1
    res = call_fn()
    if res.get("ok") or not _is_session_change_delay_error(res.get("error")) or budget <= 0.0:
        return res, attempts
    deadline = time.time() + budget
    slept = 0.0
    while not res.get("ok") and _is_session_change_delay_error(res.get("error")):
        rem = min(deadline - time.time(), budget - slept)
        if rem <= 0.0:
            break
        delay = min(1.0, rem)
        sleep_fn(delay)
        slept += delay
        attempts += 1
        res = call_fn()
    return res, attempts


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
    staging_distance_max_m: Optional[float] = None,
    landing_distance_max_m: Optional[float] = None,
    fleet_warp_spread_max_m: Optional[float] = None,
    require_on_warp_finished: Optional[bool] = None,
    cleanup_leave_fleet: Optional[bool] = None,
    session_change_retry_sec: float = DEFAULT_SESSION_CHANGE_RETRY_SEC,
    advance_staging_warp_fn: Optional[Callable[[], None]] = None,
    advance_fleet_warp_fn: Optional[Callable[[], None]] = None,
) -> Dict[str, Any]:
    """Executes Probe 11 end-to-end across two `PartnerDriver` sessions.

    Verifies fleet creation, invite/accept, wing + squad creation, promotion of
    partner to Squad Commander (role 3), undocking both to the same staging gate
    (verified via real binary `SetState['state']` coordinates), `AlignTo` broadcast
    delivery, and `FleetWarp` with mid-warp `UpdateStateRequest` probes confirming
    the `#1175` `ctx.active_warps` contract (zero force-stop mid-tunnel and
    co-arrival on the destination gate grid).
    """
    started = time.time()
    loaded_spec = (
        validate_probe_spec(spec, expected_probe_id=PROBE_11_ID)
        if spec is not None
        else load_probe_spec(PROBE_11_ID, expected_probe_id=PROBE_11_ID)
    )
    params = loaded_spec["parameters"]
    start_state = loaded_spec["starting_state"]
    oracle_cfg = loaded_spec["oracles"]
    hier_oracle_cfg = oracle_cfg.get("fleet_hierarchy") or {}
    stage_oracle_cfg = oracle_cfg.get("staging_on_same_gate") or {}
    bc_oracle_cfg = oracle_cfg.get("align_to_broadcast") or {}
    fw_oracle_cfg = oracle_cfg.get("fleet_warp_active_warps_contract") or {}

    target_partner_role = _coerce_positive_int(
        hier_oracle_cfg.get("partner_role_equals", params.get("partner_target_role", FLEET_ROLE_SQUAD_COMMANDER)),
        "partner_target_role",
    )
    require_mutual_staging = bool(stage_oracle_cfg.get("mutual_grid_visibility", True))
    require_bc_partner_notif = bool(bc_oracle_cfg.get("partner_received_on_fleet_broadcast", True))
    require_bc_reply_recipient = bool(bc_oracle_cfg.get("reply_includes_partner_recipient", True))
    expected_fw_status = str(fw_oracle_cfg.get("status_equals", "FleetWarpInitiated"))
    require_both_warped = bool(fw_oracle_cfg.get("both_chars_in_warped_member_ids", True))
    require_mid_no_stop = bool(fw_oracle_cfg.get("mid_warp_update_state_no_force_stop", True))
    require_arrived_together = bool(fw_oracle_cfg.get("both_ships_arrive_together", True))
    spec_req_wf = fw_oracle_cfg.get("require_on_warp_finished")
    if spec_req_wf is None:
        spec_req_wf = fw_oracle_cfg.get("require_on_warp_finished_when_emitted", True)
    eff_require_on_warp_finished = (
        bool(require_on_warp_finished) if require_on_warp_finished is not None else bool(spec_req_wf)
    )

    stage_oracle_sys = stage_oracle_cfg.get("same_solar_system_id")
    expected_stage_sys_id = (
        _coerce_positive_int(stage_oracle_sys, "oracles.staging_on_same_gate.same_solar_system_id")
        if stage_oracle_sys is not None
        else None
    )
    sys_id = _coerce_positive_int(
        solar_system_id if solar_system_id is not None else start_state["solar_system_id"],
        "solar_system_id",
    )
    if solar_system_id is None and expected_stage_sys_id is not None and expected_stage_sys_id != sys_id:
        raise ProbeSpecValidationError(
            "oracles.staging_on_same_gate.same_solar_system_id (%d) != starting_state.solar_system_id (%d)"
            % (expected_stage_sys_id, sys_id)
        )
    stage_expected_sys_id = sys_id if solar_system_id is not None else (expected_stage_sys_id or sys_id)
    session_retry = _coerce_non_negative_float(
        DEFAULT_SESSION_CHANGE_RETRY_SEC if session_change_retry_sec is None else session_change_retry_sec,
        "session_change_retry_sec",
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
    bc_name = str(
        broadcast_name
        if broadcast_name is not None
        else (bc_oracle_cfg.get("broadcast_name") or params["broadcast_name"])
    )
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
    max_stage = _coerce_non_negative_float(
        staging_distance_max_m
        if staging_distance_max_m is not None
        else params.get("staging_distance_max_m", DEFAULT_STAGING_DISTANCE_MAX_M),
        "staging_distance_max_m",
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
        # Retry boundedly on SessionChangeTimerActive: SelectCharacterID sets a 10s
        # "login" timer and live accept_fleet_invite preserves fleet.invites on
        # timer rejection (120s TTL), so retrying until expiry succeeds cleanly.
        acc_res, acc_attempts = _call_with_session_change_retry(
            lambda: partner.fleet_accept_invite(fleet_id=fleet_id, wait_timeout=ev_timeout),
            partner._sleep,
            session_retry,
        )
        if not acc_res.get("ok"):
            return _fail(
                "invite_and_accept_partner",
                "Partner fleetMgr.AcceptInvite failed after %d attempt(s): %s"
                % (acc_attempts, acc_res.get("error")),
                dict(acc_res, accept_attempts=acc_attempts),
            )
        partner_joined = True
        _record_step(
            steps,
            "invite_and_accept_partner",
            True,
            {"fleet_id": fleet_id, "partner_joined": True, "accept_attempts": acc_attempts},
        )

        # Step 3: Create Wing + Squad (verify OnFleetWingAdded / OnFleetSquadAdded)
        ws_cur = partner._mark_cursor()
        wing_res = primary.fleet_create_wing(name=w_name)
        if not wing_res.get("ok"):
            return _fail("create_wing_and_squad", "CreateWing failed: %s" % wing_res.get("error"), wing_res)
        wing_id = pd.extract_int_id(wing_res.get("wing_id"), default=0)
        if wing_id <= 0:
            return _fail("create_wing_and_squad", "CreateWing returned invalid wing_id=%r" % (wing_id,), wing_res)
        wing_ev = partner._wait_for_notifications(
            ws_cur,
            ("OnFleetWingAdded",),
            timeout=ev_timeout,
            predicate=lambda _n, args: len(args) >= 1 and pd.is_numeric(args[0]) and int(args[0]) == wing_id,
        )
        if wing_ev is None:
            return _fail(
                "create_wing_and_squad",
                "Partner did not receive OnFleetWingAdded(%d)" % wing_id,
            )

        sq_cur = partner._mark_cursor()
        squad_res = primary.fleet_create_squad(wing_id=wing_id, name=s_name)
        if not squad_res.get("ok"):
            return _fail("create_wing_and_squad", "CreateSquad failed: %s" % squad_res.get("error"), squad_res)
        squad_id = pd.extract_int_id(squad_res.get("squad_id"), default=0)
        if squad_id <= 0:
            return _fail("create_wing_and_squad", "CreateSquad returned invalid squad_id=%r" % (squad_id,), squad_res)
        squad_ev = partner._wait_for_notifications(
            sq_cur,
            ("OnFleetSquadAdded",),
            timeout=ev_timeout,
            predicate=lambda _n, args: (
                len(args) >= 2
                and pd.is_numeric(args[0])
                and int(args[0]) == wing_id
                and pd.is_numeric(args[1])
                and int(args[1]) == squad_id
            ),
        )
        if squad_ev is None:
            return _fail(
                "create_wing_and_squad",
                "Partner did not receive OnFleetSquadAdded(%d, %d)" % (wing_id, squad_id),
            )
        _record_step(
            steps,
            "create_wing_and_squad",
            True,
            {
                "wing_id": wing_id,
                "wing_name": w_name,
                "squad_id": squad_id,
                "squad_name": s_name,
                "partner_received_wing_and_squad_notifs": True,
            },
        )

        # Step 4: Move partner to Squad Commander (role 3) & verify OnFleetMove + hierarchy on both sessions
        mv_notif_cur = partner._mark_cursor()
        move_res, _move_attempts = _call_with_session_change_retry(
            lambda: primary.fleet_move_member(
                partner.char_id, wing_id, squad_id, role=target_partner_role
            ),
            primary._sleep,
            session_retry,
        )
        if not move_res.get("ok"):
            return _fail(
                "promote_partner_to_squad_commander",
                "MoveMember to Squad Commander failed: %s" % move_res.get("error"),
                move_res,
            )
        move_ev = partner._wait_for_notifications(
            mv_notif_cur,
            ("OnFleetMove",),
            timeout=ev_timeout,
        )
        if move_ev is None:
            return _fail(
                "promote_partner_to_squad_commander",
                "Partner did not receive OnFleetMove notification after MoveMember",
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
            expected_partner_role=target_partner_role,
        )
        oracles["fleet_hierarchy"] = hier_oracle
        if not hier_oracle["ok"]:
            return _fail(
                "promote_partner_to_squad_commander",
                "; ".join(hier_oracle.get("errors") or ["Fleet hierarchy oracle failed"]),
                hier_oracle,
            )
        _record_step(steps, "promote_partner_to_squad_commander", True, hier_oracle)

        # Step 5: Undock both to same staging gate and verify actual binary SetState proximity + mutual visibility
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
        p_stage_ok, p_stage_events, p_stage_rpc_err = _poll_destiny_for_gate_arrival(
            primary,
            b_nav_p,
            p_grid_cur,
            own_ship_id=primary_ship_id,
            peer_ship_id=partner_ship_id,
            gate_id=gate_id,
            max_distance_m=max_stage,
            timeout=warp_timeout,
            require_mutual_visibility=require_mutual_staging,
        )
        b_stage_ok, b_stage_events, b_stage_rpc_err = _poll_destiny_for_gate_arrival(
            partner,
            b_nav_b,
            b_grid_cur,
            own_ship_id=partner_ship_id,
            peer_ship_id=primary_ship_id,
            gate_id=gate_id,
            max_distance_m=max_stage,
            timeout=warp_timeout,
            require_mutual_visibility=require_mutual_staging,
        )

        p_space_st = primary.get_state()
        b_space_st = partner.get_state()
        p_docked = bool(((p_space_st.get("state") or {}).get("location") or {}).get("docked", True))
        b_docked = bool(((b_space_st.get("state") or {}).get("location") or {}).get("docked", True))
        p_cur_sys = pd.extract_int_id((p_space_st.get("state") or {}).get("location"), ("solar_system_id",), default=0)
        b_cur_sys = pd.extract_int_id((b_space_st.get("state") or {}).get("location"), ("solar_system_id",), default=0)

        staging_gate_check = verify_staging_on_gate(
            p_stage_events,
            b_stage_events,
            primary_ship_id=primary_ship_id,
            partner_ship_id=partner_ship_id,
            staging_gate_id=gate_id,
            staging_distance_max_m=max_stage,
            fleet_warp_spread_max_m=max_spread,
            require_mutual_visibility=require_mutual_staging,
        )

        stage_errors: List[str] = list(staging_gate_check["errors"])
        if bool(stage_oracle_cfg.get("both_undocked", True)) and (p_docked or b_docked):
            stage_errors.append("Expected both ships undocked (primary_docked=%r, partner_docked=%r)" % (p_docked, b_docked))
        if p_cur_sys != stage_expected_sys_id or b_cur_sys != stage_expected_sys_id:
            stage_errors.append(
                "Ships not in expected system %d (primary=%d, partner=%d)"
                % (stage_expected_sys_id, p_cur_sys, b_cur_sys)
            )
        if not p_stage_ok and p_stage_rpc_err:
            stage_errors.append("Primary UpdateStateRequest last error: %s" % p_stage_rpc_err)
        if not b_stage_ok and b_stage_rpc_err:
            stage_errors.append("Partner UpdateStateRequest last error: %s" % b_stage_rpc_err)

        staging_oracle = dict(
            staging_gate_check,
            ok=not stage_errors,
            expected_solar_system_id=stage_expected_sys_id,
            primary_solar_system_id=p_cur_sys,
            partner_solar_system_id=b_cur_sys,
            primary_docked=p_docked,
            partner_docked=b_docked,
            primary_last_rpc_error=p_stage_rpc_err,
            partner_last_rpc_error=b_stage_rpc_err,
            errors=stage_errors,
        )
        oracles["staging_on_same_gate"] = staging_oracle
        if not staging_oracle["ok"]:
            return _fail("undock_both_to_staging_gate", "; ".join(stage_errors), staging_oracle)
        _record_step(steps, "undock_both_to_staging_gate", True, staging_oracle)

        # Step 6: Send AlignTo Broadcast & verify partner delivery + recipientIDs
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
        if require_bc_partner_notif:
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
            require_reply_recipient=require_bc_reply_recipient,
            require_partner_notification=require_bc_partner_notif,
        )
        oracles["align_to_broadcast"] = bc_oracle
        if not bc_oracle["ok"]:
            return _fail(
                "send_align_to_broadcast",
                "; ".join(bc_oracle.get("errors") or ["AlignTo broadcast oracle failed"]),
                bc_oracle,
            )
        _record_step(steps, "send_align_to_broadcast", True, bc_oracle)

        # Step 7: Execute FleetWarp and validate FleetWarp reply fail-fast
        fw_res = primary.fleet_warp(destination_id=dest_id, min_range=min_rng)
        if not fw_res.get("ok"):
            return _fail("execute_fleet_warp", "fleetMgr.FleetWarp failed: %s" % fw_res.get("error"), fw_res)
        fw_reply = fw_res.get("server_reply")
        fw_init_check = validate_fleet_warp_reply(
            fw_reply,
            fleet_id=fleet_id,
            primary_char_id=primary.char_id,
            partner_char_id=partner.char_id,
            expected_status=expected_fw_status,
            require_both_chars_warped=require_both_warped,
        )
        if not fw_init_check["ok"]:
            oracles["fleet_warp_active_warps_contract"] = dict(fw_init_check, ok=False)
            return _fail(
                "execute_fleet_warp",
                "; ".join(fw_init_check["errors"]),
                {"destination_id": dest_id, "server_reply": fw_reply, "check": fw_init_check},
            )
        _record_step(
            steps,
            "execute_fleet_warp",
            True,
            {"destination_id": dest_id, "server_reply": fw_reply, "warped_member_ids": fw_init_check["warped_member_ids"]},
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
            if require_mid_no_stop and (not chk_p["ok"] or not chk_b["ok"]):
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

        if probe_delay > 0.0:
            partner._sleep(min(0.1, probe_delay))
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

        # Step 9: Wait for warp completion and verify binary SetState arrival & co-location
        p_arr_cur = primary._mark_cursor()
        b_arr_cur = partner._mark_cursor()
        if advance_fleet_warp_fn is not None:
            advance_fleet_warp_fn()

        deadline = time.time() + warp_timeout
        p_arr_events: List[Tuple[str, Tuple[Any, ...]]] = []
        b_arr_events: List[Tuple[str, Tuple[Any, ...]]] = []
        p_last_arr_err: Optional[str] = None
        b_last_arr_err: Optional[str] = None
        while True:
            try:
                b_nav_p.UpdateStateRequest()
            except Exception as exc:
                p_last_arr_err = "%s: %s" % (type(exc).__name__, exc)
            try:
                b_nav_b.UpdateStateRequest()
            except Exception as exc:
                b_last_arr_err = "%s: %s" % (type(exc).__name__, exc)
            p_arr_events = primary._raw_events_since(p_arr_cur)
            b_arr_events = partner._raw_events_since(b_arr_cur)
            p_all_now = list(p_mid_events) + list(p_arr_events)
            b_all_now = list(b_mid_events) + list(b_arr_events)
            p_balls_now, _ = extract_latest_set_state_balls(p_all_now, ego_ship_id=primary_ship_id)
            b_balls_now, _ = extract_latest_set_state_balls(b_all_now, ego_ship_id=partner_ship_id)
            p_ready = False
            b_ready = False
            if p_balls_now is not None and primary_ship_id in p_balls_now:
                pb = p_balls_now[primary_ship_id]
                dp = p_balls_now[dest_id]["position"] if dest_id in p_balls_now else dest_pos
                p_wf_now = (not eff_require_on_warp_finished) or (
                    primary_ship_id in extract_on_warp_finished_ship_ids(p_all_now)
                )
                p_ready = bool(
                    pb["mode"] != DST_BALL_WARP
                    and dp is not None
                    and _distance_3d(pb["position"], dp) <= max_land
                    and (not require_arrived_together or partner_ship_id in p_balls_now)
                    and p_wf_now
                )
            if b_balls_now is not None and partner_ship_id in b_balls_now:
                bb = b_balls_now[partner_ship_id]
                dp2 = b_balls_now[dest_id]["position"] if dest_id in b_balls_now else dest_pos
                b_wf_now = (not eff_require_on_warp_finished) or (
                    partner_ship_id in extract_on_warp_finished_ship_ids(b_all_now)
                )
                b_ready = bool(
                    bb["mode"] != DST_BALL_WARP
                    and dp2 is not None
                    and _distance_3d(bb["position"], dp2) <= max_land
                    and (not require_arrived_together or primary_ship_id in b_balls_now)
                    and b_wf_now
                )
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
            expected_status=expected_fw_status,
            require_both_chars_warped=require_both_warped,
            require_mid_warp_no_force_stop=require_mid_no_stop,
            require_arrived_together=require_arrived_together,
            require_on_warp_finished=eff_require_on_warp_finished,
        )
        if not warp_oracle["ok"]:
            if p_last_arr_err:
                warp_oracle["errors"].append("Primary UpdateStateRequest last error: %s" % p_last_arr_err)
            if b_last_arr_err:
                warp_oracle["errors"].append("Partner UpdateStateRequest last error: %s" % b_last_arr_err)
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
    parser.add_argument("--primary-user", default=None, help="Override primary account username from spec.")
    parser.add_argument("--primary-password", default=None, help="Override primary account password from spec.")
    parser.add_argument("--primary-char-id", type=int, default=None, help="Override primary character ID from spec.")
    parser.add_argument("--partner-user", default=None, help="Override partner account username from spec.")
    parser.add_argument("--partner-password", default=None, help="Override partner account password from spec.")
    parser.add_argument("--partner-char-id", type=int, default=None, help="Override partner character ID from spec.")
    parser.add_argument("--station-id", type=int, default=None, help="Override trade station ID.")
    parser.add_argument("--solar-system-id", type=int, default=None, help="Override solar system ID.")
    parser.add_argument("--staging-gate-id", type=int, default=None, help="Override Probe 11 staging gate ID.")
    parser.add_argument("--warp-destination-id", type=int, default=None, help="Override Probe 11 warp destination ID.")
    parser.add_argument("--spec", default=None, help="Optional explicit JSON probe spec path (for single-probe runs).")
    parser.add_argument("--rpc-timeout", type=float, default=30.0, help="Bridge RPC timeout in seconds.")
    parser.add_argument("--event-timeout", type=float, default=None, help="Override notification wait timeout in seconds from spec.")
    parser.add_argument("--warp-timeout", type=float, default=None, help="Override warp completion timeout in seconds from spec.")
    parser.add_argument(
        "--session-change-retry-sec",
        type=float,
        default=DEFAULT_SESSION_CHANGE_RETRY_SEC,
        help=(
            "Bounded wait/retry budget in seconds for live session-change timers "
            "on fleet AcceptInvite (10s login timer) and MoveMember (default: 15.0s; 0 disables)."
        ),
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
                loaded = load_probe_spec(ref, expected_probe_id=pid)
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

    # Load and strictly validate every selected probe spec before connecting.
    loaded_specs: Dict[str, Dict[str, Any]] = {}
    spec_errors: Dict[str, str] = {}
    for pid in probe_ids:
        ref_live: Union[str, Path] = args.spec if args.spec else pid
        try:
            loaded_specs[pid] = load_probe_spec(ref_live, expected_probe_id=pid)
        except Exception as exc:
            spec_errors[pid] = str(exc)

    if spec_errors:
        err_probes = {
            pid: {
                "ok": False,
                "verdict": "FAIL",
                "error": msg,
            }
            for pid, msg in spec_errors.items()
        }
        verdict = {
            "schema_version": 1,
            "issue": 1241,
            "mode": "live_probes",
            "timestamp_utc": utc_now_iso(),
            "ok": False,
            "verdict": "FAIL",
            "error": "; ".join("%s: %s" % (k, v) for k, v in sorted(spec_errors.items())),
            "summary": {
                "passed": 0,
                "failed": len(probe_ids),
                "total": len(probe_ids),
            },
            "probes": err_probes,
        }
        if args.out:
            _write_json_report(args.out, verdict)
        print(json.dumps(verdict, indent=2, sort_keys=True))
        return 1

    probe_reports: Dict[str, Any] = {}
    for pid in probe_ids:
        loaded_spec = loaded_specs[pid]
        start_st = loaded_spec["starting_state"]
        spec_params = loaded_spec["parameters"]
        p_spec = start_st["primary"]
        b_spec = start_st["partner"]
        eff_ev_timeout = (
            args.event_timeout
            if args.event_timeout is not None
            else float(spec_params.get("event_wait_timeout_sec", 3.0))
        )
        p_cfg = pd.PartnerConfig(
            host=args.host,
            bridge_port=args.bridge_port,
            username=args.primary_user if args.primary_user is not None else str(p_spec["username"]),
            password=args.primary_password if args.primary_password is not None else str(p_spec["password"]),
            character_id=args.primary_char_id if args.primary_char_id is not None else int(p_spec["character_id"]),
            is_gm=False,
            rpc_timeout=args.rpc_timeout,
            event_wait_timeout=eff_ev_timeout,
        )
        b_cfg = pd.PartnerConfig(
            host=args.host,
            bridge_port=args.bridge_port,
            username=args.partner_user if args.partner_user is not None else str(b_spec["username"]),
            password=args.partner_password if args.partner_password is not None else str(b_spec["password"]),
            character_id=args.partner_char_id if args.partner_char_id is not None else int(b_spec["character_id"]),
            is_gm=False,
            rpc_timeout=args.rpc_timeout,
            event_wait_timeout=eff_ev_timeout,
        )
        primary = create_player_driver(p_cfg, bridge_installer=bridge_installer, sleep_fn=sleep_fn)
        partner = create_player_driver(b_cfg, bridge_installer=bridge_installer, sleep_fn=sleep_fn)
        try:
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
