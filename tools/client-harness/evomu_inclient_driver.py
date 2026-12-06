# -*- coding: utf-8 -*-
"""EvoMu In-Client Journey Driver (Python 2.7 Stackless inside real `exefile`).

Loaded via `/tools=evomu` (`<staged_build>/tools/startup/evomu.py`) inside the
installed EVE Online client. Executes user journeys in `client_journeys.json` over
the real client's MachoNet TCP connection, Quasar Public Gateway HTTP/2 gRPC
channel (`EVE_PUBLIC_GATEWAY_ADDRESS`), ESI/SSO HTTP server, and client
services while lazily coordinating with Client 2 over a local IPC socket to
`run_journeys` for multi-client journeys.
"""

try:
    import __builtin__
except ImportError:
    import builtins as __builtin__
import base64
import hashlib
import json
import math
import os
import sys
import time
import traceback
import uuid
try:
    import urllib2 as _urllib
    from urllib import urlencode as _urlencode
    from urlparse import urlparse as _urlparse, parse_qs as _parse_qs
    _HTTP_ERROR = _urllib.HTTPError
except ImportError:
    import urllib.request as _urllib
    from urllib.parse import urlencode as _urlencode, urlparse as _urlparse, parse_qs as _parse_qs
    from urllib.error import HTTPError as _HTTP_ERROR

from evomu_inclient_helpers import (
    _INT_TYPES,
    _STR_TYPES,
    IpcClient,
    _advance_clock,
    _assert_ui_rendered,
    _atomic_write_json,
    _capture_inclient_screenshot,
    _cleanup_corp_structures,
    _clear_session_timer,
    _configure_host_gm_bridge,
    _dock_approach_step_secs,
    _dock_station,
    _dock_surface_dist_m,
    _ensure_docked_jita,
    _ensure_home_ship,
    _ensure_view,
    _extract_id,
    _get_beyonce,
    _get_field,
    _install_rpc_recorder,
    _is_docking_perimeter_error,
    _leave_active_fleet,
    _live_session_attr,
    _reset_baseline_state,
    _resign_player_corp,
    _sleep_ms,
    _sleep_sim_ms,
    _snapshot_ship_fitted_item_ids,
    _sync_quasar_gateway,
    _trace,
    _try_slash,
    _undock_ship,
    _wait_for_session,
    _wait_session_attr,
    _wait_session_timer_clear,
    _wait_view_settled,
    _wait_warp_fx_settled,
    _warp_animated,
    _warp_full,
    collect_sim_time_telemetry,
    snapshot_sim_time_cursor,
)

sys.dont_write_bytecode = True

_STARTED = False

_C2_JOURNEYS = set(
    [
        "local_chat",
        "multiplayer_presence",
        "market_trade",
        "contracts",
        "fleet",
        "mail_notifications",
    ]
)


def _emit_client_marker(cfg, tag, jid, extra=""):
    line = "[%s] id=%s%s" % (tag, jid, (" " + extra) if extra else "")
    _trace(cfg, line)
    try:
        sys.stdout.write(line + "\n")
        sys.stdout.flush()
    except Exception:
        pass
    try:
        import logmodule
        general = getattr(logmodule, "general", None)
        log_fn = getattr(general, "Log", None) if general is not None else None
        if callable(log_fn):
            lvl = getattr(logmodule, "LGNOTICE", getattr(logmodule, "LGINFO", 1))
            try:
                log_fn(line, lvl)
            except TypeError:
                log_fn(line)
    except Exception:
        pass


try:
    _TEXT_TYPE = unicode  # noqa: F821
except NameError:
    _TEXT_TYPE = str


def _safe_text(value):
    """Converts any value to unicode (Py2) / str (Py3) without ASCII encode or UTF-8 decode errors."""
    if isinstance(value, _TEXT_TYPE):
        return value
    if isinstance(value, (bytes, bytearray)):
        return bytes(value).decode("utf-8", "replace")
    try:
        out = _TEXT_TYPE(value)
        if isinstance(out, bytes):
            return out.decode("utf-8", "replace")
        return out
    except Exception:
        try:
            raw = repr(value)
            if isinstance(raw, bytes):
                return raw.decode("utf-8", "replace")
            return _TEXT_TYPE(raw)
        except Exception:
            return _TEXT_TYPE("<unrepresentable>")


def _json_safe(value, _depth=0):
    """Recursively converts EVE KeyVal/Row/non-JSON objects into JSON-serializable primitives."""
    if value is None or isinstance(value, (bool, float)) or isinstance(value, _INT_TYPES):
        return value
    if isinstance(value, _TEXT_TYPE):
        return value
    if isinstance(value, (bytes, bytearray)):
        return bytes(value).decode("utf-8", "replace")
    if _depth >= 8:
        return _safe_text(value)
    if isinstance(value, dict):
        return dict((_safe_text(k), _json_safe(v, _depth + 1)) for k, v in value.items())
    if isinstance(value, (list, tuple, set)):
        return [_json_safe(v, _depth + 1) for v in value]
    obj_dict = getattr(value, "__dict__", None)
    if isinstance(obj_dict, dict) and obj_dict:
        public_items = []
        for k, v in obj_dict.items():
            k_txt = _safe_text(k)
            if not k_txt.startswith("_"):
                public_items.append((k_txt, _json_safe(v, _depth + 1)))
        if public_items:
            return dict(public_items)
    return _safe_text(value)


def _extract_entity_id(rep, keys=("itemID", "spawnedID", "npcID", "contractID", "eventID", "id")):
    """Extracts a positive integer entity ID from ints, dicts, KeyVals, or [id, {...}] lists."""
    if rep is None or isinstance(rep, bool):
        return 0
    if isinstance(rep, _INT_TYPES):
        return int(rep) if int(rep) > 0 else 0
    for key in keys:
        val = _get_field(rep, key, None)
        if val is not None and not isinstance(val, bool) and isinstance(val, _INT_TYPES):
            if int(val) > 0:
                return int(val)
    if isinstance(rep, (list, tuple)):
        for elem in rep:
            eid = _extract_entity_id(elem, keys=keys)
            if eid > 0:
                return eid
    return 0


def _ball_surface_distance_m(bp, ship_id, target_id):
    """Returns surface distance in meters between ship_id and target_id, or None if unavailable."""
    if bp is None:
        return None
    get_dist = getattr(bp, "GetSurfaceDist", None)
    if callable(get_dist):
        try:
            dist = get_dist(ship_id, target_id)
            if dist is not None and not isinstance(dist, bool):
                dist_f = float(dist)
                if not math.isnan(dist_f) and not math.isinf(dist_f) and dist_f >= 0.0:
                    return dist_f
        except Exception:
            pass
    sb, tb = None, None
    get_ball = getattr(bp, "GetBall", None)
    if callable(get_ball):
        try:
            sb = get_ball(ship_id)
            tb = get_ball(target_id)
        except Exception:
            sb, tb = None, None
    if sb is None or tb is None:
        balls_map = getattr(bp, "balls", None)
        if isinstance(balls_map, dict):
            if sb is None:
                sb = balls_map.get(ship_id)
            if tb is None:
                tb = balls_map.get(target_id)
    if sb is not None and tb is not None:
        sx = getattr(sb, "x", None)
        sy = getattr(sb, "y", None)
        sz = getattr(sb, "z", None)
        tx = getattr(tb, "x", None)
        ty = getattr(tb, "y", None)
        tz = getattr(tb, "z", None)
        if None not in (sx, sy, sz, tx, ty, tz):
            dx = float(sx) - float(tx)
            dy = float(sy) - float(ty)
            dz = float(sz) - float(tz)
            center = math.sqrt(dx * dx + dy * dy + dz * dz)
            sr = float(getattr(sb, "radius", 0.0) or 0.0)
            tr = float(getattr(tb, "radius", 0.0) or 0.0)
            return max(0.0, center - sr - tr)
    return None


def _find_nearest_asteroid(bp, active_ship_id, max_dist_m=None):
    """Finds the nearest category 25 asteroid ball in bp (optionally bounded by max_dist_m)."""
    if bp is None:
        return 0, None
    best_id = 0
    best_dist = None
    fallback_id = 0
    measured_any = False
    for bid in list(getattr(bp, "balls", {}).keys()):
        bid_i = int(bid)
        if bid_i == int(active_ship_id):
            continue
        slim_m = bp.GetInvItem(bid)
        if slim_m is None or int(getattr(slim_m, "categoryID", 0) or 0) != 25:
            continue
        dist = _ball_surface_distance_m(bp, active_ship_id, bid_i)
        if dist is None:
            if not fallback_id:
                fallback_id = bid_i
            continue
        measured_any = True
        if max_dist_m is not None and dist > float(max_dist_m):
            continue
        if best_id == 0 or best_dist is None or dist < best_dist:
            best_id = bid_i
            best_dist = dist
    if best_id:
        return best_id, best_dist
    if measured_any and max_dist_m is not None:
        return 0, None
    return fallback_id, None


def _item_qty(it):
    raw_qty = _get_field(it, "quantity", None)
    raw_stack = _get_field(it, "stacksize", None)
    singleton = int(_get_field(it, "singleton", 0) or 0)
    if raw_qty is None:
        qty = int(raw_stack) if raw_stack is not None else 1
    else:
        qty = int(raw_qty)
    if qty < 0:
        qty = (
            max(1, int(raw_stack or 1))
            if (singleton != 0 or raw_stack is None or int(raw_stack or 0) > 0)
            else 0
        )
    return max(0, qty)


def _count_inv_type_qty(items, type_id):
    total = 0
    target_tid = int(type_id)
    for it in (items or []):
        if int(_get_field(it, "typeID", 0) or 0) == target_tid:
            total += _item_qty(it)
    return total


def _count_hangar_type_qty(sm, station_id, type_id):
    _, items = sm.RemoteSvc("invbroker").MachoBindObject(station_id, ("List", (), {}))
    return _count_inv_type_qty(items, type_id)


_MINERAL_TYPE_IDS = (34, 35, 36, 37, 38, 39, 40, 11399)
_ORE_TYPE_IDS = set(
    [
        18, 19, 20, 21, 22,
        1223, 1224, 1225, 1226, 1227, 1228, 1229, 1230, 1231, 1232, 1234,
        17425, 17426, 17428, 17429, 17432, 17433, 17436, 17437, 17440, 17441,
        17444, 17445, 17448, 17449, 17452, 17453, 17455, 17456, 17459, 17460,
        17463, 17464, 17466, 17467, 17470, 17471,
    ]
)


def _sum_hangar_minerals(sm, station_id):
    _, items = sm.RemoteSvc("invbroker").MachoBindObject(station_id, ("List", (), {}))
    total = 0
    for it in (items or []):
        if int(_get_field(it, "typeID", 0) or 0) in _MINERAL_TYPE_IDS:
            total += _item_qty(it)
    return total


def _is_ore_item(it, rock_type_id=0):
    tid = int(_get_field(it, "typeID", 0) or 0)
    if rock_type_id and tid == int(rock_type_id):
        return True
    if int(_get_field(it, "categoryID", 0) or 0) == 25:
        return True
    return tid in _ORE_TYPE_IDS


def _is_numeric(val):
    return val is not None and not isinstance(val, bool) and isinstance(val, _INT_TYPES + (float,))


def _safe_len(val):
    if val is None:
        return None
    try:
        return len(val)
    except Exception:
        return None


def _attr_float(attrs, attr_id, name_fallback=None):
    if not isinstance(attrs, dict):
        return None
    for key in (attr_id, int(attr_id), str(attr_id)):
        if key in attrs and _is_numeric(attrs[key]):
            return float(attrs[key])
    if name_fallback and name_fallback in attrs and _is_numeric(attrs[name_fallback]):
        return float(attrs[name_fallback])
    return None


def _extract_implant_types(implants_rep):
    out = []
    if isinstance(implants_rep, dict):
        seq = list(implants_rep.values())
    elif isinstance(implants_rep, (list, tuple, set)):
        seq = list(implants_rep)
    else:
        try:
            seq = list(implants_rep or [])
        except Exception:
            seq = []
    for row in seq:
        if isinstance(row, _INT_TYPES) and not isinstance(row, bool):
            out.append(int(row))
        else:
            tid = _get_field(row, "typeID", None)
            if tid is not None and not isinstance(tid, bool):
                out.append(int(tid))
    return out


def _clear_implant_slots(sm, slots=(), type_ids=()):
    """Destroy any plugged-in implants occupying target slots or typeIDs via dogmaIM.DestroyImplant."""
    slot_set = set(int(s) for s in (slots or ()))
    type_set = set(int(t) for t in (type_ids or ()))
    implants_rep = sm.RemoteSvc("skillMgr2").GetImplants()
    entries = []
    if isinstance(implants_rep, dict):
        for k, v in implants_rep.items():
            slot_k = int(k) if isinstance(k, _INT_TYPES) and not isinstance(k, bool) else None
            entries.append((slot_k, v))
    elif isinstance(implants_rep, (list, tuple, set)):
        for v in implants_rep:
            entries.append((None, v))
    else:
        try:
            for v in (implants_rep or []):
                entries.append((None, v))
        except Exception:
            pass
    destroyed = []
    for slot_k, row in entries:
        if isinstance(row, _INT_TYPES) and not isinstance(row, bool):
            tid = int(row)
            iid = tid
            slot = slot_k
        else:
            tid_raw = _get_field(row, "typeID", None)
            iid_raw = _get_field(row, "itemID", None)
            imp_slot_raw = _get_field(row, "implantness", None)
            tid = int(tid_raw) if tid_raw is not None and not isinstance(tid_raw, bool) else 0
            iid = int(iid_raw) if iid_raw is not None and not isinstance(iid_raw, bool) else tid
            slot = (
                int(imp_slot_raw)
                if imp_slot_raw is not None and not isinstance(imp_slot_raw, bool)
                else slot_k
            )
        if (slot is not None and slot in slot_set) or (tid and tid in type_set):
            if iid > 0:
                sm.RemoteSvc("dogmaIM").DestroyImplant(iid)
                destroyed.append(iid)
    return destroyed


def _extract_clone_ids(clone_state):
    clones = _get_field(clone_state, "clones", None)
    out = []
    if clones is None:
        return out
    try:
        rows = list(clones.values()) if isinstance(clones, dict) else list(clones)
    except Exception:
        rows = []
    for row in rows:
        cid = _get_field(row, "jumpCloneID", _get_field(row, "cloneID", None))
        if cid is not None and not isinstance(cid, bool):
            out.append(int(cid))
        elif isinstance(row, _INT_TYPES) and not isinstance(row, bool):
            out.append(int(row))
    return out


def _extract_clone_implants_map(clone_state):
    implants = _get_field(clone_state, "implants", None)
    by_clone = {}
    if implants is None:
        return by_clone
    if isinstance(implants, dict):
        for k, v in implants.items():
            try:
                cid = int(k)
            except Exception:
                continue
            by_clone[cid] = _extract_implant_types(v)
        return by_clone
    try:
        rows = list(implants)
    except Exception:
        rows = []
    for row in rows:
        cid = _get_field(row, "jumpCloneID", _get_field(row, "cloneID", None))
        tid = _get_field(row, "typeID", None)
        if cid is not None and tid is not None and not isinstance(cid, bool) and not isinstance(tid, bool):
            by_clone.setdefault(int(cid), []).append(int(tid))
    return by_clone


class _NoRedirectHandler(_urllib.HTTPRedirectHandler):
    def http_error_302(self, req, fp, code, msg, headers):
        return fp

    http_error_301 = http_error_302
    http_error_303 = http_error_302
    http_error_307 = http_error_302


def _decode_http_body(raw):
    if bytes is not str and isinstance(raw, bytes):
        return raw.decode("utf-8", "replace")
    return str(raw) if raw is not None else ""


def _extract_http_headers(resp):
    hdrs = {}
    info = getattr(resp, "headers", None)
    if info is None and hasattr(resp, "info"):
        try:
            info = resp.info()
        except Exception:
            info = None
    if info is not None:
        try:
            items = info.items()
        except Exception:
            items = []
        for k, v in items:
            hdrs[str(k).lower()] = str(v)
    return hdrs


def _esi_http_request(url, headers=None, data=None, timeout=5.0, follow_redirects=True):
    req_headers = dict(headers or {})
    body_bytes = data
    if body_bytes is not None and bytes is not str and isinstance(body_bytes, str):
        body_bytes = body_bytes.encode("utf-8")
    req = _urllib.Request(url, data=body_bytes, headers=req_headers)
    try:
        use_no_redir = (
            not follow_redirects
            and getattr(_urllib.urlopen, "__module__", "").startswith("urllib")
            and hasattr(_urllib, "build_opener")
        )
        if use_no_redir:
            opener = _urllib.build_opener(_NoRedirectHandler())
            resp = opener.open(req, timeout=timeout)
        else:
            resp = _urllib.urlopen(req, timeout=timeout)
        try:
            code = int(resp.getcode())
            body = _decode_http_body(resp.read())
            hdrs = _extract_http_headers(resp)
            return code, body, hdrs
        finally:
            close_fn = getattr(resp, "close", None)
            if callable(close_fn):
                try:
                    close_fn()
                except Exception:
                    pass
    except _HTTP_ERROR as err:
        try:
            code = int(getattr(err, "code", 0) or 0)
            try:
                body = _decode_http_body(err.read())
            except Exception:
                body = ""
            hdrs = _extract_http_headers(err)
            return code, body, hdrs
        finally:
            close_fn = getattr(err, "close", None)
            if callable(close_fn):
                try:
                    close_fn()
                except Exception:
                    pass


def _mint_esi_pkce_token(esi_port, user, password, char_id, scope):
    verifier = "evomu_driver_esi_pkce_verifier_0123456789abcdef"
    ver_bytes = verifier.encode("ascii") if bytes is not str else verifier
    digest = hashlib.sha256(ver_bytes).digest()
    challenge = base64.urlsafe_b64encode(digest)
    if bytes is not str and isinstance(challenge, bytes):
        challenge = challenge.decode("ascii")
    challenge = challenge.rstrip("=")
    redir = "eveauth-evomu://callback"
    form_hdrs = {
        "Content-Type": "application/x-www-form-urlencoded",
        "Accept": "application/json",
    }
    auth_params = {
        "response_type": "code",
        "client_id": "eveLauncherTQ",
        "redirect_uri": redir,
        "code_challenge": challenge,
        "code_challenge_method": "S256",
        "scope": scope,
        "username": str(user),
        "password": str(password),
        "character_id": str(int(char_id)),
    }
    auth_code_status, auth_body, auth_hdrs = _esi_http_request(
        "http://127.0.0.1:%d/v2/oauth/authorize" % int(esi_port),
        headers=form_hdrs,
        data=_urlencode(auth_params),
        timeout=5.0,
        follow_redirects=False,
    )
    code = ""
    if auth_body.strip().startswith("{"):
        try:
            code = str(json.loads(auth_body).get("code") or "")
        except Exception:
            code = ""
    if not code and auth_hdrs.get("location"):
        qs = _parse_qs(_urlparse(auth_hdrs["location"]).query)
        code = str((qs.get("code") or [""])[0])
    if not code:
        raise RuntimeError(
            "ESI OAuth /v2/oauth/authorize returned no code (status=%r body=%r hdrs=%r)"
            % (auth_code_status, auth_body[:160], auth_hdrs)
        )
    tok_status, tok_body, _ = _esi_http_request(
        "http://127.0.0.1:%d/v2/oauth/token" % int(esi_port),
        headers=form_hdrs,
        data=_urlencode(
            {
                "grant_type": "authorization_code",
                "client_id": "eveLauncherTQ",
                "redirect_uri": redir,
                "code": code,
                "code_verifier": verifier,
            }
        ),
        timeout=5.0,
        follow_redirects=True,
    )
    if tok_status != 200:
        raise RuntimeError(
            "ESI OAuth /v2/oauth/token failed (status=%r body=%r)"
            % (tok_status, tok_body[:160])
        )
    tok_json = json.loads(tok_body)
    access_token = str(tok_json.get("access_token") or "")
    if not access_token:
        raise RuntimeError("ESI OAuth /v2/oauth/token returned empty access_token")
    return access_token


def _find_hangar_item(sm, station_id, type_id, exclude_id=0, min_qty=1, reverse=True):
    _, items = sm.RemoteSvc("invbroker").MachoBindObject(station_id, ("List", (), {}))
    seq = list(reversed(list(items or []))) if reverse else list(items or [])
    for it in seq:
        if int(_get_field(it, "typeID", 0)) != int(type_id):
            continue
        iid = int(_get_field(it, "itemID", 0))
        if exclude_id and iid == int(exclude_id):
            continue
        qty = _item_qty(it)
        if qty >= int(min_qty):
            return iid, it
    return 0, None


def _enforce_darwin_background_cocoa():
    """Re-applies macOS orderOut/Accessory Cocoa state so in-client driver never steals WindowServer focus."""
    try:
        import evomu_site as _bg_es
    except Exception:
        return False
    applied = False
    try:
        inst_fn = getattr(_bg_es, "_install_darwin_background_cocoa_guard", None)
        if callable(inst_fn) and not getattr(_bg_es, "_BG_COCOA_GUARD_INSTALLED", False):
            inst_fn()
    except Exception:
        pass
    try:
        apply_fn = getattr(_bg_es, "_apply_darwin_background_cocoa_state", None)
        if callable(apply_fn):
            applied = bool(apply_fn())
    except Exception:
        applied = False
    return applied


def _find_hackable_container_in_ballpark(bp, active_ship_id, max_dist_m=250000.0):
    """Discovers a live Data/Relic hackable container ball in the current ballpark (no hardcoded IDs)."""
    if bp is None:
        return 0, None
    best_id = 0
    best_key = None
    fallback_id = 0
    fallback_pref = 1
    for bid in list(getattr(bp, "balls", {}).keys()):
        bid_i = int(bid)
        if bid_i == int(active_ship_id):
            continue
        slim = bp.GetInvItem(bid)
        if slim is None:
            continue
        tid = int(getattr(slim, "typeID", 0) or 0)
        gid = int(getattr(slim, "groupID", 0) or 0)
        is_data_can = tid == 21740 or gid in (538, 1207, 496)
        is_relic_can = tid == 21741 or gid == 716
        if not (is_data_can or is_relic_can):
            continue
        pref = 0 if is_data_can else 1
        dist = _ball_surface_distance_m(bp, active_ship_id, bid_i)
        if dist is None:
            if not fallback_id or pref < fallback_pref:
                fallback_id = bid_i
                fallback_pref = pref
            continue
        if max_dist_m is not None and dist > float(max_dist_m):
            continue
        cand_key = (pref, dist, bid_i)
        if best_key is None or cand_key < best_key:
            best_key = cand_key
            best_id = bid_i
    if best_id:
        return best_id, best_key[1]
    return fallback_id, None


def _find_ship_cargo_item_id(sm, ship_id, type_id, fallback_id=0):
    """Resolves the live Cargo itemID for type_id after invbroker.Add merges stacks."""
    _, ship_items = sm.RemoteSvc("invbroker").MachoBindObject(ship_id, ("List", (), {}))
    if not ship_items:
        return int(fallback_id or 0)
    target_tid = int(type_id)
    any_match = 0
    for it in reversed(list(ship_items)):
        if int(_get_field(it, "typeID", 0) or 0) != target_tid:
            continue
        iid = int(_get_field(it, "itemID", 0) or 0)
        if iid <= 0 or _item_qty(it) <= 0:
            continue
        flg = _get_field(it, "flagID", None)
        if flg is None:
            flg = _get_field(it, "flag", 0)
        if int(flg or 0) == 5:
            return iid
        if not any_match:
            any_match = iid
    return any_match or int(fallback_id or 0)


def _list_ship_item_ids(sm, inv_ship, ship_id):
    """Return set of positive itemIDs currently located on ship_id."""
    rows = None
    if inv_ship is not None:
        list_fn = getattr(inv_ship, "List", None)
        if callable(list_fn):
            try:
                cand = list_fn()
                if cand is not None and not isinstance(cand, dict):
                    rows = cand
            except Exception:
                rows = None
    if rows is None:
        _, rows = sm.RemoteSvc("invbroker").MachoBindObject(ship_id, ("List", (), {}))
    out = set()
    for it in (rows or []):
        iid = int(_get_field(it, "itemID", 0) or 0)
        if iid > 0:
            out.add(iid)
    return out


def _unfit_ship_items_to_hangar(sm, inv_ship, inv_hangar, dogma_ship, ship_id, charge_ids=(), module_ids=()):
    """Unload charges before unfitting modules, re-snapshotting ship inventory before every Move.

    Avoids the HF-1483-01 re-injection trap where unfitting a parent turret auto-relocates
    its loaded charge to station hangar (relocate_fitted_slot_charges_in_snap), after which a
    blind inv_hangar.Add(charge_id, ship_id, flag=4) hits resolve_inv_target_location with
    a1_opt != src_loc_opt and moves the charge back onto ship_id with flag=4.
    """
    ordered_modules = []
    seen_mods = set()
    for mid in (module_ids or ()):
        if mid and int(mid) not in seen_mods:
            seen_mods.add(int(mid))
            ordered_modules.append(int(mid))
    ordered_charges = []
    seen_charges = set()
    for cid in (charge_ids or ()):
        if cid and int(cid) not in seen_charges and int(cid) not in seen_mods:
            seen_charges.add(int(cid))
            ordered_charges.append(int(cid))

    for mod_id in ordered_modules:
        try:
            dogma_ship.TakeModuleOffline(ship_id, mod_id)
        except Exception:
            pass

    for iid in ordered_charges + ordered_modules:
        try:
            cur_ship_ids = _list_ship_item_ids(sm, inv_ship, ship_id)
        except Exception:
            continue
        if iid not in cur_ship_ids:
            continue
        try:
            inv_hangar.Add(iid, ship_id, flag=4)
        except Exception:
            pass


def _require_ipc_ok(ipc, payload, context="c2"):
    resp = ipc.request(payload)
    if not isinstance(resp, dict) or resp.get("ok") is not True:
        err = resp.get("error") if isinstance(resp, dict) else repr(resp)
        raise RuntimeError(
            "%s (%s) failed: %s" % (payload.get("cmd", "ipc"), context, err or resp)
        )
    return resp


def _board_station_ship(sm, ship_item_id, assemble=True, ipc=None):
    if assemble:
        sm.RemoteSvc("ship").AssembleShip([int(ship_item_id)])
    _clear_session_timer(sm, ipc=ipc, raise_on_error=False)
    sm.RemoteSvc("ship").Board(int(ship_item_id))
    _wait_session_attr("shipid", int(ship_item_id), timeout_sec=3.0, raise_on_timeout=True)
    _sleep_ms(200)
    _wait_view_settled(sm)
    _clear_session_timer(sm, ipc=ipc, raise_on_error=False)


def _journey_launch_login(ctx):
    sm = ctx["sm"]
    char_id = ctx["char_id"]
    ship_id = int(_live_session_attr("shipid", ctx["primary_ship_id"]) or ctx["primary_ship_id"])
    chars_list = sm.RemoteSvc("charUnboundMgr").GetCharactersToSelect()
    srv_time = sm.RemoteSvc("machoNet").GetTime()
    pgw = _sync_quasar_gateway(sm, char_id) or sm.GetService("publicGatewaySvc")
    ctx["pgw"] = pgw
    pgw_avail = bool(pgw.is_available()) if pgw is not None and hasattr(pgw, "is_available") else False
    passed = bool(
        char_id
        and chars_list
        and srv_time
        and pgw_avail
        and any(int(_get_field(c, "characterID", 0)) == int(char_id) for c in chars_list)
    )
    return passed, {
        "user": ctx["user"],
        "char_id": char_id,
        "ship_id": ship_id,
        "characters_loaded": len(chars_list or []),
        "server_time": srv_time,
        "public_gateway_available": pgw_avail,
    }


def _journey_create_character(ctx):
    sm = ctx["sm"]
    ipc = ctx["ipc"]
    char_id = ctx["char_id"]
    created_ids = []
    active_extra_ids = []
    suffix = str(int(time.time()) % 100000)
    try:
        for bld, anc, sch, label in [
            (2, 7, 17, "Caldari"),
            (5, 1, 11, "Amarr"),
            (7, 13, 20, "Gallente"),
            (3, 19, 14, "Minmatar"),
        ]:
            cur_chars = sm.RemoteSvc("charUnboundMgr").GetCharactersToSelect()
            if len(cur_chars) >= 3 and active_extra_ids:
                old_cid = active_extra_ids.pop(0)
                sm.RemoteSvc("charUnboundMgr").PrepareCharacterForDelete(old_cid)
                _advance_clock(sm, ipc, 36001)
                sm.RemoteSvc("charUnboundMgr").DeleteCharacter(old_cid)
            cname = "Evo%s%s" % (label[:3], suffix)
            if sm.RemoteSvc("charUnboundMgr").ValidateNameEx(cname):
                cid = sm.RemoteSvc("charUnboundMgr").CreateCharacterWithDoll(
                    cname, bld, 0, anc, {"hair": "short"}, {"poseID": 1}, sch
                )
                created_ids.append(int(cid))
                active_extra_ids.append(int(cid))
        all_chars = sm.RemoteSvc("charUnboundMgr").GetCharactersToSelect()
    finally:
        if int(_live_session_attr("charid", 0) or 0) != int(char_id):
            sm.GetService("sessionMgr").PerformSessionChange(
                "charsel", sm.RemoteSvc("charUnboundMgr").SelectCharacterID, char_id
            )
            _ensure_view(sm, "hangar")
        _sync_quasar_gateway(sm, char_id)
    passed = len(created_ids) == 4 and len(all_chars) >= 2
    return passed, {
        "created_char_ids": created_ids,
        "total_chars": len(all_chars or []),
        "active_char_id": char_id,
    }


def _journey_station_ui(ctx):
    sm = ctx["sm"]
    ipc = ctx["ipc"]
    char_id = ctx["char_id"]
    ship_id = int(_live_session_attr("shipid", ctx["primary_ship_id"]) or ctx["primary_ship_id"])
    _ensure_docked_jita(sm, ipc)
    _assert_ui_rendered(sm, "hangar")
    _, hangar_items = sm.RemoteSvc("invbroker").MachoBindObject(60003760, ("List", (), {}))
    _, ship_dogma = sm.RemoteSvc("dogmaIM").MachoBindObject(ship_id, ("GetShipAttributes", (), {}))
    mkt_groups = sm.RemoteSvc("marketProxy").GetMarketGroups()
    facs = sm.RemoteSvc("facilityManager").GetFacilities()
    pub_info = sm.RemoteSvc("charMgr").GetPublicInfo3(char_id)
    skills_map = sm.RemoteSvc("skillMgr2").GetSkills()
    wallet_bal = sm.RemoteSvc("account").GetCashBalance(0)
    journal_details = sm.RemoteSvc("agentMgr").GetMyJournalDetails()
    corp_id_cur = int(_live_session_attr("corpid", ctx["baseline_corp_id"]) or ctx["baseline_corp_id"])
    corp_info = sm.RemoteSvc("corpRegistry").GetCorporation(corp_id_cur)
    mail_labels = sm.RemoteSvc("mailMgr").GetLabels()
    notifications = sm.RemoteSvc("notificationMgr").GetUnprocessed()
    cal_events = sm.RemoteSvc("calendarMgr").GetEventList(1, 2030)
    nes_offers = sm.RemoteSvc("storeManager").get_offers()

    getter_checks = {
        "hangar_items": hangar_items is not None and (_safe_len(hangar_items) or 0) >= 1,
        "ship_dogma": isinstance(ship_dogma, dict) and len(ship_dogma) >= 1,
        "market_groups": mkt_groups is not None and (_safe_len(mkt_groups) or 0) >= 1,
        "facilities": facs is not None and (_safe_len(facs) or 0) >= 1,
        "public_info": pub_info is not None and (
            not isinstance(pub_info, (list, tuple, dict)) or len(pub_info) >= 1
        ),
        "skills": skills_map is not None and (_safe_len(skills_map) or 0) >= 1,
        "wallet_balance": _is_numeric(wallet_bal) and float(wallet_bal) >= 0.0,
        "journal_details": isinstance(journal_details, (list, tuple)) and len(journal_details) >= 2,
        "corp_info": corp_info is not None and bool(_get_field(corp_info, "corporationName", None)),
        "mail_labels": mail_labels is not None and (_safe_len(mail_labels) or 0) >= 1,
        "notifications": (
            notifications is not None
            and _safe_len(notifications) is not None
            and not isinstance(notifications, _STR_TYPES)
        ),
        "calendar_events": (
            cal_events is not None
            and _safe_len(cal_events) is not None
            and not isinstance(cal_events, _STR_TYPES)
        ),
        "nes_offers": nes_offers is not None and (_safe_len(nes_offers) or 0) >= 1,
    }
    passed = all(getter_checks.values())
    return passed, {
        "hangar_items": _safe_len(hangar_items) or 0,
        "ship_dogma_attrs": len(ship_dogma) if isinstance(ship_dogma, dict) else 0,
        "market_groups": _safe_len(mkt_groups) or 0,
        "facilities": _safe_len(facs) or 0,
        "skills": _safe_len(skills_map) or 0,
        "wallet_balance": wallet_bal,
        "journal_sections": _safe_len(journal_details) or 0,
        "corp_name": _get_field(corp_info, "corporationName", corp_id_cur),
        "mail_labels": _safe_len(mail_labels) or 0,
        "notifications": _safe_len(notifications) or 0,
        "calendar_events": _safe_len(cal_events) or 0,
        "nes_offers": _safe_len(nes_offers) or 0,
        "getter_checks": getter_checks,
        "getters_passed": sum(1 for v in getter_checks.values() if v),
        "getters_total": len(getter_checks),
    }


def _journey_fit_ship(ctx):
    sm = ctx["sm"]
    char_id = ctx["char_id"]
    ship_id = int(_live_session_attr("shipid", ctx["primary_ship_id"]) or ctx["primary_ship_id"])
    for sk_fit in (3300, 3302, 3318, 3425):
        _try_slash(sm, "/giveskill %d 5" % sk_fit)
    _try_slash(sm, "/giveisk 50000000")
    sm.RemoteSvc("marketProxy").PlaceBuyOrder(60003760, 484, 100000.0, 2, -1, 1, 90, False)
    sm.RemoteSvc("marketProxy").PlaceBuyOrder(60003760, 178, 1000.0, 40, -1, 1, 90, False)

    _, attrs_before = sm.RemoteSvc("dogmaIM").MachoBindObject(ship_id, ("GetShipAttributes", (), {}))
    cpu_before = _attr_float(attrs_before, 49, "cpuLoad") or 0.0
    pg_before = _attr_float(attrs_before, 15, "powerLoad") or 0.0
    shield_before = _attr_float(attrs_before, 263, "shieldCapacity") or 0.0

    _, ship_fitted = sm.RemoteSvc("invbroker").MachoBindObject(ship_id, ("List", (), {}))
    occupied_flags = set()
    for it in (ship_fitted or []):
        flg = _get_field(it, "flagID", None)
        if flg is None:
            flg = _get_field(it, "flag", 0)
        if flg:
            occupied_flags.add(int(flg))
    hi_flag = next((f for f in range(27, 35) if f not in occupied_flags), 28)
    med_flag = next((f for f in range(19, 27) if f not in occupied_flags), 19)
    low_flag = next((f for f in range(11, 19) if f not in occupied_flags), 11)

    hi_mod_id = _extract_entity_id(_try_slash(sm, "/createitem 484 1"), ("itemID",))
    if not hi_mod_id:
        hi_mod_id, _ = _find_hangar_item(sm, 60003760, 484, reverse=True)
    med_mod_id = _extract_entity_id(_try_slash(sm, "/createitem 3829 1"), ("itemID",))
    if not med_mod_id:
        med_mod_id, _ = _find_hangar_item(sm, 60003760, 3829, reverse=True)
    low_mod_id = _extract_entity_id(_try_slash(sm, "/createitem 519 1"), ("itemID",))
    if not low_mod_id:
        low_mod_id, _ = _find_hangar_item(sm, 60003760, 519, reverse=True)
    ammo_id = _extract_entity_id(_try_slash(sm, "/createitem 178 40"), ("itemID",))
    if not ammo_id:
        ammo_id, _ = _find_hangar_item(sm, 60003760, 178, reverse=True)
    if not (hi_mod_id and med_mod_id and low_mod_id and ammo_id):
        raise RuntimeError(
            "fit_ship failed to provision high/mid/low/ammo modules: hi=%r med=%r low=%r ammo=%r"
            % (hi_mod_id, med_mod_id, low_mod_id, ammo_id)
        )

    inv_ship, _ = sm.RemoteSvc("invbroker").MachoBindObject(ship_id, None)
    inv_hangar, _ = sm.RemoteSvc("invbroker").MachoBindObject(60003760, None)
    dogma_ship, _ = sm.RemoteSvc("dogmaIM").MachoBindObject(ship_id, None)
    fitted_mod_ids = []
    cpu_after = cpu_before
    pg_after = pg_before
    shield_after = shield_before
    cpu_unfitted = cpu_before
    pg_unfitted = pg_before
    shield_unfitted = shield_before
    unfit_done = False
    try:
        for mod_id, flag_id in ((hi_mod_id, hi_flag), (med_mod_id, med_flag), (low_mod_id, low_flag)):
            inv_ship.Add(mod_id, 60003760, flag=flag_id)
            fitted_mod_ids.append(mod_id)
            dogma_ship.SetModuleOnline(ship_id, mod_id)
        inv_ship.Add(ammo_id, 60003760, flag=hi_flag)

        _, attrs_after = sm.RemoteSvc("dogmaIM").MachoBindObject(ship_id, ("GetShipAttributes", (), {}))
        cpu_after = _attr_float(attrs_after, 49, "cpuLoad") or 0.0
        pg_after = _attr_float(attrs_after, 15, "powerLoad") or 0.0
        shield_after = _attr_float(attrs_after, 263, "shieldCapacity") or 0.0

        sm.RemoteSvc("charFittingMgr").SaveFitting(
            char_id,
            {"name": "Rifter Fit", "shipTypeID": 587, "fitData": [(484, hi_flag, 1), (3829, med_flag, 1), (519, low_flag, 1)]},
        )
        saved_fits = sm.RemoteSvc("charFittingMgr").GetFittings(char_id)
    finally:
        _unfit_ship_items_to_hangar(
            sm,
            inv_ship,
            inv_hangar,
            dogma_ship,
            ship_id,
            charge_ids=(ammo_id,),
            module_ids=fitted_mod_ids,
        )
        unfit_done = True

    _, attrs_unfitted = sm.RemoteSvc("dogmaIM").MachoBindObject(ship_id, ("GetShipAttributes", (), {}))
    cpu_unfitted = _attr_float(attrs_unfitted, 49, "cpuLoad") or 0.0
    pg_unfitted = _attr_float(attrs_unfitted, 15, "powerLoad") or 0.0
    shield_unfitted = _attr_float(attrs_unfitted, 263, "shieldCapacity") or 0.0

    _try_slash(sm, "/createitem 587 1")
    hull_id, _ = _find_hangar_item(sm, 60003760, 587, exclude_id=ship_id, reverse=False)
    if hull_id:
        sm.RemoteSvc("ship").AssembleShip([hull_id])
        sm.RemoteSvc("repackagingSvc").RepackageItems([(hull_id, 60003760, 4)])

    dogma_increased = bool(
        cpu_after > cpu_before
        and pg_after > pg_before
        and shield_after > shield_before
    )
    unfit_restored = bool(
        unfit_done
        and cpu_unfitted < cpu_after
        and pg_unfitted < pg_after
    )
    passed = bool(
        len(fitted_mod_ids) == 3
        and ammo_id
        and dogma_increased
        and unfit_restored
        and len(saved_fits or []) >= 1
        and bool(hull_id)
    )
    return passed, {
        "hi_mod_id": hi_mod_id,
        "med_mod_id": med_mod_id,
        "low_mod_id": low_mod_id,
        "ammo_id": ammo_id or None,
        "cpu_before": cpu_before,
        "cpu_after": cpu_after,
        "cpu_unfitted": cpu_unfitted,
        "pg_before": pg_before,
        "pg_after": pg_after,
        "pg_unfitted": pg_unfitted,
        "shield_before": shield_before,
        "shield_after": shield_after,
        "shield_unfitted": shield_unfitted,
        "dogma_increased": dogma_increased,
        "unfit_restored": unfit_restored,
        "saved_fittings": len(saved_fits or []),
        "hull_id": hull_id or None,
    }


def _journey_undock_navigate(ctx):
    sm = ctx["sm"]
    ipc = ctx["ipc"]
    _undock_ship(sm)
    beyonce_jita = _get_beyonce(sm, 30000142)
    _assert_ui_rendered(sm, "inflight")
    bm_res = sm.RemoteSvc("accessGroupBookmarkMgr").BookmarkStaticLocation(
        "Jita Planet", 40009077, "Jita I", None
    )
    beyonce_jita.CmdFollowBall(40009077, 1500.0)
    beyonce_jita.CmdOrbit(40009077, 5000.0)
    beyonce_jita.CmdAlignTo(40009077)
    beyonce_jita.CmdSetSpeedFraction(1.0)
    beyonce_jita.CmdStop()
    warp_anim = _warp_animated(sm, beyonce_jita, 40009077)
    beyonce_jita.CmdStop()
    route_sys = [
        (30000142, 50001249, 30000144),
        (30000144, 50002184, 30000139),
        (30000139, 50000547, 30000141),
    ]
    jumped_systems = []
    for cur_sys, gate_id, next_sys in route_sys:
        _wait_view_settled(sm)
        b_cur = _get_beyonce(sm, cur_sys)
        _warp_full(sm, b_cur, gate_id, ipc=ipc)
        _clear_session_timer(sm, ipc=ipc, raise_on_error=False)
        sm.RemoteSvc("beyonce").CmdStargateJump(gate_id)
        _wait_session_attr("solarsystemid2", next_sys, timeout_sec=3.0, raise_on_timeout=True)
        _wait_view_settled(sm)
        actual_sys = int(_live_session_attr("solarsystemid2", 0) or 0)
        if actual_sys != int(next_sys):
            raise RuntimeError(
                "Stargate jump %d landed in %r instead of %r" % (gate_id, actual_sys, next_sys)
            )
        jumped_systems.append(actual_sys)
    for cur_sys, gate_id, next_sys, need_warp in [
        (30000141, 50001004, 30000139, False),
        (30000139, 50000549, 30000144, True),
        (30000144, 50002185, 30000142, True),
    ]:
        _wait_view_settled(sm)
        if need_warp:
            b_cur = _get_beyonce(sm, cur_sys)
            _warp_full(sm, b_cur, gate_id, ipc=ipc)
        _clear_session_timer(sm, ipc=ipc, raise_on_error=False)
        sm.RemoteSvc("beyonce").CmdStargateJump(gate_id)
        _wait_session_attr("solarsystemid2", next_sys, timeout_sec=3.0, raise_on_timeout=True)
        _wait_view_settled(sm)
    beyonce_jita2 = _get_beyonce(sm, 30000142)
    _warp_full(sm, beyonce_jita2, 60003760)
    _ensure_docked_jita(sm, ipc)
    _assert_ui_rendered(sm, "hangar")
    passed = len(jumped_systems) == 3 and bm_res is not None and bool(warp_anim)
    return passed, {
        "jumped_systems": jumped_systems,
        "bookmark_created": bm_res is not None,
        "warp_telemetry": warp_anim,
    }


def _journey_local_chat(ctx):
    sm = ctx["sm"]
    ipc = ctx["ipc"]
    char2_id = ctx["char2_id"]
    sys_chans = sm.RemoteSvc("XmppChatMgr").ResyncSystemChannelAccess(30000142)
    owned_chan = sm.RemoteSvc("XmppChatMgr").CreatePlayerOwnedChannel(
        "SquadChannel", None, "Tactical Channel"
    )
    # V24 XmppChatMgr.CreatePlayerOwnedChannel returns the wire channel ID string directly.
    if isinstance(owned_chan, _STR_TYPES):
        cid_chan = owned_chan.decode("utf-8", "replace") if (bytes is not str and isinstance(owned_chan, bytes)) else str(owned_chan)
    else:
        raw_cid = _get_field(owned_chan, "channelID", "")
        cid_chan = str(raw_cid) if raw_cid else ""
    if not cid_chan:
        raise RuntimeError("CreatePlayerOwnedChannel returned empty channelID: %r" % (owned_chan,))
    sm.RemoteSvc("XmppChatMgr").AddCharacterToChannel(cid_chan, char2_id, 1)
    chat_c2 = _require_ipc_ok(
        ipc,
        {"cmd": "test_chat_with_c2", "channel_id": cid_chan, "msg": "Hello from client 1"},
        context="local_chat",
    )
    passed = sys_chans is not None and bool(chat_c2.get("ok", False))
    return passed, {
        "system_channels": len(sys_chans or []),
        "channel_id": cid_chan,
        "char2_id": char2_id,
        "c2_chat_ok": bool(chat_c2.get("ok", False)),
    }


def _journey_multiplayer_presence(ctx):
    sm = ctx["sm"]
    ipc = ctx["ipc"]
    char_id = ctx["char_id"]
    char2_id = ctx["char2_id"]
    ship_id = int(_live_session_attr("shipid", ctx["primary_ship_id"]) or ctx["primary_ship_id"])
    _undock_ship(sm)
    _require_ipc_ok(ipc, {"cmd": "c2_undock_jita"}, context="multiplayer_presence")
    beyonce_jita, _ = sm.RemoteSvc("beyonce").MachoBindObject(30000142, None)
    beyonce_jita.CmdSetSpeedFraction(0.5)
    c2_vis = _require_ipc_ok(
        ipc,
        {"cmd": "c2_check_ball_and_dock", "target_ball_id": ship_id},
        context="multiplayer_presence",
    )
    beyonce_jita.CmdStop()
    _advance_clock(sm, ipc, 12)
    _dock_station(sm, 60003760, ipc=ipc)
    _try_slash(sm, "/createitem 34 50")
    trit_id, _ = _find_hangar_item(sm, 60003760, 34, reverse=False)
    c2_trade_res = None
    if trit_id:
        t_res = sm.RemoteSvc("trademgr").InitiateTrade(char2_id, 60003760)
        # V24 trademgr.InitiateTrade returns a bound tradeSession proxy whose List() holds tradeContainerID.
        list_fn = getattr(t_res, "List", None)
        if callable(list_fn):
            t_info = list_fn()
            trade_id = _extract_entity_id(t_info, ("tradeContainerID", "tradeID", "id"))
            t_res.AddItem(trit_id)
            t_res.OfferMoney(5000.0)
            t_res.MakeOffer()
        else:
            trade_id = _extract_entity_id(t_res, ("tradeContainerID", "tradeID", "id"))
            sm.RemoteSvc("trademgr").AddItem(trade_id, trit_id)
            sm.RemoteSvc("trademgr").OfferMoney(trade_id, 5000.0)
            sm.RemoteSvc("trademgr").MakeOffer(trade_id)
        c2_trade_res = _require_ipc_ok(
            ipc,
            {"cmd": "c2_complete_trade", "char1_id": char_id, "trade_id": trade_id},
            context="multiplayer_presence",
        )
    passed = bool(
        c2_vis.get("saw_ship", False)
        and trit_id
        and c2_trade_res
        and c2_trade_res.get("ok")
    )
    return passed, {
        "ship_id": ship_id,
        "c2_saw_ship": bool(c2_vis.get("saw_ship", False)),
        "c2_destiny_updates": int(c2_vis.get("updates", 0)),
        "trit_item_id": trit_id or None,
        "trade_ok": bool(c2_trade_res and c2_trade_res.get("ok")),
    }


def _journey_skills_training(ctx):
    sm = ctx["sm"]
    ipc = ctx["ipc"]
    char_id = ctx["char_id"]
    sm.GetService("shipTree")
    # Grant prerequisites (Gunnery V, Science V, Cybernetics V) and reset 3301/3302
    # so they are not already trained; /giveskill <id> 0 un-injects per #1137/#1138,
    # so inject them cleanly at level 0 via PurchaseSkills before SaveSkillQueue.
    for sk_id, lvl in ((3300, 5), (3402, 5), (3411, 5), (3301, 0), (3302, 0)):
        _try_slash(sm, "/giveskill %d %d" % (sk_id, lvl))
    sm.RemoteSvc("skillMgr2").PurchaseSkills([3301, 3302])
    _sleep_ms(150)
    bound_skill, _ = sm.RemoteSvc("skillMgr2").MachoBindObject(char_id, None)
    bound_skill.SaveSkillQueue([(3301, 1), (3302, 1)])
    bound_skill.GetSkillQueue()
    _advance_clock(sm, ipc, 3600)
    skills_after = (
        bound_skill.GetSkills()
        if hasattr(bound_skill, "GetSkills")
        else sm.RemoteSvc("skillMgr2").GetSkills()
    )
    skill_3301_level = _skill_level_in_map(skills_after, 3301)

    free_sp_before_raw = sm.RemoteSvc("skillMgr2").GetFreeSkillPoints()
    free_sp_before = int(free_sp_before_raw) if _is_numeric(free_sp_before_raw) else 0
    _try_slash(sm, "/createitem 40520 1")
    _try_slash(sm, "/createitem 40519 1")
    inj_id, _ = _find_hangar_item(sm, 60003760, 40520, reverse=True)
    if inj_id:
        sm.RemoteSvc("skillMgr2").InjectSkillpoints(inj_id)
    free_sp_after_raw = sm.RemoteSvc("skillMgr2").GetFreeSkillPoints()
    free_sp_after = int(free_sp_after_raw) if _is_numeric(free_sp_after_raw) else free_sp_before
    sp_delta = free_sp_after - free_sp_before

    plan_res = sm.RemoteSvc("skillMgr2").GetSkillChangesForISIS()
    attrs_before = sm.RemoteSvc("skillMgr2").GetAttributes()
    sm.RemoteSvc("skillMgr2").RespecCharacter(20, 22, 21, 18, 18)
    attrs_after = sm.RemoteSvc("skillMgr2").GetAttributes()
    respec_targets = {164: 20, 165: 22, 166: 21, 167: 18, 168: 18}
    respec_ok = False
    if isinstance(attrs_after, dict) and attrs_after:
        in_range = all(
            _attr_float(attrs_after, aid) is not None
            and tgt <= _attr_float(attrs_after, aid) <= tgt + 10
            for aid, tgt in respec_targets.items()
        )
        exact_match = all(
            _attr_float(attrs_after, aid) == float(tgt)
            for aid, tgt in respec_targets.items()
        )
        changed_from_before = (
            not isinstance(attrs_before, dict)
            or any(
                _attr_float(attrs_after, aid) != _attr_float(attrs_before, aid)
                for aid in respec_targets.keys()
            )
        )
        respec_ok = bool(in_range and (exact_match or changed_from_before))

    _clear_implant_slots(sm, slots=(1,), type_ids=(9899,))
    imp_id = _extract_entity_id(_try_slash(sm, "/createitem 9899 1"), ("itemID",))
    if not imp_id:
        imp_id, _ = _find_hangar_item(sm, 60003760, 9899, reverse=False)
    implant_plugged = False
    implant_body_failed = False
    try:
        if imp_id:
            sm.RemoteSvc("dogmaIM").InjectImplant(imp_id)
        implants_after = _extract_implant_types(sm.RemoteSvc("skillMgr2").GetImplants())
        implant_plugged = 9899 in implants_after
    except Exception:
        implant_body_failed = True
        raise
    finally:
        try:
            _clear_implant_slots(sm, slots=(1,), type_ids=(9899,))
        except Exception:
            if not implant_body_failed:
                raise

    passed = bool(
        plan_res is not None
        and skill_3301_level >= 1
        and inj_id
        and sp_delta > 0
        and respec_ok
        and imp_id
        and implant_plugged
    )
    return passed, {
        "skill_3301_level": skill_3301_level,
        "free_sp_before": free_sp_before,
        "free_sp_after": free_sp_after,
        "sp_delta": sp_delta,
        "respec_ok": respec_ok,
        "injector_item_id": inj_id or None,
        "implant_item_id": imp_id or None,
        "implant_plugged": implant_plugged,
        "isis_plan_ok": plan_res is not None,
    }


def _journey_market_trade(ctx):
    sm = ctx["sm"]
    ipc = ctx["ipc"]
    market_tid = 19658
    sell_mkt_id = _extract_entity_id(_try_slash(sm, "/createitem %d 200" % market_tid), ("itemID",))
    if not sell_mkt_id:
        sell_mkt_id, _ = _find_hangar_item(sm, 60003760, market_tid, min_qty=50, reverse=True)
    bal_before_raw = sm.RemoteSvc("account").GetCashBalance(0)
    bal_before = float(bal_before_raw) if _is_numeric(bal_before_raw) else 0.0
    placed_orders = sm.RemoteSvc("marketProxy").PlaceMultiSellOrder(
        [{"stationID": 60003760, "typeID": market_tid, "itemID": sell_mkt_id, "price": 50.0, "quantity": 20}],
        False,
        90,
    )
    bal_after_place_raw = sm.RemoteSvc("account").GetCashBalance(0)
    bal_after_place = float(bal_after_place_raw) if _is_numeric(bal_after_place_raw) else bal_before
    broker_fee_paid = bal_before - bal_after_place

    _advance_clock(sm, ipc, 305)
    orders = sm.RemoteSvc("marketProxy").GetCharOrders()
    sell_orders = [
        o for o in (orders or [])
        if int(_get_field(o, "typeID", 0)) == market_tid and not bool(_get_field(o, "bid", False))
    ]
    target_orders = sell_orders or list(placed_orders or []) or list(orders or [])
    modified_oid = None
    if target_orders:
        modified_oid = int(_get_field(target_orders[-1], "orderID", 0))
        sm.RemoteSvc("marketProxy").ModifyCharOrder(modified_oid, 55.0, False, True, False)
    bal_after_modify_raw = sm.RemoteSvc("account").GetCashBalance(0)
    bal_after_modify = (
        float(bal_after_modify_raw) if _is_numeric(bal_after_modify_raw) else bal_after_place
    )

    _require_ipc_ok(
        ipc,
        {"cmd": "c2_buy_tritanium", "type_id": market_tid, "price": 100.0, "qty": 5},
        context="market_trade",
    )
    bal_after_fill_raw = sm.RemoteSvc("account").GetCashBalance(0)
    bal_after_fill = (
        float(bal_after_fill_raw) if _is_numeric(bal_after_fill_raw) else bal_after_modify
    )
    gross_fill_isk = 55.0 * 5.0
    net_fill_proceeds = bal_after_fill - bal_after_modify
    sales_tax_isk = gross_fill_isk - net_fill_proceeds
    isk_math_ok = bool(
        broker_fee_paid > 0.0
        and 0.0 < net_fill_proceeds <= gross_fill_isk + 0.01
        and -0.01 <= sales_tax_isk <= gross_fill_isk * 0.10 + 0.01
    )

    cancel_ok = False
    order_removed_after_cancel = False
    if modified_oid:
        cancel_res = sm.RemoteSvc("marketProxy").CancelCharOrder(modified_oid, 10000002)
        cancel_ok = cancel_res is not False and cancel_res is not None
        orders_after_cancel = sm.RemoteSvc("marketProxy").GetCharOrders()
        order_removed_after_cancel = not any(
            int(_get_field(o, "orderID", 0) or 0) == int(modified_oid)
            for o in (orders_after_cancel or [])
        )

    txs = sm.RemoteSvc("marketProxy").CharGetTransactions()
    # Same-day UTC trades live in GetNewPriceHistory; GetOldPriceHistory holds strictly pre-today days.
    hist = sm.RemoteSvc("marketProxy").GetNewPriceHistory(market_tid)
    has_mkt_tx = any(int(_get_field(tx, "typeID", 0)) == market_tid for tx in (txs or []))
    passed = bool(
        orders is not None
        and has_mkt_tx
        and hist is not None
        and len(hist) > 0
        and isk_math_ok
        and cancel_ok
        and order_removed_after_cancel
    )
    return passed, {
        "type_id": market_tid,
        "modified_order_id": modified_oid,
        "broker_fee_paid": broker_fee_paid,
        "gross_fill_isk": gross_fill_isk,
        "net_fill_proceeds": net_fill_proceeds,
        "sales_tax_isk": sales_tax_isk,
        "isk_math_ok": isk_math_ok,
        "cancel_ok": cancel_ok,
        "order_removed_after_cancel": order_removed_after_cancel,
        "transactions_count": len(txs or []),
        "history_rows": len(hist or []),
    }


def _journey_contracts(ctx):
    sm = ctx["sm"]
    ipc = ctx["ipc"]
    char_id = ctx["char_id"]
    char2_id = ctx["char2_id"]
    # Server contractProxy.CreateContract escrows each referenced stack in full
    # (parse_item_ids ignores per-tuple qty), so mint three distinct 5-unit stacks.
    it_ex = _extract_entity_id(_try_slash(sm, "/createitem 34 5"), ("itemID",))
    it_auc = _extract_entity_id(_try_slash(sm, "/createitem 34 5"), ("itemID",))
    it_cour = _extract_entity_id(_try_slash(sm, "/createitem 34 5"), ("itemID",))
    if not (it_ex and it_auc and it_cour):
        raise RuntimeError(
            "contracts: /createitem 34 5 failed to mint 3 stacks: ex=%r auc=%r cour=%r"
            % (it_ex, it_auc, it_cour)
        )

    c1_bal_before_raw = sm.RemoteSvc("account").GetCashBalance(0)
    c1_bal_before = float(c1_bal_before_raw) if _is_numeric(c1_bal_before_raw) else 0.0
    c1_trit_before = _count_hangar_type_qty(sm, 60003760, 34)

    c_ex = sm.RemoteSvc("contractProxy").CreateContract(
        1, 0, char2_id, 1440, 1, 60003760, 60003760, 25000.0, 0.0, 0.0, "Item Exchange", "", [(it_ex, 5)]
    )
    c_auc = sm.RemoteSvc("contractProxy").CreateContract(
        2, 0, 0, 1440, 1, 60003760, 60003760, 10000.0, 50000.0, 0.0, "Auction", "", [(it_auc, 5)]
    )
    c_cour = sm.RemoteSvc("contractProxy").CreateContract(
        3, 0, char2_id, 1440, 1, 60003760, 60003760, 0.0, 15000.0, 5000.0, "Courier", "", [(it_cour, 5)]
    )
    # V24 contractProxy.CreateContract returns a list of created contractIDs ([cid]).
    c_ex_id = _extract_entity_id(c_ex, ("contractID", "id"))
    c_auc_id = _extract_entity_id(c_auc, ("contractID", "id"))
    c_cour_id = _extract_entity_id(c_cour, ("contractID", "id"))
    if not (c_ex_id and c_auc_id and c_cour_id):
        raise RuntimeError(
            "CreateContract returned missing contractID(s): ex=%r auc=%r cour=%r"
            % (c_ex, c_auc, c_cour)
        )

    c1_bal_after_create_raw = sm.RemoteSvc("account").GetCashBalance(0)
    c1_bal_after_create = (
        float(c1_bal_after_create_raw) if _is_numeric(c1_bal_after_create_raw) else c1_bal_before
    )
    c1_trit_after_create = _count_hangar_type_qty(sm, 60003760, 34)

    c2_res = _require_ipc_ok(
        ipc,
        {
            "cmd": "c2_process_contracts",
            "c_ex": c_ex_id,
            "c_auc": c_auc_id,
            "c_cour": c_cour_id,
            "char1_id": char_id,
        },
        context="contracts",
    )

    c1_bal_after_complete_raw = sm.RemoteSvc("account").GetCashBalance(0)
    c1_bal_after_complete = (
        float(c1_bal_after_complete_raw)
        if _is_numeric(c1_bal_after_complete_raw)
        else c1_bal_after_create
    )
    c1_trit_after_complete = _count_hangar_type_qty(sm, 60003760, 34)

    items_escrowed = c1_trit_before - c1_trit_after_create
    c1_upfront_cost = c1_bal_before - c1_bal_after_create
    c1_exchange_payout = c1_bal_after_complete - c1_bal_after_create
    c1_courier_returned = c1_trit_after_complete - c1_trit_after_create

    c2_trit_before = c2_res.get("c2_trit_before")
    c2_trit_after = c2_res.get("c2_trit_after")
    c2_bal_before = c2_res.get("c2_bal_before")
    c2_bal_after = c2_res.get("c2_bal_after")
    c2_trit_delta = (
        int(c2_trit_after) - int(c2_trit_before)
        if _is_numeric(c2_trit_before) and _is_numeric(c2_trit_after)
        else None
    )
    c2_bal_delta = (
        float(c2_bal_after) - float(c2_bal_before)
        if _is_numeric(c2_bal_before) and _is_numeric(c2_bal_after)
        else None
    )
    # C2 pays 25,000 (exchange) + 15,000 (auction bid escrow) - 15,000 (courier reward) = -25,000 net.
    # Require all 4 numeric C2 telemetry fields so missing/None telemetry fails closed.
    c2_conservation_ok = bool(
        c2_trit_delta is not None
        and c2_bal_delta is not None
        and c2_trit_delta == 5
        and abs(c2_bal_delta - (-25000.0)) <= 1.0
    )

    escrow_conserved = bool(
        items_escrowed == 15
        and c1_upfront_cost >= 15000.0
        and abs(c1_exchange_payout - 25000.0) <= 1.0
        and c1_courier_returned == 5
        and c2_conservation_ok
    )
    passed = bool(c_ex_id and c_auc_id and c_cour_id and escrow_conserved)
    return passed, {
        "exchange_contract_id": c_ex_id,
        "auction_contract_id": c_auc_id,
        "courier_contract_id": c_cour_id,
        "items_escrowed": items_escrowed,
        "c1_upfront_cost_isk": c1_upfront_cost,
        "c1_exchange_payout_isk": c1_exchange_payout,
        "c1_courier_returned_qty": c1_courier_returned,
        "c2_trit_delta": c2_trit_delta,
        "c2_bal_delta_isk": c2_bal_delta,
        "c2_conservation_ok": c2_conservation_ok,
        "escrow_conserved": escrow_conserved,
    }


def _journey_mining_loop(ctx):
    sm = ctx["sm"]
    ipc = ctx["ipc"]
    primary_ship_id = ctx["primary_ship_id"]
    for sk in (3327, 3328, 3329, 3330, 3331, 3386, 32918):
        _try_slash(sm, "/giveskill %d 5" % sk)
    _try_slash(sm, "/createitem 32880 1")
    _try_slash(sm, "/createitem 483 1")
    venture_id, _ = _find_hangar_item(sm, 60003760, 32880, reverse=True)
    miner_id, _ = _find_hangar_item(sm, 60003760, 483, reverse=True)
    rock_id = 0
    rock_type_id = 0
    mine_rep = None
    ore_id = None
    ore_type_id = 0
    mined_ore_qty = 0
    minerals_before = 0
    minerals_after = 0
    reproc_quotes = None
    reproc_res = None
    body_failed = False
    mining_range_m = 10000.0
    try:
        if venture_id:
            _board_station_ship(sm, venture_id, assemble=True)
            if miner_id:
                inv_v, _ = sm.RemoteSvc("invbroker").MachoBindObject(venture_id, None)
                inv_v.Add(miner_id, 60003760, flag=27)
                dogma_v, _ = sm.RemoteSvc("dogmaIM").MachoBindObject(venture_id, None)
                dogma_v.SetModuleOnline(venture_id, miner_id)
        _undock_ship(sm)
        active_mine_ship = venture_id or primary_ship_id
        bp_mine = getattr(sm.GetService("michelle"), "_Michelle__bp", None)
        # Only accept an asteroid already within Miner I range; otherwise warp to a belt first
        # so we never try to lock a 3 AU asteroid from Jita 4-4 undock (TargetTooFar).
        rock_id, rock_dist = _find_nearest_asteroid(bp_mine, active_mine_ship, max_dist_m=mining_range_m)
        if not rock_id and bp_mine is not None:
            jita_belt_id = 0
            for bid in list(bp_mine.balls.keys()):
                slim_b = bp_mine.GetInvItem(bid)
                if slim_b is not None and int(getattr(slim_b, "groupID", 0) or 0) == 9:
                    jita_belt_id = int(bid)
                    break
            if jita_belt_id:
                b_jita_belt = _get_beyonce(sm, 30000142)
                _warp_full(sm, b_jita_belt, jita_belt_id, ipc=ipc)
                _wait_view_settled(sm)
                bp_mine = getattr(sm.GetService("michelle"), "_Michelle__bp", None)
                rock_id, rock_dist = _find_nearest_asteroid(bp_mine, active_mine_ship, max_dist_m=mining_range_m)
        if not rock_id:
            b_jita_mine = _get_beyonce(sm, 30000142)
            _warp_full(sm, b_jita_mine, 50001249, ipc=ipc)
            _clear_session_timer(sm, ipc=ipc, raise_on_error=False)
            sm.RemoteSvc("beyonce").CmdStargateJump(50001249)
            _wait_session_attr("solarsystemid2", 30000144, timeout_sec=3.0, raise_on_timeout=True)
            b_perim_mine = _get_beyonce(sm, 30000144)
            _ensure_view(sm, "inflight")
            _wait_view_settled(sm)
            bp_perim = getattr(sm.GetService("michelle"), "_Michelle__bp", None)
            belt_id = 40009232
            if bp_perim is not None:
                for bid in list(bp_perim.balls.keys()):
                    slim_b = bp_perim.GetInvItem(bid)
                    if slim_b is not None and int(getattr(slim_b, "groupID", 0) or 0) == 9:
                        belt_id = int(bid)
                        break
            _warp_full(sm, b_perim_mine, belt_id, ipc=ipc)
            _wait_view_settled(sm)
            bp_mine = getattr(sm.GetService("michelle"), "_Michelle__bp", None)
            rock_id, rock_dist = _find_nearest_asteroid(bp_mine, active_mine_ship, max_dist_m=mining_range_m)
            if not rock_id and bp_mine is not None:
                # If the closest rock at the belt landed slightly beyond 10 km, approach it within range.
                near_id, near_dist = _find_nearest_asteroid(bp_mine, active_mine_ship, max_dist_m=150000.0)
                if near_id:
                    approach_secs = max(30, min(180, int(((near_dist or 15000.0) - 8000.0) / 200.0) + 15))
                    b_perim_mine.CmdSetSpeedFraction(1.0)
                    b_perim_mine.CmdFollowBall(near_id, 2500.0)
                    _advance_clock(sm, ipc, approach_secs)
                    b_perim_mine.CmdStop()
                    rock_id, rock_dist = near_id, near_dist
        if not rock_id:
            raise RuntimeError("No asteroid rock found in Jita or Perimeter belt")
        if bp_mine is not None:
            slim_rock = bp_mine.GetInvItem(rock_id)
            if slim_rock is not None:
                rock_type_id = int(getattr(slim_rock, "typeID", 0) or 0)
        sm.RemoteSvc("dogmaIM").AddTarget(rock_id)
        # Allow async server target lock (lock_time_ms) to complete before activating Miner I.
        _advance_clock(sm, ipc, 6)
        _sleep_ms(150)
        if venture_id and miner_id:
            dogma_mine, _ = sm.RemoteSvc("dogmaIM").MachoBindObject(venture_id, None)
            mine_rep = dogma_mine.Activate(miner_id, "mining", rock_id)
        for cycle_idx in range(4):
            _advance_clock(sm, ipc, 65)
            _, ship_hold_now = sm.RemoteSvc("invbroker").MachoBindObject(
                active_mine_ship, ("List", (), {})
            )
            cur_mined = sum(
                _item_qty(it) for it in (ship_hold_now or []) if _is_ore_item(it, rock_type_id)
            )
            if cur_mined >= 100:
                mined_ore_qty = cur_mined
                break
            mined_ore_qty = cur_mined
            if cycle_idx < 3 and venture_id and miner_id and mine_rep is not None:
                try:
                    dogma_mine, _ = sm.RemoteSvc("dogmaIM").MachoBindObject(venture_id, None)
                    dogma_mine.Activate(miner_id, "mining", rock_id)
                except Exception:
                    pass
        if venture_id and miner_id and mine_rep is not None:
            dogma_mine, _ = sm.RemoteSvc("dogmaIM").MachoBindObject(venture_id, None)
            dogma_mine.Deactivate(miner_id)
        if int(_live_session_attr("solarsystemid2", 30000142) or 30000142) == 30000144:
            b_perim_ret = _get_beyonce(sm, 30000144)
            _warp_full(sm, b_perim_ret, 50002185, ipc=ipc)
            _clear_session_timer(sm, ipc=ipc, raise_on_error=False)
            sm.RemoteSvc("beyonce").CmdStargateJump(50002185)
            _wait_session_attr("solarsystemid2", 30000142, timeout_sec=3.0, raise_on_timeout=True)
            _ensure_view(sm, "inflight")
            _wait_view_settled(sm)
        b_jita_ret = _get_beyonce(sm, 30000142)
        _warp_full(sm, b_jita_ret, 60003760, ipc=ipc)
        _dock_station(sm, 60003760, ipc=ipc)
        moved_ore_ids = []
        moved_ore_types = set()
        if active_mine_ship:
            inv_hangar, _ = sm.RemoteSvc("invbroker").MachoBindObject(60003760, None)
            _, ship_ore_items = sm.RemoteSvc("invbroker").MachoBindObject(
                active_mine_ship, ("List", (), {})
            )
            ship_ore_qty = 0
            for it in (ship_ore_items or []):
                if _is_ore_item(it, rock_type_id):
                    iid = int(_get_field(it, "itemID", 0) or 0)
                    tid = int(_get_field(it, "typeID", 0) or 0)
                    qty = _item_qty(it)
                    if iid and qty > 0:
                        ship_ore_qty += qty
                        inv_hangar.Add(iid, active_mine_ship)
                        moved_ore_ids.append(iid)
                        if tid:
                            moved_ore_types.add(tid)
            if ship_ore_qty > mined_ore_qty:
                mined_ore_qty = ship_ore_qty
        if mined_ore_qty <= 0 or not moved_ore_ids:
            raise RuntimeError(
                "Mining cycle yielded 0 ore in ship hold (rock_id=%d, rock_type_id=%d)"
                % (rock_id, rock_type_id)
            )
        minerals_before = _sum_hangar_minerals(sm, 60003760)
        _, inv_ore = sm.RemoteSvc("invbroker").MachoBindObject(60003760, ("List", (), {}))
        for it in (inv_ore or []):
            iid = int(_get_field(it, "itemID", 0) or 0)
            tid = int(_get_field(it, "typeID", 0) or 0)
            qty = _item_qty(it)
            if (iid in moved_ore_ids or tid in moved_ore_types or _is_ore_item(it, rock_type_id)) and qty >= 100:
                ore_id = iid
                ore_type_id = tid
                break
        if not ore_id:
            raise RuntimeError(
                "Mined ore (qty=%d, rock_type_id=%d) did not reach reprocessing portion size 100 in hangar"
                % (mined_ore_qty, rock_type_id)
            )
        reproc_svc, _ = sm.RemoteSvc("reprocessingSvc").MachoBindObject(60003760, None)
        reproc_quotes = reproc_svc.GetQuotes([ore_id], 60003760)
        reproc_res = reproc_svc.Reprocess([ore_id], 60003760)
        minerals_after = _sum_hangar_minerals(sm, 60003760)
    except Exception:
        body_failed = True
        raise
    finally:
        cleanup_errors = []
        try:
            if int(_live_session_attr("solarsystemid2", 30000142) or 30000142) == 30000144:
                b_perim_ret = _get_beyonce(sm, 30000144)
                _warp_full(sm, b_perim_ret, 50002185, ipc=ipc)
                _clear_session_timer(sm, ipc=ipc, raise_on_error=False)
                sm.RemoteSvc("beyonce").CmdStargateJump(50002185)
                _wait_session_attr("solarsystemid2", 30000142, timeout_sec=3.0, raise_on_timeout=True)
                _ensure_view(sm, "inflight")
                _wait_view_settled(sm)
            if int(_live_session_attr("stationid", 0) or 0) != 60003760:
                if not int(_live_session_attr("stationid", 0) or 0):
                    b_jita_ret = _get_beyonce(sm, 30000142)
                    _warp_full(sm, b_jita_ret, 60003760, ipc=ipc)
                    _dock_station(sm, 60003760, ipc=ipc)
        except Exception as exc:
            cleanup_errors.append("return_to_jita: %s" % exc)
        try:
            _ensure_docked_jita(sm, ipc)
        except Exception as exc:
            cleanup_errors.append("ensure_docked_jita: %s" % exc)
        try:
            _ensure_home_ship(sm, primary_ship_id, ipc=ipc)
        except Exception as exc:
            cleanup_errors.append("ensure_home_ship: %s" % exc)
        if not body_failed and cleanup_errors:
            raise RuntimeError("mining_loop cleanup failed: %s" % "; ".join(cleanup_errors))
    minerals_delta = minerals_after - minerals_before
    passed = bool(
        venture_id
        and miner_id
        and rock_id
        and mine_rep is not None
        and mined_ore_qty > 0
        and ore_id
        and reproc_quotes is not None
        and reproc_res is not None
        and minerals_delta > 0
    )
    return passed, {
        "venture_id": venture_id or None,
        "miner_id": miner_id or None,
        "rock_id": rock_id or None,
        "rock_type_id": rock_type_id or None,
        "ore_id": ore_id or None,
        "ore_type_id": ore_type_id or None,
        "mined_ore_qty": mined_ore_qty,
        "minerals_before": minerals_before,
        "minerals_after": minerals_after,
        "minerals_delta": minerals_delta,
        "reprocess_ok": reproc_res is not None,
    }


def _find_wreck_in_ballpark(bp, ship_id, rat_id):
    if bp is None:
        return 0
    for bid in list(getattr(bp, "balls", {}).keys()):
        bid_i = int(bid)
        if bid_i == int(ship_id) or bid_i == int(rat_id):
            continue
        slim = bp.GetInvItem(bid)
        if slim is None:
            continue
        gid = int(getattr(slim, "groupID", 0) or 0)
        tid = int(getattr(slim, "typeID", 0) or 0)
        if gid == 186 or tid == 26573:
            return bid_i
    return 0


def _journey_pve_combat(ctx):
    sm = ctx["sm"]
    ipc = ctx["ipc"]
    ship_id = int(_live_session_attr("shipid", ctx["primary_ship_id"]) or ctx["primary_ship_id"])
    for sk_pve in (3300, 3302, 3318, 3327, 3329):
        _try_slash(sm, "/giveskill %d 5" % sk_pve)
    _, ship_fitted = sm.RemoteSvc("invbroker").MachoBindObject(ship_id, ("List", (), {}))
    occupied_hi = set()
    existing_turrets = []
    for it in (ship_fitted or []):
        flg = _get_field(it, "flagID", None)
        if flg is None:
            flg = _get_field(it, "flag", 0)
        flg_i = int(flg or 0)
        if 27 <= flg_i <= 34:
            occupied_hi.add(flg_i)
            tid = int(_get_field(it, "typeID", 0) or 0)
            if tid in (484, 2873, 2889):
                existing_turrets.append((int(_get_field(it, "itemID", 0) or 0), flg_i))

    free_hi_flags = [f for f in (27, 28, 29) if f not in occupied_hi]
    inv_ship_dock, _ = sm.RemoteSvc("invbroker").MachoBindObject(ship_id, None)
    dogma_dock, _ = sm.RemoteSvc("dogmaIM").MachoBindObject(ship_id, None)
    fitted_turrets = []
    temp_fitted_module_ids = []
    temp_fitted_charge_ids = []
    for slot_flag in free_hi_flags[:2]:
        gun_id = _extract_entity_id(_try_slash(sm, "/createitem 484 1"), ("itemID",))
        if not gun_id:
            gun_id, _ = _find_hangar_item(sm, 60003760, 484, reverse=True)
        ammo_id = _extract_entity_id(_try_slash(sm, "/createitem 178 200"), ("itemID",))
        if not ammo_id:
            ammo_id, _ = _find_hangar_item(sm, 60003760, 178, reverse=True)
        if gun_id:
            inv_ship_dock.Add(gun_id, 60003760, flag=slot_flag)
            dogma_dock.SetModuleOnline(ship_id, gun_id)
            if ammo_id:
                inv_ship_dock.Add(ammo_id, 60003760, flag=slot_flag)
            fitted_turrets.append((gun_id, slot_flag))
            temp_fitted_module_ids.append(gun_id)
            if ammo_id:
                temp_fitted_charge_ids.append(ammo_id)
    if not fitted_turrets and existing_turrets:
        for gun_id, slot_flag in existing_turrets[:2]:
            ammo_id = _extract_entity_id(_try_slash(sm, "/createitem 178 200"), ("itemID",))
            if ammo_id:
                inv_ship_dock.Add(ammo_id, 60003760, flag=slot_flag)
                temp_fitted_charge_ids.append(ammo_id)
            dogma_dock.SetModuleOnline(ship_id, gun_id)
            fitted_turrets.append((gun_id, slot_flag))
    if not fitted_turrets:
        raise RuntimeError("pve_combat could not fit or locate any turret on ship %d" % ship_id)

    bal_before_raw = sm.RemoteSvc("account").GetCashBalance(0)
    bal_before = float(bal_before_raw) if _is_numeric(bal_before_raw) else 0.0
    _undock_ship(sm)
    rat_id = 0
    rat_seen_in_ballpark = False
    rat_destroyed = False
    wreck_id = 0
    looted_count = 0
    bounty_delta = 0.0
    combat_rounds = 0
    body_failed = False
    try:
        # Spawn real Guristas frigate pirate (16997 Pithi Invader: bounty=4875 ISK, wreck=26573, loot=15331).
        rat_rep = _try_slash(sm, "/spawnnpc 16997")
        rat_id = int(
            _get_field(rat_rep, "npcID", _get_field(rat_rep, "ballID", _get_field(rat_rep, "itemID", 0))) or 0
        )
        if rat_id <= 0:
            raise RuntimeError("Failed to spawn PvE NPC rat (rep=%r)" % (rat_rep,))
        sm.RemoteSvc("dogmaIM").AddTarget(rat_id)
        _advance_clock(sm, ipc, 6)
        _sleep_ms(150)

        def _get_pve_bp():
            michelle = sm.GetService("michelle")
            if michelle is None:
                return None
            bp_obj = getattr(michelle, "_Michelle__bp", None)
            if bp_obj is not None:
                return bp_obj
            if hasattr(michelle, "GetBallpark"):
                try:
                    return michelle.GetBallpark()
                except Exception:
                    return None
            return None

        # Wait for rat_id to materialize in michelle's ballpark BEFORE firing turrets so
        # a fast 1-volley kill cannot race ahead of delayed AddBalls2 delivery.
        bp_pve = None
        for _mat_poll in range(20):
            bp_pve = _get_pve_bp()
            balls_pre = getattr(bp_pve, "balls", None) if bp_pve is not None else None
            if bp_pve is not None and balls_pre is not None and rat_id in balls_pre:
                rat_seen_in_ballpark = True
                break
            _sleep_ms(100)
        if not rat_seen_in_ballpark:
            raise RuntimeError(
                "PvE NPC rat %d never appeared in client ballpark before firing turrets"
                % (rat_id,)
            )
        rat_dist = _ball_surface_distance_m(bp_pve, ship_id, rat_id)
        if rat_dist is not None and rat_dist > 4000.0:
            b_pve = _get_beyonce(sm, 30000142)
            b_pve.CmdSetSpeedFraction(1.0)
            b_pve.CmdFollowBall(rat_id, 2000.0)
            _advance_clock(sm, ipc, 12)
        dogma_space, _ = sm.RemoteSvc("dogmaIM").MachoBindObject(ship_id, None)
        for gun_id, _slot_flag in fitted_turrets:
            dogma_space.Activate(gun_id, "projectileFired", rat_id)

        for rnd in range(15):
            combat_rounds = rnd + 1
            _advance_clock(sm, ipc, 6)
            _sleep_ms(80)
            bp_pve = _get_pve_bp()
            if bp_pve is None:
                # Transient None ballpark must never be misread as rat destruction.
                continue
            balls_now = getattr(bp_pve, "balls", None)
            if balls_now is None:
                continue
            if rat_id in balls_now:
                for gun_id, _slot_flag in fitted_turrets:
                    try:
                        dogma_space.Activate(gun_id, "projectileFired", rat_id)
                    except Exception:
                        pass
            elif rat_seen_in_ballpark and bp_pve is not None:
                rat_destroyed = True
                wreck_id = _find_wreck_in_ballpark(bp_pve, ship_id, rat_id)
                if wreck_id > 0:
                    break
        for gun_id, _slot_flag in fitted_turrets:
            try:
                dogma_space.Deactivate(gun_id)
            except Exception:
                pass
        if not rat_destroyed:
            raise RuntimeError("PvE NPC rat %d survived %d turret rounds" % (rat_id, combat_rounds))
        if wreck_id <= 0:
            bp_pve = _get_pve_bp()
            wreck_id = _find_wreck_in_ballpark(bp_pve, ship_id, rat_id)
        if wreck_id > 0:
            bp_pve = _get_pve_bp()
            wreck_dist = _ball_surface_distance_m(bp_pve, ship_id, wreck_id)
            if wreck_dist is not None and wreck_dist > 2500.0:
                b_pve = _get_beyonce(sm, 30000142)
                b_pve.CmdSetSpeedFraction(1.0)
                b_pve.CmdFollowBall(wreck_id, 1500.0)
                _advance_clock(sm, ipc, 20)
                b_pve.CmdStop()
            _, wreck_items = sm.RemoteSvc("invbroker").MachoBindObject(wreck_id, ("List", (), {}))
            inv_ship_loot, _ = sm.RemoteSvc("invbroker").MachoBindObject(ship_id, None)
            for wit in (wreck_items or []):
                wid_item = int(_get_field(wit, "itemID", 0) or 0)
                if wid_item > 0:
                    inv_ship_loot.Add(wid_item, wreck_id, flag=5)
                    looted_count += 1
        # NPC bounties flush asynchronously on the 1 Hz background cluster_tick once
        # the 20-minute (1200s) window elapses. If bounty_tick_next_flush_unix was not
        # yet initialized, the first 1 Hz tick schedules now_unix + 1200, so a second
        # +1205s advance + 1 Hz poll window flushes it deterministically.
        def _poll_bounty_balance(max_polls=18, interval_ms=200):
            latest = bal_before
            for _ in range(max_polls):
                _sleep_ms(interval_ms)
                raw = sm.RemoteSvc("account").GetCashBalance(0)
                if _is_numeric(raw):
                    latest = float(raw)
                    if latest > bal_before:
                        return latest
            return latest

        _advance_clock(sm, ipc, 1205)
        bal_after = _poll_bounty_balance(max_polls=18, interval_ms=200)
        if bal_after <= bal_before:
            _advance_clock(sm, ipc, 1205)
            bal_after = _poll_bounty_balance(max_polls=18, interval_ms=200)
        bounty_delta = bal_after - bal_before
    except Exception:
        body_failed = True
        if rat_id > 0 and not rat_destroyed:
            _try_slash(sm, "/despawn %d" % rat_id)
        raise
    finally:
        cleanup_errors = []
        try:
            _dock_station(sm, 60003760, ipc=ipc)
        except Exception as exc:
            cleanup_errors.append("dock_station: %s" % exc)
        if temp_fitted_charge_ids or temp_fitted_module_ids:
            try:
                inv_ship_cln, _ = sm.RemoteSvc("invbroker").MachoBindObject(ship_id, None)
                inv_h_cln, _ = sm.RemoteSvc("invbroker").MachoBindObject(60003760, None)
                dogma_cln, _ = sm.RemoteSvc("dogmaIM").MachoBindObject(ship_id, None)
                _unfit_ship_items_to_hangar(
                    sm,
                    inv_ship_cln,
                    inv_h_cln,
                    dogma_cln,
                    ship_id,
                    charge_ids=temp_fitted_charge_ids,
                    module_ids=temp_fitted_module_ids,
                )
            except Exception as exc:
                cleanup_errors.append("unfit_turrets: %s" % exc)
        if not body_failed and cleanup_errors:
            raise RuntimeError("pve_combat cleanup failed: %s" % "; ".join(cleanup_errors))
    passed = bool(
        rat_id > 0
        and rat_destroyed
        and wreck_id > 0
        and looted_count >= 1
        and bounty_delta > 0.0
    )
    return passed, {
        "ship_id": ship_id,
        "npc_id": rat_id,
        "turrets_fitted": len(fitted_turrets),
        "combat_rounds": combat_rounds,
        "rat_seen_in_ballpark": rat_seen_in_ballpark,
        "rat_destroyed": rat_destroyed,
        "wreck_id": wreck_id or None,
        "looted_items": looted_count,
        "bounty_delta_isk": bounty_delta,
    }


def _journey_missions(ctx):
    sm = ctx["sm"]
    ipc = ctx["ipc"]
    agents_rows = sm.RemoteSvc("agentMgr").GetAgents()
    sec_ag_id = None
    sec_ag_station_id = 0
    sec_ag_sys_id = 0

    def _agent_sys(row):
        # V24 agentMgr.GetAgents rowset uses lowercase `solarsystemID` (agents.pyj:110-117).
        val = _get_field(row, "solarsystemID", None)
        if val is None:
            val = _get_field(row, "solarSystemID", 0)
        return int(val or 0)

    non_requestable_types = (4, 6, 7, 9, 11)
    for r in (agents_rows or []):
        ag_type = int(_get_field(r, "agentTypeID", 2) or 2)
        ag_sys = _agent_sys(r)
        ag_station = int(_get_field(r, "stationID", 0) or 0)
        if (
            int(_get_field(r, "level", 0) or 0) == 1
            and ag_sys == 30000142
            and ag_type not in non_requestable_types
        ):
            sec_ag_id = int(_get_field(r, "agentID", 0))
            sec_ag_station_id = ag_station or (60015169 if sec_ag_id == 3020034 else 0)
            sec_ag_sys_id = ag_sys
            break
    if not sec_ag_id and agents_rows:
        fallback_row = next(
            (
                r for r in agents_rows
                if int(_get_field(r, "agentTypeID", 2) or 2) not in non_requestable_types
            ),
            agents_rows[0],
        )
        sec_ag_id = int(_get_field(fallback_row, "agentID", 0))
        sec_ag_station_id = int(_get_field(fallback_row, "stationID", 0) or (60015169 if sec_ag_id == 3020034 else 0))
        sec_ag_sys_id = _agent_sys(fallback_row)
    ag_action = None
    lp_offers = None
    moved_ag_station = False
    body_failed = False
    try:
        if sec_ag_station_id and sec_ag_station_id != 60003760 and sec_ag_sys_id == 30000142:
            _undock_ship(sm, ipc=ipc)
            moved_ag_station = True
            b_ag = _get_beyonce(sm, 30000142)
            _warp_full(sm, b_ag, sec_ag_station_id, ipc=ipc)
            _dock_station(sm, sec_ag_station_id, ipc=ipc)
        if sec_ag_id:
            bound_ag, _ = sm.RemoteSvc("agentMgr").MachoBindObject(sec_ag_id, None)
            ag_action = bound_ag.DoAction(2)
        lp_offers = sm.RemoteSvc("LPStoreMgr").GetAvailableOffersFromCorp(1000035)
    except Exception:
        body_failed = True
        raise
    finally:
        if moved_ag_station:
            cleanup_errors = []
            try:
                if int(_live_session_attr("stationid", 0) or 0) != 60003760:
                    if int(_live_session_attr("stationid", 0) or 0):
                        _undock_ship(sm, ipc=ipc)
                    b_ag_ret = _get_beyonce(sm, 30000142)
                    _warp_full(sm, b_ag_ret, 60003760, ipc=ipc)
                    _dock_station(sm, 60003760, ipc=ipc)
            except Exception as exc:
                cleanup_errors.append("return_to_jita: %s" % exc)
            try:
                _ensure_docked_jita(sm, ipc)
            except Exception as exc:
                cleanup_errors.append("ensure_docked_jita: %s" % exc)
            if not body_failed and cleanup_errors:
                raise RuntimeError("missions cleanup failed: %s" % "; ".join(cleanup_errors))
    passed = bool(agents_rows and len(agents_rows) > 0 and sec_ag_id and ag_action is not None and lp_offers is not None)
    return passed, {
        "agents_count": len(agents_rows or []),
        "agent_id": sec_ag_id,
        "agent_station_id": sec_ag_station_id,
        "lp_offers_count": len(lp_offers or []),
    }


def _journey_exploration(ctx):
    sm = ctx["sm"]
    ipc = ctx["ipc"]
    ship_id = int(_live_session_attr("shipid", ctx["primary_ship_id"]) or ctx["primary_ship_id"])
    for sk_exp in (3402, 3412, 3413, 3426, 3432, 13278, 21718, 25810, 25811, 25812):
        _try_slash(sm, "/giveskill %d 5" % sk_exp)
    da_id = _extract_entity_id(_try_slash(sm, "/createitem 22175 1"), ("itemID",))
    launcher_id = _extract_entity_id(_try_slash(sm, "/createitem 17938 1"), ("itemID",))
    probe_id = _extract_entity_id(_try_slash(sm, "/createitem 30013 8"), ("itemID",))
    if not (da_id and launcher_id and probe_id):
        if not da_id:
            da_id, _ = _find_hangar_item(sm, 60003760, 22175, reverse=True)
        if not launcher_id:
            launcher_id, _ = _find_hangar_item(sm, 60003760, 17938, reverse=True)
        if not probe_id:
            probe_id, _ = _find_hangar_item(sm, 60003760, 30013, min_qty=8, reverse=True)
    # Pick unoccupied Med/High slot flags so we never collide with starter HiSlot0 (27).
    _, ship_fitted = sm.RemoteSvc("invbroker").MachoBindObject(ship_id, ("List", (), {}))
    occupied_flags = set()
    for it in (ship_fitted or []):
        flg = _get_field(it, "flagID", None)
        if flg is None:
            flg = _get_field(it, "flag", 0)
        if flg:
            occupied_flags.add(int(flg))
    med_flag = next((f for f in range(19, 27) if f not in occupied_flags), 19)
    hi_flag = next((f for f in range(27, 35) if f not in occupied_flags), 27)
    inv_ship_exp, _ = sm.RemoteSvc("invbroker").MachoBindObject(ship_id, None)
    if da_id:
        inv_ship_exp.Add(da_id, 60003760, flag=med_flag)
    if launcher_id:
        inv_ship_exp.Add(launcher_id, 60003760, flag=hi_flag)
    if probe_id:
        inv_ship_exp.Add(probe_id, 60003760, flag=hi_flag)
    if launcher_id:
        dogma_dock_exp, _ = sm.RemoteSvc("dogmaIM").MachoBindObject(ship_id, None)
        dogma_dock_exp.SetModuleOnline(ship_id, launcher_id)
    _undock_ship(sm)
    dscan_res = sm.RemoteSvc("scanSvc").ConeScan(360.0, 21474836475000.0, [1.0, 0.0, 0.0])
    dogma_exp, _ = sm.RemoteSvc("dogmaIM").MachoBindObject(ship_id, None)
    launch_rep = dogma_exp.Activate(launcher_id, "default")
    probe_pids = list(_get_field(launch_rep, "probeIDs", []) or [])
    sm.RemoteSvc("scanMgr").RequestScans(
        {int(pid): {"pos": (-32000000.0, 28000000.0, -10000000.0), "scanRangeAU": 0.25} for pid in probe_pids},
        1,
    )
    _advance_clock(sm, ipc, 15)
    scan_res = sm.RemoteSvc("scanMgr").RequestScans()
    beyonce_exp = _get_beyonce(sm, 30000142)
    _warp_full(sm, beyonce_exp, "DAT-30000142", stuff_type="scan")
    _wait_view_settled(sm)
    bp_exp = getattr(sm.GetService("michelle"), "_Michelle__bp", None)
    if bp_exp is None and hasattr(sm.GetService("michelle"), "GetBallpark"):
        try:
            bp_exp = sm.GetService("michelle").GetBallpark()
        except Exception:
            bp_exp = None
    can_id, can_dist = _find_hackable_container_in_ballpark(bp_exp, ship_id)
    if not can_id:
        raise RuntimeError("No live hackable container found in ballpark at DAT-30000142")
    if can_dist is not None and can_dist > 4500.0:
        approach_secs = max(10, min(120, int((can_dist - 2500.0) / 250.0) + 10))
        if hasattr(beyonce_exp, "CmdSetSpeedFraction"):
            beyonce_exp.CmdSetSpeedFraction(1.0)
        if hasattr(beyonce_exp, "CmdFollowBall"):
            beyonce_exp.CmdFollowBall(can_id, 2000.0)
        _advance_clock(sm, ipc, approach_secs)
        if hasattr(beyonce_exp, "CmdStop"):
            beyonce_exp.CmdStop()
    hack_res = sm.RemoteSvc("hackingMgr").StartNewGameInstance(can_id)
    sm.RemoteSvc("hackingMgr").ClickedOnTile(1)
    _advance_clock(sm, ipc, 5)
    _warp_full(sm, beyonce_exp, 60003760)
    _dock_station(sm, 60003760, ipc=ipc)
    passed = bool(dscan_res is not None and len(probe_pids) > 0 and scan_res is not None and can_id > 0 and hack_res is not None)
    return passed, {
        "dscan_count": len(dscan_res) if isinstance(dscan_res, (list, tuple)) else 1,
        "probes_launched": len(probe_pids),
        "scan_results": len(scan_res) if isinstance(scan_res, (list, tuple)) else 1,
        "container_id": can_id,
        "hacking_ok": hack_res is not None,
    }


def _journey_wormholes_filaments(ctx):
    sm = ctx["sm"]
    ipc = ctx["ipc"]
    cfg = ctx["cfg"]
    char_id = ctx["char_id"]
    ship_id = int(_live_session_attr("shipid", ctx["primary_ship_id"]) or ctx["primary_ship_id"])
    nj_id = _extract_entity_id(_try_slash(sm, "/createitem 53977 1"), ("itemID",))
    aby_id = _extract_entity_id(_try_slash(sm, "/createitem 56131 3"), ("itemID",))
    if not (nj_id and aby_id):
        if not nj_id:
            nj_id, _ = _find_hangar_item(sm, 60003760, 53977, reverse=True)
        if not aby_id:
            aby_id, _ = _find_hangar_item(sm, 60003760, 56131, reverse=True)
    if nj_id or aby_id:
        inv_ship_fil, _ = sm.RemoteSvc("invbroker").MachoBindObject(ship_id, None)
        # Explicit flag=5 (InventoryFlag::Cargo) so ActivateRandomJumpFilament finds the filament in Cargo.
        if nj_id:
            inv_ship_fil.Add(nj_id, 60003760, flag=5)
        if aby_id:
            inv_ship_fil.Add(aby_id, 60003760, flag=5)
    # Re-resolve live Cargo itemIDs AFTER Add because stacking into an existing filament stack
    # (e.g. starter ship Cargo 5x 53977 -> 6x on existing itemID) consumes the newly created itemID.
    nj_id = _find_ship_cargo_item_id(sm, ship_id, 53977, fallback_id=nj_id)
    aby_id = _find_ship_cargo_item_id(sm, ship_id, 56131, fallback_id=aby_id)
    dest_sys = 30000142
    aby_ent = None
    fil_res = None
    body_failed = False
    try:
        _undock_ship(sm, ipc=ipc)
        _trace(cfg, "j15 undocked")
        beyonce_jita = _get_beyonce(sm, 30000142)
        _warp_full(sm, beyonce_jita, 40009082, ipc=ipc)
        _clear_session_timer(sm, ipc=ipc, raise_on_error=False)
        _advance_clock(sm, ipc, 65)
        fid_wh = int(_extract_id(sm.RemoteSvc("fleetMgr").CreateFleet()))
        fl_wh, _ = sm.RemoteSvc("fleetObjectHandler").MachoBindObject(fid_wh, None)
        sm.GetService("fleet").fleet = fl_wh
        _trace(cfg, "j15 calling AbyssalEntranceDeployment")
        aby_ent = sm.RemoteSvc("abyssalMgr").AbyssalEntranceDeployment(aby_id)
        trace_id = int(_get_field(aby_ent, "traceBallID", _extract_id(aby_ent)))
        _wait_view_settled(sm)
        _trace(cfg, "j15 calling AbyssalEntranceGateActivation(%d)" % trace_id)
        enter_rep = sm.RemoteSvc("abyssalMgr").AbyssalEntranceGateActivation(trace_id)
        pocket_id = int(_get_field(enter_rep, "pocketID", _extract_id(enter_rep)))
        target_aby_sys = int(_get_field(enter_rep, "solarSystemID", 32000001) or 32000001)
        room_npcs = list(_get_field(enter_rep, "npcBallIDs", []) or [])
        for npc_bid in room_npcs:
            _try_slash(sm, "/despawn %d" % int(npc_bid), target_solar_system_id=target_aby_sys)
        room_npcs = []
        _trace(cfg, "j15 waiting abyss session %d" % target_aby_sys)
        _wait_session_attr("solarsystemid2", target_aby_sys, timeout_sec=5.0, raise_on_timeout=True)
        _sync_quasar_gateway(sm, char_id)
        _wait_view_settled(sm)
        _trace(cfg, "j15 calling ClientIsReady")
        sm.RemoteSvc("abyssalMgr").ClientIsReady()
        beyonce_rm = _get_beyonce(sm, target_aby_sys)
        for rm in (1, 2, 3):
            for npc_bid in room_npcs:
                _try_slash(sm, "/despawn %d" % int(npc_bid), target_solar_system_id=target_aby_sys)
            _try_slash(sm, "/heal")
            gate_id = 1895000000 + pocket_id * 10 + rm
            for _ in range(3):
                beyonce_rm.CmdSetSpeedFraction(1.0)
                beyonce_rm.CmdFollowBall(gate_id, 500.0)
                _advance_clock(sm, ipc, 220)
                try:
                    _trace(cfg, "j15 room %d gate %d" % (rm, gate_id))
                    if rm < 3:
                        gate_rep = sm.RemoteSvc("abyssalMgr").AbyssalGateActivation(gate_id)
                        room_npcs = list(_get_field(gate_rep, "npcBallIDs", []) or [])
                    else:
                        _wait_view_settled(sm)
                        sm.RemoteSvc("abyssalMgr").AbyssalEndGateActivation(gate_id)
                    break
                except Exception as exc:
                    if "GateOutOfRange" not in str(exc):
                        raise
                    _try_slash(sm, "/heal")
        _trace(cfg, "j15 waiting return jita")
        _wait_session_attr("solarsystemid2", 30000142, timeout_sec=5.0, raise_on_timeout=True)
        _sync_quasar_gateway(sm, char_id)
        _wait_view_settled(sm)
        _clear_session_timer(sm, ipc=ipc, raise_on_error=False)
        _advance_clock(sm, ipc, 65)
        _trace(cfg, "j15 calling ActivateRandomJumpFilament(%d)" % nj_id)
        fil_res = sm.RemoteSvc("randomJumpMgr").ActivateRandomJumpFilament(nj_id)
        dest_sys = int(_get_field(fil_res, "solarSystemID", _live_session_attr("solarsystemid2", 30000142)) or 30000142)
        _wait_session_attr("solarsystemid2", dest_sys, timeout_sec=5.0, raise_on_timeout=True)
        _wait_view_settled(sm)
    except Exception:
        body_failed = True
        raise
    finally:
        cleanup_errors = []
        try:
            _leave_active_fleet(sm)
        except Exception as exc:
            cleanup_errors.append("leave_fleet: %s" % exc)
        try:
            _clear_session_timer(sm, ipc=ipc, raise_on_error=False)
        except Exception as exc:
            cleanup_errors.append("clear_session_timer: %s" % exc)
        try:
            if int(_live_session_attr("solarsystemid2", 30000142) or 30000142) != 30000142:
                _try_slash(sm, "/tr 60003760", ipc=ipc)
                _wait_session_attr("solarsystemid2", 30000142, timeout_sec=5.0, raise_on_timeout=True)
                _wait_view_settled(sm)
            elif not _live_session_attr("stationid", None):
                beyonce_jita2 = _get_beyonce(sm, 30000142)
                _warp_full(sm, beyonce_jita2, 60003760, ipc=ipc)
        except Exception as exc:
            cleanup_errors.append("return_to_jita: %s" % exc)
        try:
            _ensure_docked_jita(sm, ipc)
        except Exception as exc:
            cleanup_errors.append("ensure_docked_jita: %s" % exc)
        if not body_failed and cleanup_errors:
            raise RuntimeError("wormholes_filaments cleanup failed: %s" % "; ".join(cleanup_errors))
    passed = bool(fil_res and aby_ent)
    return passed, {
        "needlejack_dest_sys": dest_sys,
        "abyssal_deployed": aby_ent is not None,
    }


def _journey_ship_loss(ctx):
    sm = ctx["sm"]
    ipc = ctx["ipc"]
    primary_ship_id = ctx["primary_ship_id"]
    _try_slash(sm, "/giveskill 3327 5")
    _try_slash(sm, "/giveskill 3329 5")
    _try_slash(sm, "/createitem 587 1")
    sac_ship, _ = _find_hangar_item(sm, 60003760, 587, exclude_id=primary_ship_id, reverse=True)
    if sac_ship:
        _board_station_ship(sm, sac_ship, assemble=True)
    curr_ship = int(_live_session_attr("shipid", sac_ship or primary_ship_id) or (sac_ship or primary_ship_id))
    ins_res = None
    pod_ship = 0
    kms = []
    reboarded_ship = 0
    bal_before_ins = 0.0
    bal_after_ins = 0.0
    bal_after_destruct = 0.0
    bal_before_ok = False
    bal_after_ins_ok = False
    bal_after_dest_ok = False
    expected_payout = 0.0
    try:
        bal_before_raw = sm.RemoteSvc("account").GetCashBalance(0)
        bal_before_ok = _is_numeric(bal_before_raw)
        bal_before_ins = float(bal_before_raw) if bal_before_ok else 0.0
        ins_res = sm.RemoteSvc("insuranceSvc").InsureShip(curr_ship, 1.0)
        raw_payout = _get_field(ins_res, "payoutISK", 0.0)
        expected_payout = float(raw_payout) if _is_numeric(raw_payout) else 0.0
        bal_after_ins_raw = sm.RemoteSvc("account").GetCashBalance(0)
        bal_after_ins_ok = _is_numeric(bal_after_ins_raw)
        bal_after_ins = float(bal_after_ins_raw) if bal_after_ins_ok else bal_before_ins
        sm.RemoteSvc("insuranceSvc").GetContracts()
        _undock_ship(sm, ipc=ipc)
        sm.RemoteSvc("ship").SelfDestruct()
        _advance_clock(sm, ipc, 125)
        _sleep_ms(250)
        _wait_view_settled(sm)
        pod_ship = int(_live_session_attr("shipid", 0) or 0)
        bal_after_dest_raw = sm.RemoteSvc("account").GetCashBalance(0)
        bal_after_dest_ok = _is_numeric(bal_after_dest_raw)
        bal_after_destruct = (
            float(bal_after_dest_raw) if bal_after_dest_ok else bal_after_ins
        )
        kms = sm.RemoteSvc("charMgr").GetRecentShipKillsAndLosses(10, 0)
        _dock_station(sm, 60003760, ipc=ipc)
    finally:
        _ensure_docked_jita(sm, ipc)
        if primary_ship_id and curr_ship != primary_ship_id:
            try:
                reboarded_ship = _ensure_home_ship(sm, primary_ship_id, ipc=ipc)
            except Exception:
                reboarded_ship = 0
        if not reboarded_ship or reboarded_ship == pod_ship:
            _try_slash(sm, "/createitem 587 1")
            new_ship, _ = _find_hangar_item(sm, 60003760, 587, exclude_id=pod_ship, reverse=True)
            if new_ship:
                _board_station_ship(sm, new_ship, assemble=True)
                ctx["primary_ship_id"] = new_ship
                ctx["baseline"]["ship_id"] = new_ship
                reboarded_ship = new_ship
    premium_paid = bal_before_ins - bal_after_ins
    insurance_payout_delta = bal_after_destruct - bal_after_ins
    ship_lost = bool(pod_ship > 0 and pod_ship != curr_ship)
    # Canonical EVE / eve-server anti-fraud rule (death_pipeline.rs + combat_wrecks_killmails.rs):
    # SelfDestruct sets no_payout=true and pays 0.0 ISK despite an active insurance contract.
    self_destruct_no_payout_ok = bool(
        bal_before_ok
        and bal_after_ins_ok
        and bal_after_dest_ok
        and premium_paid > 0.0
        and expected_payout > 0.0
        and abs(insurance_payout_delta) <= 0.01
    )
    passed = bool(
        ins_res is not None
        and ship_lost
        and len(kms or []) >= 1
        and self_destruct_no_payout_ok
    )
    return passed, {
        "lost_ship_id": curr_ship,
        "pod_ship_id": pod_ship,
        "ship_lost": ship_lost,
        "killmails": len(kms or []),
        "premium_paid_isk": premium_paid,
        "expected_payout_isk": expected_payout,
        "insurance_payout_delta_isk": insurance_payout_delta,
        "self_destruct_no_payout_ok": self_destruct_no_payout_ok,
        "restored_ship_id": reboarded_ship,
    }


def _journey_clones(ctx):
    sm = ctx["sm"]
    ipc = ctx["ipc"]
    primary_ship_id = ctx["primary_ship_id"]
    for sk_cl in (24242, 3411, 33399):
        _try_slash(sm, "/giveskill %d 5" % sk_cl)
    _try_slash(sm, "/giveisk 5000000")

    def _enter_capsule():
        _clear_session_timer(sm, ipc=ipc, raise_on_error=False)
        try:
            sm.RemoteSvc("ship").LeaveShip()
        except Exception as exc:
            if "CannotEjectFromCapsule" not in str(exc):
                raise
        _sleep_ms(150)
        _clear_session_timer(sm, ipc=ipc, raise_on_error=False)

    jc_id = 0
    implant_a_persisted = False
    implant_b_persisted = False
    cross_station_jumped = False
    cooldown_enforced = False
    destroyed_ok = False
    body_failed = False
    try:
        # 1. Clear conflicting slot 1/2 implants (e.g. from prior runs), then plug Implant A (9899, slot 1).
        _clear_implant_slots(sm, slots=(1, 2), type_ids=(9899, 9941))
        imp_a_id = _extract_entity_id(_try_slash(sm, "/createitem 9899 1"), ("itemID",))
        if not imp_a_id:
            imp_a_id, _ = _find_hangar_item(sm, 60003760, 9899, reverse=True)
        if imp_a_id:
            sm.RemoteSvc("dogmaIM").InjectImplant(imp_a_id)
        active_implants_a = _extract_implant_types(sm.RemoteSvc("skillMgr2").GetImplants())
        if 9899 not in active_implants_a:
            raise RuntimeError("Implant A (9899) not active after InjectImplant: %r" % (active_implants_a,))

        # 2. Install jump clone at Jita 4-4 (60003760, Clone Bay service 10).
        pre_clone_ids = set(_extract_clone_ids(sm.RemoteSvc("jumpCloneSvc").GetCloneState()))
        jc_res = sm.RemoteSvc("jumpCloneSvc").InstallCloneInStation()
        jc_id = _extract_entity_id(jc_res, ("jumpCloneID", "cloneID", "id"))
        state_installed = sm.RemoteSvc("jumpCloneSvc").GetCloneState()
        post_clone_ids = _extract_clone_ids(state_installed)
        if not jc_id:
            new_ids = [cid for cid in post_clone_ids if cid not in pre_clone_ids]
            jc_id = new_ids[-1] if new_ids else (post_clone_ids[-1] if post_clone_ids else 0)
        if jc_id <= 0 or jc_id not in post_clone_ids:
            raise RuntimeError("InstallCloneInStation did not create jump clone (res=%r state=%r)" % (jc_res, post_clone_ids))

        # 3. Same-station swap into jc_id: active body (with Implant A 9899) moves into jc_id.
        _enter_capsule()
        sm.RemoteSvc("jumpCloneSvc").CloneJump(jc_id)
        _sleep_ms(150)
        active_after_swap1 = _extract_implant_types(sm.RemoteSvc("skillMgr2").GetImplants())
        state_after_swap1 = sm.RemoteSvc("jumpCloneSvc").GetCloneState()
        jc_implants_swap1 = _extract_clone_implants_map(state_after_swap1).get(jc_id, [])
        implant_a_persisted = (9899 not in active_after_swap1) and (9899 in jc_implants_swap1)

        # 4. Clear slot 2 if occupied, plug Implant B (9941 Memory Augmentation - Basic, slot 2) into new body, swap back.
        _clear_implant_slots(sm, slots=(2,), type_ids=(9941,))
        imp_b_id = _extract_entity_id(_try_slash(sm, "/createitem 9941 1"), ("itemID",))
        if not imp_b_id:
            imp_b_id, _ = _find_hangar_item(sm, 60003760, 9941, reverse=True)
        if imp_b_id:
            sm.RemoteSvc("dogmaIM").InjectImplant(imp_b_id)
        _clear_session_timer(sm, ipc=ipc, raise_on_error=False)
        sm.RemoteSvc("jumpCloneSvc").CloneJump(jc_id)
        _sleep_ms(150)
        active_after_swap2 = _extract_implant_types(sm.RemoteSvc("skillMgr2").GetImplants())
        state_after_swap2 = sm.RemoteSvc("jumpCloneSvc").GetCloneState()
        jc_implants_swap2 = _extract_clone_implants_map(state_after_swap2).get(jc_id, [])
        implant_b_persisted = (
            (9899 in active_after_swap2)
            and (9941 not in active_after_swap2)
            and (9941 in jc_implants_swap2)
        )

        # 5. Cross-station clone jump (60003757 -> 60003760) to verify transition + cooldown enforcement.
        # Travel in the capsule (already ejected at Step 3) so primary_ship_id stays parked in 60003760 hangar.
        _undock_ship(sm, ipc=ipc)
        b_jita_cl = _get_beyonce(sm, 30000142)
        _warp_full(sm, b_jita_cl, 60003757, ipc=ipc)
        _dock_station(sm, 60003757, ipc=ipc)
        _clear_session_timer(sm, ipc=ipc, raise_on_error=False)
        sm.RemoteSvc("jumpCloneSvc").CloneJump(jc_id)
        _wait_session_attr("stationid", 60003760, timeout_sec=3.0, raise_on_timeout=True)
        _sleep_ms(150)
        state_after_cross = sm.RemoteSvc("jumpCloneSvc").GetCloneState()
        time_last_jump = _get_field(state_after_cross, "timeLastJump", None)
        cross_station_jumped = (
            int(_live_session_attr("stationid", 0) or 0) == 60003760
            and bool(time_last_jump)
        )
        # Immediate second cross-station jump must fail with CloneJumpCooldownActive.
        _clear_session_timer(sm, ipc=ipc, raise_on_error=False)
        try:
            sm.RemoteSvc("jumpCloneSvc").CloneJump(jc_id)
            cooldown_enforced = False
        except Exception as cd_exc:
            cooldown_enforced = "cooldown" in str(cd_exc).lower()

        # 6. Destroy installed jump clone and verify removal from GetCloneState().
        sm.RemoteSvc("jumpCloneSvc").DestroyInstalledClone(jc_id)
        state_after_destroy = sm.RemoteSvc("jumpCloneSvc").GetCloneState()
        destroyed_ok = jc_id not in _extract_clone_ids(state_after_destroy)

        sm.RemoteSvc("home_station").set_home_station(60003760)
    except Exception:
        body_failed = True
        raise
    finally:
        cleanup_errors = []
        if body_failed and jc_id > 0:
            try:
                sm.RemoteSvc("jumpCloneSvc").DestroyInstalledClone(jc_id)
            except Exception:
                pass
        try:
            _clear_implant_slots(sm, slots=(1, 2), type_ids=(9899, 9941))
        except Exception as exc:
            cleanup_errors.append("clear_implants: %s" % exc)
        try:
            _ensure_docked_jita(sm, ipc)
        except Exception as exc:
            cleanup_errors.append("ensure_docked_jita: %s" % exc)
        try:
            _ensure_home_ship(sm, primary_ship_id, ipc=ipc)
        except Exception as exc:
            cleanup_errors.append("ensure_home_ship: %s" % exc)
        if not body_failed and cleanup_errors:
            raise RuntimeError("clones cleanup failed: %s" % "; ".join(cleanup_errors))

    passed = bool(
        jc_id > 0
        and implant_a_persisted
        and implant_b_persisted
        and cross_station_jumped
        and cooldown_enforced
        and destroyed_ok
    )
    return passed, {
        "jump_clone_id": jc_id,
        "implant_a_persisted": implant_a_persisted,
        "implant_b_persisted": implant_b_persisted,
        "cross_station_jumped": cross_station_jumped,
        "cooldown_enforced": cooldown_enforced,
        "clone_destroyed": destroyed_ok,
        "home_station_id": 60003760,
    }


def _journey_industry(ctx):
    sm = ctx["sm"]
    ipc = ctx["ipc"]
    _try_slash(sm, "/giveskill 3380 5")
    _try_slash(sm, "/giveskill 3388 5")
    _try_slash(sm, "/createitem 691 1")
    _try_slash(sm, "/createitem 34 50000")
    _try_slash(sm, "/createitem 35 20000")
    _try_slash(sm, "/createitem 36 10000")
    _try_slash(sm, "/createitem 37 5000")
    bpo_id, _ = _find_hangar_item(sm, 60003760, 691, reverse=False)
    input_mineral_tids = (34, 35, 36, 37)
    minerals_before = dict(
        (tid, _count_hangar_type_qty(sm, 60003760, tid)) for tid in input_mineral_tids
    )
    rifters_before = _count_hangar_type_qty(sm, 60003760, 587)
    job_res = None
    jid_ind = None
    if bpo_id:
        job_res = sm.RemoteSvc("industryManager").InstallJob(
            {
                "facilityID": 60003760,
                "activityID": 1,
                "blueprintID": bpo_id,
                "blueprintTypeID": 691,
                "productTypeID": 587,
                "runs": 1,
                "inputLocationID": 60003760,
                "outputLocationID": 60003760,
            }
        )
        dur_ind = int(
            _get_field(job_res, "duration", 0)
            or _get_field(job_res, "durationSeconds", 0)
            or 10800
        )
        adv_ind = max(14400, dur_ind + 600)
        _advance_clock(sm, ipc, adv_ind)
        jid_ind = _extract_id(job_res)
        sm.RemoteSvc("industryManager").CompleteJob(jid_ind)
    minerals_after = dict(
        (tid, _count_hangar_type_qty(sm, 60003760, tid)) for tid in input_mineral_tids
    )
    rifters_after = _count_hangar_type_qty(sm, 60003760, 587)
    minerals_deducted_by_type = dict(
        (str(tid), minerals_before[tid] - minerals_after[tid]) for tid in input_mineral_tids
    )
    minerals_deducted = all(minerals_after[tid] < minerals_before[tid] for tid in input_mineral_tids)
    rifters_delivered = rifters_after - rifters_before
    passed = bool(job_res is not None and minerals_deducted and rifters_delivered >= 1)
    return passed, {
        "blueprint_id": bpo_id or None,
        "job_id": jid_ind,
        "minerals_deducted_by_type": minerals_deducted_by_type,
        "minerals_deducted": minerals_deducted,
        "rifters_before": rifters_before,
        "rifters_after": rifters_after,
        "rifters_delivered": rifters_delivered,
    }


def _journey_planetary(ctx):
    sm = ctx["sm"]
    ipc = ctx["ipc"]
    primary_ship_id = ctx["primary_ship_id"]
    _try_slash(sm, "/giveskill 2505 4")
    _try_slash(sm, "/giveskill 3342 5")
    _try_slash(sm, "/giveskill 13279 5")  # Remote Sensing (required for GetPlanetResourceInfo)
    _try_slash(sm, "/giveskill 20342 1")
    _try_slash(sm, "/giveskill 20526 1")
    _try_slash(sm, "/createitem 20185 1")
    _try_slash(sm, "/createitem 2524 1")
    hauler_id, _ = _find_hangar_item(sm, 60003760, 20185, reverse=False)
    cc_id, _ = _find_hangar_item(sm, 60003760, 2524, reverse=False)
    pinfo = None
    body_failed = False
    try:
        active_pi_ship = primary_ship_id
        if hauler_id:
            _board_station_ship(sm, hauler_id, assemble=True, ipc=ipc)
            active_pi_ship = hauler_id
        if cc_id and active_pi_ship:
            inv_ship_pi, _ = sm.RemoteSvc("invbroker").MachoBindObject(active_pi_ship, None)
            inv_ship_pi.Add(cc_id, 60003760)
        _undock_ship(sm, ipc=ipc)
        # Halt undock drift before advancing 1800s of PI extraction so a slow hauler stays
        # near Jita 4-4's 2.5km docking perimeter (and _dock_station recovers any residual drift).
        try:
            b_pi = _get_beyonce(sm, 30000142)
            if b_pi is not None and hasattr(b_pi, "CmdStop"):
                b_pi.CmdStop()
        except Exception:
            pass
        sm.RemoteSvc("planetMgr").UserUpdateNetwork(
            40009077,
            [(1, 1, 2524, 0.25, 0.5), (1, 2, 2409, 0.26, 0.52), (3, 1, 2, 0), (5, 1, 2, 1)],
        )
        _advance_clock(sm, ipc, 1800)
        pinfo = sm.RemoteSvc("planetMgr").GetPlanetResourceInfo(40009077)
        _dock_station(sm, 60003760, ipc=ipc)
    except Exception:
        body_failed = True
        raise
    finally:
        cleanup_errors = []
        try:
            _ensure_docked_jita(sm, ipc)
        except Exception as exc:
            cleanup_errors.append("ensure_docked_jita: %s" % exc)
        try:
            _ensure_home_ship(sm, primary_ship_id, ipc=ipc)
        except Exception as exc:
            cleanup_errors.append("ensure_home_ship: %s" % exc)
        if not body_failed and cleanup_errors:
            raise RuntimeError("planetary cleanup failed: %s" % "; ".join(cleanup_errors))
    passed = pinfo is not None
    return passed, {
        "planet_id": 40009077,
        "hauler_id": hauler_id or None,
        "command_center_id": cc_id or None,
        "resource_info_ok": pinfo is not None,
    }


def _journey_corporation(ctx):
    sm = ctx["sm"]
    baseline_corp_id = ctx["baseline_corp_id"]
    _try_slash(sm, "/giveskill 3363 2")
    _try_slash(sm, "/giveskill 11584 2")
    _try_slash(sm, "/giveisk 1500000000")
    _clear_session_timer(sm, ipc=ctx.get("ipc"), raise_on_error=False)
    corp_id = 0
    ali_id = 0
    office_res = None
    corp_info = None
    ali_info = None
    wars_rep = None
    try:
        corp_res = sm.RemoteSvc("corpRegistry").AddCorporation(
            "Alliance Builders", "EVAB", "Player corporation", 10.0, False
        )
        corp_id = int(_extract_id(corp_res, ("corporationID", "corpID", "id")))
        _wait_session_attr("corpid", corp_id, timeout_sec=3.0)
        sm.RemoteSvc("account").GiveCash(corp_id, 1200000000.0, "Fund Alliance Builders")
        office_res = sm.RemoteSvc("officeManager").RentOffice(60003760, 1)
        ali_res = sm.RemoteSvc("corpRegistry").CreateAlliance(
            "Vanguard Alliance", "EVVA", "Vanguard", ""
        )
        ali_id = int(_extract_id(ali_res, ("allianceID", "id")))
        _wait_session_attr("allianceid", ali_id, timeout_sec=3.0, raise_on_timeout=True)
        _clear_session_timer(sm, ipc=ctx.get("ipc"), raise_on_error=False)
        corp_info = sm.RemoteSvc("corpRegistry").GetCorporation(corp_id)
        ali_info = sm.RemoteSvc("allianceRegistry").GetAlliance(ali_id)
        wars_rep = sm.RemoteSvc("warsInfoMgr").GetWarsByOwners([corp_id, ali_id])
    finally:
        _resign_player_corp(sm, baseline_corp_id, ipc=ctx.get("ipc"))
    passed = (
        corp_id > 0
        and ali_id > 0
        and corp_info is not None
        and ali_info is not None
        and wars_rep is not None
    )
    return passed, {
        "corp_id": corp_id,
        "office_rented": office_res is not None,
        "alliance_id": ali_id,
    }


def _journey_fleet(ctx):
    sm = ctx["sm"]
    ipc = ctx["ipc"]
    char2_id = ctx["char2_id"]
    _leave_active_fleet(sm)
    fleet_svc = sm.GetService("fleet")
    fleet_id = 0
    motd = None
    try:
        fleet_id = int(_extract_id(sm.RemoteSvc("fleetMgr").CreateFleet()))
        _wait_session_attr("fleetid", fleet_id, timeout_sec=3.0)
        fl_handler, _ = sm.RemoteSvc("fleetObjectHandler").MachoBindObject(fleet_id, None)
        fleet_svc.fleet = fl_handler
        fl_handler.Init(fleet_svc.GetMyShipTypeID(), None, None)
        fleet_svc.InitFleet()
        sm.RemoteSvc("fleetMgr").Invite(char2_id, None, None, 4)
        # Clear Client 2's login session-change timer before AcceptInvite (character_selection_rpc.rs:746).
        _clear_session_timer(sm, ipc=ipc, target_char_id=char2_id, raise_on_error=False)
        _require_ipc_ok(ipc, {"cmd": "c2_accept_fleet", "fleet_id": fleet_id}, context="fleet")
        fleet_svc.InitFleet()
        fl_handler.SetMotdEx("Fleet Operations")
        motd = fl_handler.GetMotd()
        _undock_ship(sm)
        sm.RemoteSvc("fleetMgr").SendBroadcast("Target", 0, None, None)
        _advance_clock(sm, ipc, 12)
        _dock_station(sm, 60003760, ipc=ipc)
    finally:
        _ensure_docked_jita(sm, ipc)
        _leave_active_fleet(sm)
    passed = fleet_id > 0 and motd is not None
    return passed, {
        "fleet_id": fleet_id,
        "motd": motd,
        "char2_id": char2_id,
    }


def _dock_structure(sm, struct_id, allow_time_control=True, ipc=None, solar_system_id=None):
    """Docks at an Upwell structure, approaching/warping inside its 2.5km perimeter on DockingApproach."""
    sess = getattr(__builtin__, "session", None)
    sid = int(getattr(sess, "shipid", 0) or 0) if sess is not None else 0

    def _get_bp():
        michelle = None
        if hasattr(sm, "services") and isinstance(getattr(sm, "services", None), dict):
            michelle = sm.services.get("michelle")
        if michelle is None and hasattr(sm, "GetService"):
            try:
                michelle = sm.GetService("michelle")
            except Exception:
                michelle = None
        if michelle is None:
            return None
        if hasattr(michelle, "GetBallpark"):
            try:
                bp_obj = michelle.GetBallpark()
                if bp_obj is not None:
                    return bp_obj
            except Exception:
                pass
        return getattr(michelle, "_Michelle__bp", None)

    def _current_sys_id():
        if solar_system_id:
            return int(solar_system_id)
        s_now = getattr(__builtin__, "session", None)
        return int(
            (getattr(s_now, "solarsystemid", None) or getattr(s_now, "solarsystemid2", None) or 30000144)
            if s_now is not None
            else 30000144
        )

    bp_now = _get_bp()
    surf_d = _dock_surface_dist_m(bp_now, sid, struct_id)
    if surf_d is not None and surf_d > 2400.0:
        b_dock = _get_beyonce(sm, _current_sys_id())
        if surf_d >= 150000.0:
            _warp_full(sm, b_dock, struct_id, allow_time_control=allow_time_control, ipc=ipc)
            bp_now = _get_bp()
            surf_d = _dock_surface_dist_m(bp_now, sid, struct_id)
        if surf_d is None or surf_d > 2400.0:
            if b_dock is not None:
                if hasattr(b_dock, "CmdSetSpeedFraction"):
                    b_dock.CmdSetSpeedFraction(1.0)
                if hasattr(b_dock, "CmdFollowBall"):
                    b_dock.CmdFollowBall(struct_id, 0.0)
            for step_idx in range(16):
                step_secs = _dock_approach_step_secs(surf_d, attempt_idx=step_idx)
                if allow_time_control:
                    _advance_clock(sm, ipc, step_secs)
                    _sleep_sim_ms(150)
                else:
                    _sleep_sim_ms(600)
                bp_now = _get_bp()
                surf_d = _dock_surface_dist_m(bp_now, sid, struct_id)
                if surf_d is not None and surf_d <= 2200.0:
                    break

    clear_ok = bool(
        _clear_session_timer(
            sm,
            ipc=ipc,
            allow_time_control=allow_time_control,
            raise_on_error=False,
        )
    )
    if not clear_ok:
        _wait_session_timer_clear(max_wait_sec=12.0)
    try:
        sm.RemoteSvc("structureDocking").Dock(struct_id)
    except Exception as dock_exc:
        if not _is_docking_perimeter_error(dock_exc):
            raise
        # Newly anchored Upwell structures spawn ~60km from the deploying ship (30-40km surface
        # distance), so approach (or warp if >=150km) inside the 2.5km perimeter and retry Dock.
        pending_exc = dock_exc
        b_retry = _get_beyonce(sm, _current_sys_id())
        bp_retry = _get_bp()
        dist_retry = _dock_surface_dist_m(bp_retry, sid, struct_id)
        if dist_retry is not None and dist_retry >= 150000.0:
            _warp_full(sm, b_retry, struct_id, allow_time_control=allow_time_control, ipc=ipc)
        if b_retry is not None:
            if hasattr(b_retry, "CmdSetSpeedFraction"):
                b_retry.CmdSetSpeedFraction(1.0)
            if hasattr(b_retry, "CmdFollowBall"):
                b_retry.CmdFollowBall(struct_id, 0.0)
        for attempt_idx in range(16):
            bp_retry = _get_bp()
            dist_retry = _dock_surface_dist_m(bp_retry, sid, struct_id)
            if dist_retry is not None and dist_retry >= 150000.0:
                _warp_full(sm, b_retry, struct_id, allow_time_control=allow_time_control, ipc=ipc)
                if b_retry is not None:
                    if hasattr(b_retry, "CmdSetSpeedFraction"):
                        b_retry.CmdSetSpeedFraction(1.0)
                    if hasattr(b_retry, "CmdFollowBall"):
                        b_retry.CmdFollowBall(struct_id, 0.0)
                bp_retry = _get_bp()
                dist_retry = _dock_surface_dist_m(bp_retry, sid, struct_id)
            step_secs = _dock_approach_step_secs(dist_retry, attempt_idx=attempt_idx)
            if allow_time_control:
                _advance_clock(sm, ipc, step_secs)
                _sleep_sim_ms(150)
                clear_ok = bool(
                    _clear_session_timer(
                        sm,
                        ipc=ipc,
                        allow_time_control=True,
                        raise_on_error=False,
                    )
                )
                if not clear_ok:
                    _wait_session_timer_clear(max_wait_sec=4.0)
            else:
                _sleep_sim_ms(600)
                _wait_session_timer_clear(max_wait_sec=4.0)
            try:
                sm.RemoteSvc("structureDocking").Dock(struct_id)
                pending_exc = None
                break
            except Exception as retry_exc:
                if not _is_docking_perimeter_error(retry_exc):
                    raise
                pending_exc = retry_exc
                if b_retry is not None and hasattr(b_retry, "CmdFollowBall"):
                    b_retry.CmdFollowBall(struct_id, 0.0)
        if pending_exc is not None:
            raise pending_exc

    _wait_session_attr("structureid", struct_id, timeout_sec=3.0, raise_on_timeout=True)


def _journey_structures(ctx):
    sm = ctx["sm"]
    ipc = ctx["ipc"]
    primary_ship_id = ctx["primary_ship_id"]
    baseline_corp_id = ctx["baseline_corp_id"]
    struct_id = None
    c_id = int(_live_session_attr("corpid", 0) or 0)
    body_failed = False
    try:
        if c_id < 98000000:
            _try_slash(sm, "/giveskill 3363 2")
            _try_slash(sm, "/giveskill 11584 2")
            _try_slash(sm, "/giveisk 500000000")
            _clear_session_timer(sm, ipc=ipc, raise_on_error=False)
            c_res = sm.RemoteSvc("corpRegistry").AddCorporation(
                "Structure Builders", "EVSB", "Structure corporation", 10.0, False
            )
            c_id = int(_extract_id(c_res, ("corporationID", "corpID", "id")))
            _wait_session_attr("corpid", c_id, timeout_sec=3.0, raise_on_timeout=True)
            _clear_session_timer(sm, ipc=ipc, raise_on_error=False)
        _, inv_ships = sm.RemoteSvc("invbroker").MachoBindObject(60003760, ("List", (), {}))
        cur_ship = None
        for it in (inv_ships or []):
            if int(_get_field(it, "itemID", 0)) == primary_ship_id:
                cur_ship = it
                break
        active_st_ship = primary_ship_id
        if cur_ship is None or int(_get_field(cur_ship, "typeID", 0)) != 20185:
            _try_slash(sm, "/giveskill 20342 1")
            _try_slash(sm, "/giveskill 20526 1")
            _try_slash(sm, "/giveskill 3342 5")
            _try_slash(sm, "/giveskill 3328 5")
            _try_slash(sm, "/createitem 20185 1")
            hauler_st, _ = _find_hangar_item(sm, 60003760, 20185, reverse=False)
            if hauler_st:
                _board_station_ship(sm, hauler_st, assemble=True, ipc=ipc)
                active_st_ship = hauler_st
        _try_slash(sm, "/createitem 35832 1")
        cit_id, _ = _find_hangar_item(sm, 60003760, 35832, reverse=False)
        if cit_id:
            sm.GetService("invCache").GetInventoryFromId(active_st_ship).Add(cit_id, 60003760)
        _undock_ship(sm, ipc=ipc)
        if cit_id:
            b_jita_st = _get_beyonce(sm, 30000142)
            _warp_full(sm, b_jita_st, 50001249, ipc=ipc)
            _clear_session_timer(sm, ipc=ipc, raise_on_error=False)
            sm.RemoteSvc("beyonce").CmdStargateJump(50001249)
            _wait_session_attr("solarsystemid2", 30000144, timeout_sec=3.0)
            b_perim = _get_beyonce(sm, 30000144)
            _ensure_view(sm, "inflight")
            _wait_view_settled(sm)
            _warp_full(sm, b_perim, 50002183, ipc=ipc)
            _try_slash(sm, "/heal", ipc=ipc)
            b_perim.CmdWarpToStuff("item", 40009248, 0.0)
            _advance_clock(sm, ipc, 112)
            bm_mid = sm.RemoteSvc("accessGroupBookmarkMgr").BookmarkStaticLocation(
                "Perim MidSafe", active_st_ship, "Perim", None
            )
            _sleep_sim_ms(350)
            _advance_clock(sm, ipc, 240)
            _sleep_sim_ms(1500)
            _wait_warp_fx_settled(sm, timeout_sec=4.0, ipc=ipc)
            _warp_full(sm, b_perim, int(bm_mid[0]), stuff_type="bookmark", ipc=ipc)
            _advance_clock(sm, ipc, 604860)
            anc_res = sm.RemoteSvc("structureDeployment").Anchor(cit_id, "Station Citadel")
            struct_id = int(_extract_id(anc_res) or cit_id)
            # Advance anchoring timers into dockable NoCore state before docking to install Quantum Core.
            for _ in range(2):
                _try_slash(sm, "/upwelltimer %d" % struct_id)
            _advance_clock(sm, ipc, 5)
            core_rep = _try_slash(sm, "/load me 56201 1")
            core_id = _extract_entity_id(core_rep, ("itemID",))
            if core_id <= 0:
                raise RuntimeError(
                    "Failed to spawn Quantum Core for structure %d (rep=%r)" % (struct_id, core_rep)
                )
            try:
                _dock_structure(sm, struct_id, ipc=ipc, solar_system_id=30000144)
                inv_st, _ = sm.RemoteSvc("invbroker").MachoBindObject(struct_id, None)
                inv_st.Add(core_id, active_st_ship, flag=180)
                for _ in range(2):
                    _try_slash(sm, "/upwelltimer %d" % struct_id)
                _advance_clock(sm, ipc, 900)
                _sleep_ms(200)
                sm.RemoteSvc("structureDirectory").GetMyCorporationStructures()
                sm.RemoteSvc("structureDirectory").GetMyDockableStructures(30000144)
                sm.RemoteSvc("structureControl").TakeControl(struct_id)
                sm.RemoteSvc("structureControl").GetStructurePilot(struct_id)
                sm.RemoteSvc("structureControl").ReleaseControl(struct_id)
                _clear_session_timer(sm, ipc=ipc, raise_on_error=False)
                sm.RemoteSvc("structureDocking").Undock(struct_id)
                _wait_session_attr("structureid", None, timeout_sec=3.0, raise_on_timeout=True)
            except Exception:
                if _live_session_attr("structureid", None) is not None:
                    try:
                        _clear_session_timer(sm, ipc=ipc, raise_on_error=False)
                        sm.RemoteSvc("structureDocking").Undock(struct_id)
                        _wait_session_attr("structureid", None, timeout_sec=3.0, raise_on_timeout=True)
                    except Exception as undock_exc:
                        sys.stdout.write(
                            "[client-1] WARN _journey_structures cleanup undock failed: %s\n"
                            % undock_exc
                        )
                        sys.stdout.flush()
                raise
            _cleanup_corp_structures(sm, ipc=ipc, structure_ids=(struct_id,))
            _warp_full(sm, b_perim, 50002185, ipc=ipc)
            _clear_session_timer(sm, ipc=ipc, raise_on_error=False)
            sm.RemoteSvc("beyonce").CmdStargateJump(50002185)
            _wait_session_attr("solarsystemid2", 30000142, timeout_sec=3.0, raise_on_timeout=True)
            b_jita_back = _get_beyonce(sm, 30000142)
            _ensure_view(sm, "inflight")
            _wait_view_settled(sm)
            _warp_full(sm, b_jita_back, 60003760)
    except Exception:
        body_failed = True
        raise
    finally:
        cleanup_errors = []
        try:
            if struct_id or int(_live_session_attr("corpid", 0) or 0) >= 98000000:
                _cleanup_corp_structures(sm, ipc=ipc, structure_ids=(struct_id,) if struct_id else None)
        except Exception as exc:
            cleanup_errors.append("cleanup_corp_structures: %s" % exc)
        try:
            if int(_live_session_attr("solarsystemid2", 30000142) or 30000142) != 30000142:
                _try_slash(sm, "/tr 60003760")
                _wait_session_attr("solarsystemid2", 30000142, timeout_sec=3.0, raise_on_timeout=True)
        except Exception as exc:
            cleanup_errors.append("return_to_jita: %s" % exc)
        try:
            _ensure_docked_jita(sm, ipc)
        except Exception as exc:
            cleanup_errors.append("ensure_docked_jita: %s" % exc)
        try:
            _ensure_home_ship(sm, primary_ship_id, ipc=ipc)
        except Exception as exc:
            cleanup_errors.append("ensure_home_ship: %s" % exc)
        try:
            _resign_player_corp(sm, baseline_corp_id, ipc=ipc, structure_ids=(struct_id,) if struct_id else None)
        except Exception as exc:
            cleanup_errors.append("resign_player_corp: %s" % exc)
        if not body_failed and cleanup_errors:
            raise RuntimeError("structures cleanup failed: %s" % "; ".join(cleanup_errors))
    passed = struct_id is not None
    return passed, {
        "structure_id": struct_id,
        "corp_id": c_id,
    }


def _extract_effective_enlistment(rep):
    if rep is None:
        return None
    if isinstance(rep, (list, tuple)):
        return rep[0] if len(rep) >= 1 else None
    val = _get_field(rep, "effectiveFactionID", _get_field(rep, "factionID", None))
    return val


def _journey_sovereignty_fw(ctx):
    sm = ctx["sm"]
    enlist_before = sm.RemoteSvc("fwCharacterEnlistmentMgr").GetMyEnlistment()
    sm.RemoteSvc("facWarMgr").JoinFactionAsCharacter(500001)
    _wait_session_attr("warfactionid", 500001, timeout_sec=3.0, raise_on_timeout=True)
    enlist_active = sm.RemoteSvc("fwCharacterEnlistmentMgr").GetMyEnlistment()
    effective_active = _extract_effective_enlistment(enlist_active)
    enlisted_ok = (
        int(_live_session_attr("warfactionid", 0) or 0) == 500001
        and effective_active is not None
        and int(effective_active) == 500001
    )

    fw_stats = sm.RemoteSvc("facWarMgr").GetStats_Character()
    fw_rank = sm.RemoteSvc("facWarMgr").GetMyCharacterRankInfo()
    rank_chk = sm.RemoteSvc("facWarMgr").CheckForRankChange()
    fw_occ = sm.RemoteSvc("fwWarzoneSolarsystem").GetLocalOccupationState(30000142)
    fw_warzones = sm.RemoteSvc("fwWarzoneSolarsystem").GetAllWarzones()
    fw_states = sm.RemoteSvc("fwWarzoneSolarsystem").GetAllWarzonesOccupationStates()
    fw_vp = sm.RemoteSvc("fwVictoryPointMgr").GetAllVictoryPointStates()

    sov_info = sm.RemoteSvc("sovMgr").GetSystemSovereigntyInfo(30000142)
    ihub_info = sm.RemoteSvc("sovMgr").GetInfrastructureHubInfo(30000142)
    sov_structs = sm.RemoteSvc("sovMgr").GetSovStructuresInfoForSolarSystem(30000142)
    dev_sys = sm.RemoteSvc("devIndexManager").GetDevelopmentIndicesForSystem(30000142)
    dev_all = sm.RemoteSvc("devIndexManager").GetAllDevelopmentIndices()
    map_sov = sm.RemoteSvc("map").GetCurrentSovData()
    dbs_data = sm.RemoteSvc("dynamicResourceCacheMgr").GetDBSMapData()

    sm.RemoteSvc("fwCharacterEnlistmentMgr").RemoveMyDirectEnlistment()
    _wait_session_attr("warfactionid", None, timeout_sec=3.0, raise_on_timeout=True)
    enlist_after = sm.RemoteSvc("fwCharacterEnlistmentMgr").GetMyEnlistment()
    effective_after = _extract_effective_enlistment(enlist_after)
    resigned_ok = (
        _live_session_attr("warfactionid", None) is None
        and (effective_after is None or int(effective_after) == 0)
    )

    passed = bool(
        enlist_before is not None
        and enlisted_ok
        and fw_stats is not None
        and fw_rank is not None
        and fw_occ is not None
        and bool(fw_warzones)
        and fw_states is not None
        and fw_vp is not None
        and sov_info is not None
        and ihub_info is not None
        and sov_structs is not None
        and dev_sys is not None
        and dev_all is not None
        and map_sov is not None
        and dbs_data is not None
        and resigned_ok
    )
    return passed, {
        "faction_id": 500001,
        "enlisted_ok": enlisted_ok,
        "resigned_ok": resigned_ok,
        "rank_check_ok": rank_chk is not None,
        "warzones_count": _safe_len(fw_warzones) or 0,
        "sov_structures_count": _safe_len(sov_structs) or 0,
        "sov_info_ok": sov_info is not None,
        "ihub_info_ok": ihub_info is not None,
        "dev_indices_ok": dev_sys is not None and dev_all is not None,
        "dbs_ok": dbs_data is not None,
    }


_SPACE_JUMP_GOAL_UUID = uuid.UUID(bytes=b"SDEDG\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x04")


def _parse_daily_goal_entry(entry):
    gid = _get_field(entry, "goal_id", _get_field(entry, "id", None))
    if isinstance(gid, _STR_TYPES):
        try:
            gid = uuid.UUID(str(gid))
        except Exception:
            pass
    prog = _get_field(entry, "goal_progress", _get_field(entry, "current_progress", _get_field(entry, "progress", 0)))
    attrs = _get_field(entry, "goal_attributes", _get_field(entry, "goal", None))
    target = _get_field(attrs, "desired_progress", _get_field(entry, "desired_progress", _get_field(entry, "target", 3)))
    return gid, int(prog or 0), int(target or 3), attrs


def _find_space_jump_daily_goal(goals_cur):
    entries = list(goals_cur.values()) if isinstance(goals_cur, dict) else list(goals_cur or [])
    fallback = None
    for entry in entries:
        gid, prog, target, attrs = _parse_daily_goal_entry(entry)
        if gid == _SPACE_JUMP_GOAL_UUID or str(gid) == str(_SPACE_JUMP_GOAL_UUID):
            return gid, prog, target
        cc = _get_field(attrs, "contribution_configuration", None)
        if cc is not None:
            has_fn = getattr(cc, "HasField", None)
            if callable(has_fn):
                try:
                    if has_fn("space_jump"):
                        return gid, prog, target
                except Exception:
                    pass
            elif _get_field(cc, "space_jump", None) is not None:
                return gid, prog, target
        cat = _get_field(entry, "category", _get_field(attrs, "category", None))
        method_key = str(_get_field(entry, "method_key", _get_field(entry, "name", "")) or "")
        if cat == 4 or "SpaceJump" in method_key:
            return gid, prog, target
        if fallback is None and gid is not None and target <= 5:
            fallback = (gid, prog, target)
    return fallback if fallback is not None else (None, 0, 3)


def _journey_daily_goals_events(ctx):
    sm = ctx["sm"]
    ipc = ctx["ipc"]
    char_id = ctx["char_id"]
    pgw = _sync_quasar_gateway(sm, char_id) or ctx.get("pgw") or sm.GetService("publicGatewaySvc")
    gw_obj = getattr(pgw, "publicGateway", None)
    broker_det = (
        gw_obj.get_request_broker_details()
        if gw_obj is not None and hasattr(gw_obj, "get_request_broker_details")
        else {}
    )
    from dailygoals.client.goalMessenger import DailyGoalMessenger

    messenger = DailyGoalMessenger.get_instance(pgw)
    goals_before = messenger.get_current_goals()
    sj_goal_id, prog_before, target_prog = _find_space_jump_daily_goal(goals_before)
    if sj_goal_id is not None and prog_before >= target_prog:
        # Previous journeys (e.g. undock_navigate) may have completed today's SpaceJump goal;
        # advance 1 downtime day so we start from 0 progress and verify live tick + reward claim.
        _advance_clock(sm, ipc, 86405)
        goals_before = messenger.get_current_goals()
        sj_goal_id, prog_before, target_prog = _find_space_jump_daily_goal(goals_before)

    bal_before_raw = sm.RemoteSvc("account").GetCashBalance(0)
    bal_before = float(bal_before_raw) if _is_numeric(bal_before_raw) else 0.0
    jumps_needed = max(1, int(target_prog) - int(prog_before))
    round_trips = (jumps_needed + 1) // 2
    jumps_done = 0
    body_failed = False
    try:
        if sj_goal_id is not None:
            _undock_ship(sm, ipc=ipc)
            for _rt in range(round_trips):
                b_jita_dg = _get_beyonce(sm, 30000142)
                _warp_full(sm, b_jita_dg, 50001249, ipc=ipc)
                _clear_session_timer(sm, ipc=ipc, raise_on_error=False)
                sm.RemoteSvc("beyonce").CmdStargateJump(50001249)
                _wait_session_attr("solarsystemid2", 30000144, timeout_sec=3.0, raise_on_timeout=True)
                _wait_view_settled(sm)
                jumps_done += 1

                b_perim_dg = _get_beyonce(sm, 30000144)
                _warp_full(sm, b_perim_dg, 50002185, ipc=ipc)
                _clear_session_timer(sm, ipc=ipc, raise_on_error=False)
                sm.RemoteSvc("beyonce").CmdStargateJump(50002185)
                _wait_session_attr("solarsystemid2", 30000142, timeout_sec=3.0, raise_on_timeout=True)
                _wait_view_settled(sm)
                jumps_done += 1
            b_ret_dg = _get_beyonce(sm, 30000142)
            _warp_full(sm, b_ret_dg, 60003760, ipc=ipc)
            _dock_station(sm, 60003760, ipc=ipc)
    except Exception:
        body_failed = True
        raise
    finally:
        if body_failed:
            try:
                _ensure_docked_jita(sm, ipc)
            except Exception:
                pass

    goals_after = messenger.get_current_goals()
    _, prog_after, _ = _find_space_jump_daily_goal(goals_after)
    progress_increased = bool(sj_goal_id is not None and prog_after > prog_before and prog_after >= target_prog)

    redeem_ok = False
    if sj_goal_id is not None and progress_increased:
        try:
            messenger.redeem_reward(sj_goal_id, True)
        except TypeError:
            messenger.redeem_reward(sj_goal_id)
        redeem_ok = True
    _sleep_ms(150)
    bal_after_raw = sm.RemoteSvc("account").GetCashBalance(0)
    bal_after = float(bal_after_raw) if _is_numeric(bal_after_raw) else bal_before
    reward_payout_delta = bal_after - bal_before

    # Also verify loginCampaignManager state + reward claim progression.
    camp_before = sm.RemoteSvc("loginCampaignManager").get_client_campaign_state()
    ip_before = _get_field(camp_before, "item_progress", None)
    login_claimed_before = int(_get_field(ip_before, "num_claimed_rewards", 0) or 0)
    try:
        login_claim = sm.RemoteSvc("loginCampaignManager").claim_reward()
    except Exception as lc_exc:
        if "DailyRewardAlreadyClaimedToday" in str(lc_exc):
            _advance_clock(sm, ipc, 86405)
            login_claim = sm.RemoteSvc("loginCampaignManager").claim_reward()
        else:
            raise
    login_claim_ok = False
    login_claimed_after = login_claimed_before
    if isinstance(login_claim, (list, tuple)) and len(login_claim) >= 2:
        rw_item, rw_prog = login_claim[0], login_claim[1]
        login_claimed_after = int(_get_field(rw_prog, "num_claimed_rewards", 0) or 0)
        delivered_ids = _get_field(rw_item, "delivered_item_ids", None)
        login_claim_ok = bool(
            login_claimed_after > login_claimed_before
            and delivered_ids is not None
            and (_safe_len(delivered_ids) or 0) >= 1
        )

    goal_prog = sm.RemoteSvc("seasonManager").get_character_progress_by_character_id(2)
    ops_cat = sm.RemoteSvc("operationsManager").can_character_play_the_tutorial()
    pgw_avail = bool(pgw.is_available()) if pgw is not None and hasattr(pgw, "is_available") else False
    passed = bool(
        pgw_avail
        and ops_cat is not None
        and goals_before
        and goal_prog is not None
        and progress_increased
        and redeem_ok
        and reward_payout_delta > 0.0
        and login_claim_ok
    )
    return passed, {
        "public_gateway_available": pgw_avail,
        "broker_details_present": bool(broker_det),
        "goals_present": bool(goals_before),
        "goal_id": str(sj_goal_id) if sj_goal_id is not None else None,
        "progress_before": prog_before,
        "progress_after": prog_after,
        "target_progress": target_prog,
        "jumps_done": jumps_done,
        "progress_increased": progress_increased,
        "redeem_ok": redeem_ok,
        "reward_payout_delta_isk": reward_payout_delta,
        "login_claimed_before": login_claimed_before,
        "login_claimed_after": login_claimed_after,
        "login_claim_ok": login_claim_ok,
        "season_progress_ok": goal_prog is not None,
    }


def _journey_cosmetics_store(ctx):
    sm = ctx["sm"]
    ipc = ctx.get("ipc")
    primary_ship_id = ctx["primary_ship_id"]
    fc_res = sm.RemoteSvc("FastCheckoutService").GetOffersForUser()
    fc_packs = fc_res.get("offers", []) if isinstance(fc_res, dict) else getattr(fc_res, "offers", [])
    fc_pack = fc_packs[0] if fc_packs else {"offerId": 1, "price": 0.0}
    fc_free_ok = len(fc_packs) >= 1 and float(_get_field(fc_pack, "price", 1.0)) == 0.0
    fc_offer_id = int(_get_field(fc_pack, "offerId", 1) or 1)
    fc_buy = sm.RemoteSvc("FastCheckoutService").BuyOffer(fc_offer_id, 1)
    fc_status = _get_field(fc_buy, "status", "")
    new_plex_bal = int(_get_field(fc_buy, "newPlexBalance", 0) or 0)
    nes_offers = sm.RemoteSvc("storeManager").get_offers()
    nes_offer = next(
        (o for o in nes_offers if any(int(_get_field(p, "typeID", 0) or 0) > 0 for p in (_get_field(o, "products", []) or []))),
        nes_offers[1] if len(nes_offers) > 1 else nes_offers[0],
    )
    nes_offer_id = int(_get_field(nes_offer, "offerID", 1) or 1)
    nes_price = int(_get_field(nes_offer, "price", 0) or 0)
    can_buy_nes = sm.RemoteSvc("storeManager").can_purchase_offer(nes_offer_id, "PLX", 1)
    nes_buy = sm.RemoteSvc("storeManager").buy_offer(nes_offer_id, "PLX", 1)
    delivered_id = int(_get_field(nes_buy, "deliveredItemID", 0) or 0)
    plex_rem = int(_get_field(nes_buy, "plexRemaining", -1))

    cos_ship_id = primary_ship_id
    skins = []
    body_failed = False
    try:
        _, inv_cos = sm.RemoteSvc("invbroker").MachoBindObject(60003760, ("List", (), {}))
        ship_type_id = 0
        for it in (inv_cos or []):
            if int(_get_field(it, "itemID", 0)) == primary_ship_id:
                ship_type_id = int(_get_field(it, "typeID", 0))
                break
        if ship_type_id != 587:
            _try_slash(sm, "/giveskill 3327 1")
            _try_slash(sm, "/giveskill 3329 1")
            _try_slash(sm, "/createitem 587 1")
            _, inv_cos2 = sm.RemoteSvc("invbroker").MachoBindObject(60003760, ("List", (), {}))
            rifter_id = None
            for it in (inv_cos2 or []):
                if int(_get_field(it, "typeID", 0)) == 587 and int(_get_field(it, "flagID", 0)) == 4:
                    rifter_id = int(_get_field(it, "itemID", 0))
                    if int(_get_field(it, "singleton", 0)) != 1:
                        sm.RemoteSvc("ship").AssembleShip([rifter_id])
                    break
            if rifter_id:
                _board_station_ship(sm, rifter_id, assemble=False)
                cos_ship_id = rifter_id
        # Activate permanent Rifter Krusual SKIN license (34748 -> skinID 170) via player-role RPC
        # instead of GM-only shipCosmeticsMgr.GiveSkin (hardened in Wave F1/F2).
        _try_slash(sm, "/createitem 34748 1")
        sm.RemoteSvc("shipCosmeticsMgr").ActivateSkinLicense(34748)
        sm.RemoteSvc("shipCosmeticsMgr").ApplySkinToShip(cos_ship_id, 170)
        skins = sm.RemoteSvc("shipCosmeticsMgr").GetLicencedSkins()
    except Exception:
        body_failed = True
        raise
    finally:
        if cos_ship_id != primary_ship_id:
            try:
                _ensure_home_ship(sm, primary_ship_id, ipc=ipc)
            except Exception:
                if not body_failed:
                    raise
    passed = (
        fc_free_ok
        and fc_status == "COMPLETED"
        and new_plex_bal >= 50100
        and can_buy_nes == True
        and delivered_id > 0
        and plex_rem == new_plex_bal - nes_price
        and isinstance(skins, list)
        and len(skins) >= 1
    )
    return passed, {
        "fast_checkout_offer_id": fc_offer_id,
        "new_plex_balance": new_plex_bal,
        "nes_offer_id": nes_offer_id,
        "nes_price": nes_price,
        "delivered_item_id": delivered_id,
        "plex_remaining": plex_rem,
        "skinned_ship_id": cos_ship_id,
        "skins_count": len(skins) if isinstance(skins, list) else -1,
    }


def _journey_mail_notifications(ctx):
    sm = ctx["sm"]
    ipc = ctx["ipc"]
    char2_id = ctx["char2_id"]
    mail_id = sm.RemoteSvc("mailMgr").SendMail(
        [char2_id], None, None, "Client Mail", "Sent from in-client journey driver", False, False
    )
    lbl_id = sm.RemoteSvc("mailMgr").CreateLabel("Important", 16776960)
    cal_start_ft = int(sm.RemoteSvc("machoNet").GetTime()) + 36000000000
    cal_id = sm.RemoteSvc("calendarMgr").CreatePersonalEvent(
        cal_start_ft, 60, "Fleet Briefing", "Jita 4-4", 1, []
    )
    mail_id_int = _extract_entity_id(mail_id, ("mailID", "id"))
    if mail_id_int <= 0:
        raise RuntimeError("mailMgr.SendMail returned invalid mailID: %r" % (mail_id,))
    lbl_id_val = _extract_entity_id(lbl_id, ("labelID", "id")) or _json_safe(lbl_id)
    cal_id_val = _extract_entity_id(cal_id, ("eventID", "id")) or _json_safe(cal_id)
    _require_ipc_ok(
        ipc,
        {"cmd": "c2_read_mail", "mail_id": mail_id_int},
        context="mail_notifications",
    )
    passed = mail_id_int > 0 and cal_id is not None
    return passed, {
        "mail_id": mail_id_int,
        "label_id": lbl_id_val,
        "calendar_event_id": cal_id_val,
        "char2_id": char2_id,
    }


def _journey_esi_external(ctx):
    esi_port = int(ctx["esi_port"])
    char_id = int(ctx["char_id"])
    corp_id = int(
        _live_session_attr("corpid", ctx.get("baseline_corp_id") or 1000167)
        or ctx.get("baseline_corp_id")
        or 1000167
    )
    user = str(ctx.get("user", "demo"))
    password = str(ctx.get("password", "demo-secret"))
    base = "http://127.0.0.1:%d" % esi_port
    checks = {}

    def _get_json(path, headers=None):
        code, body, _ = _esi_http_request(base + path, headers=headers, timeout=5.0)
        parsed = None
        if body.strip():
            try:
                parsed = json.loads(body)
            except Exception:
                parsed = None
        return code, body, parsed

    # 1. Unauthenticated public endpoints + OpenAPI schema
    st_code, st_body, st_json = _get_json("/latest/status")
    checks["status"] = st_code == 200 and isinstance(st_json, dict) and "players" in st_json

    oa_code, _, oa_json = _get_json("/openapi.json")
    checks["openapi"] = (
        oa_code == 200
        and isinstance(oa_json, dict)
        and bool(oa_json.get("paths"))
        and bool(oa_json.get("openapi") or oa_json.get("swagger"))
    )

    ch_code, _, ch_json = _get_json("/latest/characters/%d" % char_id)
    checks["character"] = (
        ch_code == 200
        and isinstance(ch_json, dict)
        and bool(ch_json.get("name"))
        and _is_numeric(ch_json.get("corporation_id"))
    )

    co_code, _, co_json = _get_json("/latest/corporations/%d" % corp_id)
    checks["corporation"] = (
        co_code == 200 and isinstance(co_json, dict) and bool(co_json.get("name"))
    )

    sy_code, _, sy_json = _get_json("/latest/universe/systems/30000142")
    checks["universe_system"] = (
        sy_code == 200 and isinstance(sy_json, dict) and sy_json.get("name") == "Jita"
    )

    ty_code, _, ty_json = _get_json("/latest/universe/types/587")
    checks["universe_type"] = (
        ty_code == 200 and isinstance(ty_json, dict) and ty_json.get("name") == "Rifter"
    )

    mo_code, _, mo_json = _get_json("/latest/markets/10000002/orders?order_type=all")
    checks["market_orders"] = mo_code == 200 and isinstance(mo_json, list)

    # 2. Negative auth check: protected endpoint without Bearer token must return 401.
    unauth_code, _, _ = _get_json("/latest/characters/%d/wallet" % char_id)
    checks["wallet_unauth_401"] = unauth_code == 401

    # 3. Mint PKCE OAuth2 Bearer JWT and test authenticated character endpoints.
    scopes = (
        "publicData "
        "esi-wallet.read_character_wallet.v1 "
        "esi-skills.read_skills.v1 "
        "esi-assets.read_assets.v1 "
        "esi-fittings.read_fittings.v1 "
        "esi-markets.read_character_orders.v1"
    )
    token = _mint_esi_pkce_token(esi_port, user, password, char_id, scopes)
    auth_hdrs = {"Authorization": "Bearer %s" % token}

    w_code, _, w_json = _get_json("/latest/characters/%d/wallet" % char_id, headers=auth_hdrs)
    checks["wallet"] = w_code == 200 and _is_numeric(w_json) and float(w_json) >= 0.0

    sk_code, _, sk_json = _get_json("/latest/characters/%d/skills" % char_id, headers=auth_hdrs)
    checks["skills"] = (
        sk_code == 200
        and isinstance(sk_json, dict)
        and isinstance(sk_json.get("skills"), list)
        and _is_numeric(sk_json.get("total_sp"))
    )

    as_code, _, as_json = _get_json("/latest/characters/%d/assets" % char_id, headers=auth_hdrs)
    checks["assets"] = as_code == 200 and isinstance(as_json, list) and len(as_json) >= 1

    ft_code, _, ft_json = _get_json("/latest/characters/%d/fittings" % char_id, headers=auth_hdrs)
    checks["fittings"] = ft_code == 200 and isinstance(ft_json, list)

    co_ord_code, _, co_ord_json = _get_json("/latest/characters/%d/orders" % char_id, headers=auth_hdrs)
    checks["char_orders"] = co_ord_code == 200 and isinstance(co_ord_json, list)

    passed = bool(token) and all(checks.values())
    return passed, {
        "http_status": st_code,
        "body_excerpt": st_body.strip()[:120],
        "endpoint_checks": checks,
        "endpoints_passed": sum(1 for v in checks.values() if v),
        "endpoints_total": len(checks),
        "authenticated_token_minted": bool(token),
    }


def _skill_queue_contains(queue_rep, target_skill_id):
    target = int(target_skill_id)
    for row in (queue_rep or []):
        if isinstance(row, (list, tuple)) and row:
            if not isinstance(row[0], bool) and isinstance(row[0], _INT_TYPES) and int(row[0]) == target:
                return True
        else:
            tid = _get_field(
                row,
                "trainingTypeID",
                _get_field(row, "skillTypeID", _get_field(row, "typeID", None)),
            )
            if tid is not None and not isinstance(tid, bool) and int(tid) == target:
                return True
    return False


def _skill_level_in_map(skills_map, target_skill_id):
    target = int(target_skill_id)
    entry = None
    if isinstance(skills_map, dict):
        entry = skills_map.get(target)
        if entry is None:
            entry = skills_map.get(str(target))
    elif isinstance(skills_map, (list, tuple)):
        for row in skills_map:
            if int(_get_field(row, "typeID", 0) or 0) == target:
                entry = row
                break
    if entry is None:
        return 0
    if isinstance(entry, _INT_TYPES) and not isinstance(entry, bool):
        return int(entry)
    lvl = _get_field(entry, "skillLevel", _get_field(entry, "trainedSkillLevel", 0))
    return int(lvl or 0)


def _verify_downtime_persistence_phase2(ctx, checkpoint):
    sm = ctx["sm"]
    char_id = ctx["char_id"]
    restarted = bool(checkpoint.get("restarted"))
    old_pid = int(checkpoint.get("old_server_pid", 0) or 0)
    new_pid = int(checkpoint.get("new_server_pid", 0) or 0)
    pid_changed = bool(restarted and old_pid > 0 and new_pid > 0 and new_pid != old_pid)

    bal_post_raw = sm.RemoteSvc("account").GetCashBalance(0)
    bal_post = float(bal_post_raw) if _is_numeric(bal_post_raw) else None
    exp_bal = float(checkpoint.get("expected_balance", 0.0) or 0.0)
    exp_isk_delta = float(checkpoint.get("isk_delta", 0.0) or 0.0)
    balance_survived = bool(
        bal_post is not None and exp_isk_delta > 0.0 and abs(bal_post - exp_bal) <= 1.0
    )

    exp_item_id = int(checkpoint.get("item_id", 0) or 0)
    exp_item_tid = int(checkpoint.get("item_type_id", 38) or 38)
    exp_item_min_qty = int(checkpoint.get("item_min_qty", 777) or 777)
    exp_total_qty = int(checkpoint.get("expected_type_qty", exp_item_min_qty) or exp_item_min_qty)
    _, inv_post = sm.RemoteSvc("invbroker").MachoBindObject(60003760, ("List", (), {}))
    found_item_id = any(
        int(_get_field(it, "itemID", 0) or 0) == exp_item_id
        and int(_get_field(it, "typeID", 0) or 0) == exp_item_tid
        and _item_qty(it) >= exp_item_min_qty
        for it in (inv_post or [])
    )
    total_type_post = _count_inv_type_qty(inv_post, exp_item_tid)
    item_survived = bool(
        exp_item_id > 0 and (found_item_id or total_type_post >= exp_total_qty)
    )

    exp_skill_tid = int(checkpoint.get("skill_type_id", 3301) or 3301)
    bound_skill, _ = sm.RemoteSvc("skillMgr2").MachoBindObject(char_id, None)
    queue_post = bound_skill.GetSkillQueue()
    skills_post = sm.RemoteSvc("skillMgr2").GetSkills()
    skill_queue_survived = bool(
        _skill_queue_contains(queue_post, exp_skill_tid)
        or _skill_level_in_map(skills_post, exp_skill_tid) >= 1
    )

    exp_order_id = int(checkpoint.get("order_id", 0) or 0)
    orders_post = sm.RemoteSvc("marketProxy").GetCharOrders()
    market_order_survived = bool(
        exp_order_id > 0
        and any(int(_get_field(o, "orderID", 0) or 0) == exp_order_id for o in (orders_post or []))
    )
    if market_order_survived:
        try:
            sm.RemoteSvc("marketProxy").CancelCharOrder(exp_order_id, 10000002)
        except Exception:
            pass

    exp_station = int(checkpoint.get("station_id", 60003760) or 60003760)
    exp_system = int(checkpoint.get("system_id", 30000142) or 30000142)
    station_post = int(_live_session_attr("stationid", 0) or 0)
    system_post = int(_live_session_attr("solarsystemid2", 0) or 0)
    location_survived = bool(station_post == exp_station and system_post == exp_system)

    passed = bool(
        pid_changed
        and balance_survived
        and item_survived
        and skill_queue_survived
        and market_order_survived
        and location_survived
    )
    return passed, {
        "phase": 2,
        "restarted": restarted,
        "old_server_pid": old_pid,
        "new_server_pid": new_pid,
        "pid_changed": pid_changed,
        "db_path": checkpoint.get("db_path", ""),
        "expected_balance": exp_bal,
        "balance_after_restart": bal_post,
        "isk_delta": exp_isk_delta,
        "balance_survived": balance_survived,
        "item_id": exp_item_id,
        "item_type_id": exp_item_tid,
        "item_total_qty_post": total_type_post,
        "item_survived": item_survived,
        "skill_type_id": exp_skill_tid,
        "skill_queue_survived": skill_queue_survived,
        "order_id": exp_order_id,
        "market_order_survived": market_order_survived,
        "station_id_post": station_post,
        "system_id_post": system_post,
        "location_survived": location_survived,
    }


def _journey_downtime_persistence(ctx):
    sm = ctx["sm"]
    ipc = ctx["ipc"]
    cfg = ctx.get("cfg") or {}
    char_id = ctx["char_id"]
    checkpoint = cfg.get("downtime_verify_checkpoint")
    if isinstance(checkpoint, dict) and checkpoint:
        return _verify_downtime_persistence_phase2(ctx, checkpoint)

    # Phase 1: create verifiable persistent mutations across wallet, hangar items,
    # skill queue, market orders, and docked location, then hand off to run_journeys
    # for a genuine eve-server SIGTERM stop + fresh process respawn on the same SQLite DB.
    _ensure_docked_jita(sm, ipc)
    bal_before_raw = sm.RemoteSvc("account").GetCashBalance(0)
    if not _is_numeric(bal_before_raw):
        raise RuntimeError("Invalid baseline GetCashBalance(0): %r" % (bal_before_raw,))
    bal_before = float(bal_before_raw)
    _try_slash(sm, "/giveisk 1234567")
    bal_after_raw = sm.RemoteSvc("account").GetCashBalance(0)
    bal_after = float(bal_after_raw) if _is_numeric(bal_after_raw) else bal_before
    isk_delta = bal_after - bal_before
    if isk_delta <= 0.0:
        raise RuntimeError(
            "downtime_persistence Phase 1 /giveisk did not increase wallet (before=%r after=%r)"
            % (bal_before, bal_after)
        )

    item_tid = 38
    item_qty = 777
    item_rep = _try_slash(sm, "/createitem %d %d" % (item_tid, item_qty))
    persist_item_id = _extract_entity_id(item_rep, ("itemID", "id"))
    if not persist_item_id:
        persist_item_id, _ = _find_hangar_item(sm, 60003760, item_tid, min_qty=item_qty, reverse=True)
    if not persist_item_id:
        raise RuntimeError("downtime_persistence Phase 1 failed to create persistent hangar item")
    expected_type_qty = _count_hangar_type_qty(sm, 60003760, item_tid)

    skill_tid = 3301
    _try_slash(sm, "/giveskill 3300 5")
    _try_slash(sm, "/giveskill %d 0" % skill_tid)
    sm.RemoteSvc("skillMgr2").PurchaseSkills([skill_tid])
    bound_skill, _ = sm.RemoteSvc("skillMgr2").MachoBindObject(char_id, None)
    bound_skill.SaveSkillQueue([(skill_tid, 1)])
    q_before = bound_skill.GetSkillQueue()
    if not _skill_queue_contains(q_before, skill_tid):
        raise RuntimeError("downtime_persistence Phase 1 skill %d missing from queue: %r" % (skill_tid, q_before))

    order_rep = sm.RemoteSvc("marketProxy").PlaceBuyOrder(60003760, 34, 0.10, 100, -1, 1, 90, False)
    persist_order_id = _extract_entity_id(order_rep, ("orderID", "id"))
    orders_before = sm.RemoteSvc("marketProxy").GetCharOrders()
    if not persist_order_id:
        for o in reversed(list(orders_before or [])):
            if int(_get_field(o, "typeID", 0) or 0) == 34 and bool(_get_field(o, "bid", False)):
                persist_order_id = int(_get_field(o, "orderID", 0) or 0)
                if persist_order_id:
                    break
    if not persist_order_id:
        raise RuntimeError("downtime_persistence Phase 1 failed to place persistent buy order")

    bal_checkpoint_raw = sm.RemoteSvc("account").GetCashBalance(0)
    bal_checkpoint = float(bal_checkpoint_raw) if _is_numeric(bal_checkpoint_raw) else bal_after
    station_before = int(_live_session_attr("stationid", 60003760) or 60003760)
    system_before = int(_live_session_attr("solarsystemid2", 30000142) or 30000142)

    cp = {
        "expected_balance": bal_checkpoint,
        "isk_delta": isk_delta,
        "item_id": persist_item_id,
        "item_type_id": item_tid,
        "item_min_qty": item_qty,
        "expected_type_qty": expected_type_qty,
        "skill_type_id": skill_tid,
        "order_id": persist_order_id,
        "station_id": station_before,
        "system_id": system_before,
    }
    resp = _require_ipc_ok(
        ipc,
        {
            "cmd": "downtime_phase1_ready",
            "checkpoint": cp,
            "remaining_journeys": list(ctx.get("remaining_journeys_after_current") or []),
            "phase1_rpcs": list(ctx.get("current_journey_rpcs") or []),
        },
        context="downtime_persistence",
    )
    if resp.get("defer_phase2"):
        ctx["downtime_restart_deferred"] = True
        return False, {
            "phase": 1,
            "awaiting_server_restart": True,
            "checkpoint": cp,
        }
    if resp.get("restarted"):
        merged_cp = dict(cp)
        for key in ("restarted", "old_server_pid", "new_server_pid", "stop_returncode", "db_path"):
            if key in resp:
                merged_cp[key] = resp[key]
        return _verify_downtime_persistence_phase2(ctx, merged_cp)
    raise RuntimeError(
        "downtime_persistence host did not execute or defer real eve-server restart (resp=%r)"
        % (resp,)
    )


def _journey_gm_tools(ctx):
    sm = ctx["sm"]
    ipc = ctx["ipc"]
    ship_id = int(_live_session_attr("shipid", ctx["primary_ship_id"]) or ctx["primary_ship_id"])
    hull_dmg_before = None
    armor_dmg_before = None
    hull_dmg_after = None
    armor_dmg_after = None
    attr164_val = None
    attr164_dogma = None
    heal_rep = None
    tr_rep = None
    setattr_rep = None
    try:
        tr_rep = _try_slash(sm, "/tr 30000142")
        _wait_session_attr("stationid", None, timeout_sec=3.0)
        _wait_view_settled(sm)

        # Apply real hull damage (attr 3 DAMAGE) and armor damage (attr 266 ARMOR_DAMAGE), verify set.
        _try_slash(sm, "/setattr %d 3 40" % ship_id)
        _try_slash(sm, "/setattr %d 266 50" % ship_id)
        get_hull_pre = _try_slash(sm, "/getattr %d 3" % ship_id)
        get_armor_pre = _try_slash(sm, "/getattr %d 266" % ship_id)
        raw_hb = _get_field(get_hull_pre, "value", None)
        raw_ab = _get_field(get_armor_pre, "value", None)
        hull_dmg_before = float(raw_hb) if _is_numeric(raw_hb) else None
        armor_dmg_before = float(raw_ab) if _is_numeric(raw_ab) else None

        # Heal ship and verify damage was actually cleared back to 0 (HP restored).
        heal_rep = _try_slash(sm, "/heal")
        get_hull_post = _try_slash(sm, "/getattr %d 3" % ship_id)
        get_armor_post = _try_slash(sm, "/getattr %d 266" % ship_id)
        raw_ha = _get_field(get_hull_post, "value", None)
        raw_aa = _get_field(get_armor_post, "value", None)
        hull_dmg_after = float(raw_ha) if _is_numeric(raw_ha) else None
        armor_dmg_after = float(raw_aa) if _is_numeric(raw_aa) else None

        # Set attribute 164 to 25 and verify /getattr returns exactly 25.0 (and GetShipAttributes if exposed).
        setattr_rep = _try_slash(sm, "/setattr %d 164 25" % ship_id)
        get_164 = _try_slash(sm, "/getattr %d 164" % ship_id)
        raw_164 = _get_field(get_164, "value", None)
        attr164_val = float(raw_164) if _is_numeric(raw_164) else None
        _, ship_attrs_post = sm.RemoteSvc("dogmaIM").MachoBindObject(
            ship_id, ("GetShipAttributes", (), {})
        )
        attr164_dogma = _attr_float(ship_attrs_post, 164)
    finally:
        _ensure_docked_jita(sm, ipc)

    damage_set_ok = bool(
        hull_dmg_before is not None
        and armor_dmg_before is not None
        and abs(hull_dmg_before - 40.0) <= 0.01
        and abs(armor_dmg_before - 50.0) <= 0.01
    )
    heal_cleared_damage = bool(
        heal_rep is not None
        and hull_dmg_before is not None
        and armor_dmg_before is not None
        and hull_dmg_after is not None
        and armor_dmg_after is not None
        and hull_dmg_after < hull_dmg_before
        and armor_dmg_after < armor_dmg_before
        and abs(hull_dmg_after) <= 0.01
        and abs(armor_dmg_after) <= 0.01
    )
    setattr_verified = bool(
        setattr_rep is not None
        and attr164_val is not None
        and abs(attr164_val - 25.0) <= 0.01
        and (attr164_dogma is None or abs(attr164_dogma - 25.0) <= 0.01)
    )
    passed = bool(tr_rep is not None and damage_set_ok and heal_cleared_damage and setattr_verified)
    return passed, {
        "ship_id": ship_id,
        "tr_ok": tr_rep is not None,
        "hull_damage_before": hull_dmg_before,
        "armor_damage_before": armor_dmg_before,
        "hull_damage_after": hull_dmg_after,
        "armor_damage_after": armor_dmg_after,
        "damage_set_ok": damage_set_ok,
        "heal_cleared_damage": heal_cleared_damage,
        "attr_164_value": attr164_val,
        "attr_164_dogma": attr164_dogma,
        "setattr_verified": setattr_verified,
    }


def _journey_titans(ctx):
    sm = ctx["sm"]
    ipc = ctx["ipc"]
    primary_ship_id = ctx["primary_ship_id"]
    for sk_id in (3347, 24563, 24562, 3433, 20533, 21610):
        _try_slash(sm, "/giveskill %d 5" % sk_id)
    titan_id = 0
    dd_ok = False
    body_failed = False
    try:
        _clear_session_timer(sm, ipc=ipc, raise_on_error=False)
        _try_slash(sm, "/tr 30004759")
        _wait_session_attr("solarsystemid2", 30004759, timeout_sec=5.0, raise_on_timeout=True)
        _ensure_view(sm, "inflight")
        _wait_view_settled(sm)
        sp_tit = _try_slash(sm, "/spawn 11567")
        titan_id = int(_get_field(sp_tit, "spawnedID", _get_field(sp_tit, "itemID", 0)) or 0)
        if titan_id > 0:
            _clear_session_timer(sm, ipc=ipc, raise_on_error=False)
            sm.RemoteSvc("ship").Board(titan_id)
            _wait_session_attr("shipid", titan_id, timeout_sec=3.0, raise_on_timeout=True)
            dd_fit = _try_slash(sm, "/fit me 24550")
            dd_mod_id = int(_get_field(dd_fit, "itemID", 0) or 0)
            _try_slash(sm, "/fit me 43658")
            _try_slash(sm, "/load me 16274 50000")
            _try_slash(sm, "/load me 16275 5000")
            _try_slash(sm, "/heal")
            sm.RemoteSvc("crimewatch").SetSafetyLevel(0)
            sp_cap = _try_slash(sm, "/spawn 19720")
            cap_tgt_id = int(_get_field(sp_cap, "spawnedID", _get_field(sp_cap, "itemID", 0)) or 0)
            if cap_tgt_id > 0 and dd_mod_id > 0:
                sm.RemoteSvc("dogmaIM").AddTarget(cap_tgt_id)
                dogma_tit, _ = sm.RemoteSvc("dogmaIM").MachoBindObject(titan_id, None)
                dd_res = dogma_tit.Activate(dd_mod_id, "superWeapon", cap_tgt_id, 0)
                dd_ok = dd_res is not None
                _advance_clock(sm, ipc, 310)
                _try_slash(sm, "/despawn %d" % cap_tgt_id, target_solar_system_id=30004759)
    except Exception:
        body_failed = True
        raise
    finally:
        cleanup_errors = []
        try:
            _clear_session_timer(sm, ipc=ipc, raise_on_error=False)
        except Exception as exc:
            cleanup_errors.append("ClearSessionTimer: %s" % exc)
        try:
            _try_slash(sm, "/tr 60003760")
            _wait_session_attr("solarsystemid2", 30000142, timeout_sec=5.0, raise_on_timeout=True)
        except Exception as exc:
            cleanup_errors.append("return_to_jita: %s" % exc)
        try:
            _ensure_docked_jita(sm, ipc)
        except Exception as exc:
            cleanup_errors.append("ensure_docked_jita: %s" % exc)
        try:
            _ensure_home_ship(sm, primary_ship_id, ipc=ipc)
        except Exception as exc:
            cleanup_errors.append("ensure_home_ship: %s" % exc)
        if not body_failed and cleanup_errors:
            raise RuntimeError("titans cleanup failed: %s" % "; ".join(cleanup_errors))
    passed = titan_id > 0 and dd_ok
    return passed, {
        "titan_id": titan_id,
        "doomsday_fired": dd_ok,
    }


_JOURNEY_HANDLERS = [
    ("launch_login", _journey_launch_login),
    ("create_character", _journey_create_character),
    ("station_ui", _journey_station_ui),
    ("fit_ship", _journey_fit_ship),
    ("undock_navigate", _journey_undock_navigate),
    ("local_chat", _journey_local_chat),
    ("multiplayer_presence", _journey_multiplayer_presence),
    ("skills_training", _journey_skills_training),
    ("market_trade", _journey_market_trade),
    ("contracts", _journey_contracts),
    ("mining_loop", _journey_mining_loop),
    ("pve_combat", _journey_pve_combat),
    ("missions", _journey_missions),
    ("exploration", _journey_exploration),
    ("wormholes_filaments", _journey_wormholes_filaments),
    ("ship_loss", _journey_ship_loss),
    ("clones", _journey_clones),
    ("industry", _journey_industry),
    ("planetary", _journey_planetary),
    ("corporation", _journey_corporation),
    ("fleet", _journey_fleet),
    ("structures", _journey_structures),
    ("sovereignty_fw", _journey_sovereignty_fw),
    ("daily_goals_events", _journey_daily_goals_events),
    ("cosmetics_store", _journey_cosmetics_store),
    ("mail_notifications", _journey_mail_notifications),
    ("esi_external", _journey_esi_external),
    ("downtime_persistence", _journey_downtime_persistence),
    ("gm_tools", _journey_gm_tools),
    ("titans", _journey_titans),
]


def _format_evidence(passed, rpcs_sent, metrics, shot_path, tb_str):
    parts = ["rpcs=%d" % len(rpcs_sent or [])]
    if rpcs_sent:
        rpc_names = []
        for entry in rpcs_sent[:6]:
            svc = entry.get("service", "")
            meth = entry.get("method", "")
            rpc_names.append("%s.%s" % (svc, meth))
        if len(rpcs_sent) > 6:
            rpc_names.append("...")
        parts.append("calls=[%s]" % ", ".join(rpc_names))
    if metrics:
        parts.append("metrics=%s" % json.dumps(_json_safe(metrics), sort_keys=True, default=_safe_text))
    if shot_path:
        parts.append("screenshot=%s" % shot_path)
    if not passed and tb_str:
        last_line = tb_str.strip().splitlines()[-1] if tb_str.strip() else "error"
        parts.append("error=%s" % last_line)
    return "; ".join(parts)


def _execute_all_journeys(cfg, ipc):
    sm = __builtin__.sm
    user = str(cfg.get("user", "demo"))
    password = str(cfg.get("password", "demo-secret"))
    target_char = int(cfg.get("char_id", 90000001))
    esi_port = int(cfg.get("esi_port", 26004))

    char_id = _wait_for_session(sm, user, password, target_char, timeout_sec=120.0)
    ipc.notify({"cmd": "client1_authenticated", "char_id": char_id})
    sess = __builtin__.session
    ship_id = int(getattr(sess, "shipid", 0) or 0)
    if not ship_id:
        chars = sm.RemoteSvc("charUnboundMgr").GetCharactersToSelect()
        if chars:
            ship_id = int(_get_field(chars[0], "shipID", 0) or 0)
    primary_ship_id = ship_id
    home_station_id = int(getattr(sess, "stationid", None) or 60003760)
    home_system_id = int(getattr(sess, "solarsystemid2", None) or 30000142)
    cur_corp_id = int(getattr(sess, "corpid", 0) or 0)
    baseline_corp_id = cur_corp_id if 0 < cur_corp_id < 98000000 else 0
    baseline_wf = getattr(sess, "warfactionid", None)
    baseline_fitted_ids = (
        sorted(_snapshot_ship_fitted_item_ids(sm, primary_ship_id))
        if primary_ship_id
        else []
    )

    outcomes = {}
    pgw = _sync_quasar_gateway(sm, char_id) or sm.GetService("publicGatewaySvc")
    only_set = set(cfg["only_journeys"]) if cfg.get("only_journeys") else None
    rpc_sink = _install_rpc_recorder(sm)

    ctx = {
        "sm": sm,
        "ipc": ipc,
        "cfg": cfg,
        "user": user,
        "password": password,
        "char_id": char_id,
        "primary_ship_id": primary_ship_id,
        "home_station_id": home_station_id,
        "home_system_id": home_system_id,
        "baseline_corp_id": baseline_corp_id,
        "baseline": {
            "char_id": char_id,
            "ship_id": primary_ship_id,
            "station_id": home_station_id,
            "system_id": home_system_id,
            "corp_id": baseline_corp_id,
            "warfaction_id": baseline_wf,
            "fitted_item_ids": baseline_fitted_ids,
        },
        "esi_port": esi_port,
        "pgw": pgw,
        "char2_id": None,
    }

    def ensure_c2_ready():
        if ctx["char2_id"] is None:
            c2_ready = _require_ipc_ok(
                ipc,
                {"cmd": "ensure_client2_ready"},
                context="ensure_c2_ready",
            )
            raw_cid = c2_ready.get("char2_id")
            if (
                isinstance(raw_cid, bool)
                or not isinstance(raw_cid, _INT_TYPES)
                or int(raw_cid) <= 0
            ):
                raise RuntimeError(
                    "ensure_client2_ready returned invalid char2_id=%r" % (raw_cid,)
                )
            ctx["char2_id"] = int(raw_cid)
        return ctx["char2_id"]

    ctx["ensure_c2_ready"] = ensure_c2_ready
    _configure_host_gm_bridge(cfg=cfg, ipc=ipc, target_char_id=char_id)

    out_dir = cfg.get("out_dir")
    if out_dir and not os.path.isdir(out_dir):
        os.makedirs(out_dir)
    outcomes_path = os.path.join(out_dir, "real_client_outcomes.json") if out_dir else ""
    boot_telemetry_path = os.path.join(out_dir, "real_client_boot_telemetry.json") if out_dir else ""
    is_downtime_phase2_cfg = isinstance(cfg.get("downtime_verify_checkpoint"), dict) and bool(
        cfg.get("downtime_verify_checkpoint")
    )
    if is_downtime_phase2_cfg and outcomes_path and os.path.exists(outcomes_path):
        try:
            with open(outcomes_path, "r") as existing_of:
                loaded_prev = json.load(existing_of)
            if isinstance(loaded_prev, dict):
                outcomes.update(loaded_prev)
        except Exception:
            pass

    def _read_guard_cursor():
        try:
            import evomu_site as _es
            fn = getattr(_es, "get_guard_hit_seq", None)
            if callable(fn):
                return int(fn() or 0)
            return int(getattr(_es, "_GUARD_HIT_SEQ", 0) or 0)
        except Exception:
            return 0

    def _collect_guard_telemetry(since_seq, max_seq=None):
        client_guards_off = False
        hits = []
        try:
            import guard_registry as _gr
            client_guards_off = bool(_gr.is_server_guards_disabled())
        except Exception:
            _gr = None
            raw_off = str(os.environ.get("EVOMU_DISABLE_SERVER_GUARDS", "")).strip().lower()
            client_guards_off = raw_off in ("1", "true", "yes", "on")
        try:
            import evomu_site as _es
            off_fn = getattr(_es, "is_server_guards_disabled", None)
            if callable(off_fn):
                client_guards_off = bool(off_fn())
            hits_fn = getattr(_es, "get_guard_hits", None)
            if callable(hits_fn):
                hits = list(hits_fn(since_seq=since_seq))
            else:
                raw_hits = list(getattr(_es, "_GUARD_HITS", []) or [])
                hits = [dict(h) for h in raw_hits if int(h.get("seq", 0) or 0) > int(since_seq or 0)]
            if max_seq is not None:
                hits = [h for h in hits if int(h.get("seq", 0) or 0) <= int(max_seq)]
            sum_fn = getattr(_es, "get_guard_hit_summary", None)
            if max_seq is None and callable(sum_fn):
                summary = dict(sum_fn(since_seq=since_seq, client_guards_off=client_guards_off))
            elif _gr is not None:
                summary = dict(_gr.summarize_guard_hits(hits, client_guards_off=client_guards_off))
            else:
                summary = None
        except Exception:
            summary = None
        if summary is None:
            by_guard = {}
            for h in hits:
                gid = str(h.get("guard") or "unknown")
                by_guard[gid] = by_guard.get(gid, 0) + 1
            summary = {
                "client_guards_off": client_guards_off,
                "guard_hits_count": len(hits),
                "guard_hits_by_guard": by_guard,
                "client_only_guard_hits": 0,
                "client_only_guard_hits_by_guard": {},
            }
        return {
            "client_guards_off": bool(summary.get("client_guards_off", client_guards_off)),
            "guard_hits": hits,
            "guard_hits_count": int(summary.get("guard_hits_count", len(hits))),
            "guard_hits_by_guard": dict(summary.get("guard_hits_by_guard") or {}),
            "client_only_guard_hits": int(summary.get("client_only_guard_hits", 0)),
            "client_only_guard_hits_by_guard": dict(summary.get("client_only_guard_hits_by_guard") or {}),
        }

    boot_guard_cursor = _read_guard_cursor()
    will_run_launch_login = any(
        jid == "launch_login" and (only_set is None or jid in only_set)
        for jid, _ in _JOURNEY_HANDLERS
    )
    boot_entry = _collect_guard_telemetry(0, max_seq=boot_guard_cursor)
    boot_entry["boot_guard_cursor"] = int(boot_guard_cursor)
    boot_entry["attributed_to_journey"] = "launch_login" if will_run_launch_login else None
    safe_boot_entry = _json_safe(boot_entry)
    if boot_telemetry_path:
        _atomic_write_json(boot_telemetry_path, safe_boot_entry)
    ipc.notify({"cmd": "boot_guard_telemetry", "entry": safe_boot_entry})

    selected_handlers = [
        (jid, handler)
        for jid, handler in _JOURNEY_HANDLERS
        if only_set is None or jid in only_set
    ]
    _enforce_darwin_background_cocoa()
    first_journey = True
    for idx_j, (jid, handler) in enumerate(selected_handlers):
        _enforce_darwin_background_cocoa()
        is_downtime_phase2 = jid == "downtime_persistence" and is_downtime_phase2_cfg
        ctx["remaining_journeys_after_current"] = [
            rem_jid for rem_jid, _ in selected_handlers[idx_j + 1:]
        ]
        ctx["downtime_restart_deferred"] = False

        if jid == "launch_login":
            guard_seq_before = 0
        elif first_journey:
            guard_seq_before = boot_guard_cursor
        else:
            guard_seq_before = _read_guard_cursor()
        sim_seq_before = snapshot_sim_time_cursor()
        first_journey = False
        pre_reset_tb = None
        if not is_downtime_phase2:
            try:
                _reset_baseline_state(sm, ipc, ctx["baseline"], char_id=ctx["char_id"])
            except Exception:
                pre_reset_tb = traceback.format_exc()

        ipc.notify({"cmd": "journey_start", "id": jid})
        _emit_client_marker(cfg, "EVOMU_JOURNEY_START", jid)

        if pre_reset_tb is not None:
            _trace(cfg, "PRE-RESET EXCEPTION before %s:\n%s" % (jid, pre_reset_tb))
            try:
                sys.stdout.write("[client-1] journey=%s pre-reset exception:\n%s\n" % (jid, pre_reset_tb))
                sys.stdout.flush()
            except Exception:
                pass
            shot_path = None
            if not cfg.get("silent", False):
                shot_path = _capture_inclient_screenshot(out_dir, jid, ipc=ipc)
            metrics = {"pre_reset_failed": True}
            guard_info = _collect_guard_telemetry(guard_seq_before)
            sim_info = collect_sim_time_telemetry(sim_seq_before)
            entry = {
                "passed": False,
                "bridge_verified": False,
                "real_client_verified": False,
                "rpcs_sent": [],
                "metrics": metrics,
                "screenshot": shot_path,
                "traceback": pre_reset_tb,
                "evidence": _format_evidence(False, [], metrics, shot_path, pre_reset_tb),
            }
            entry.update(guard_info)
            entry.update(sim_info)
            safe_entry = _json_safe(entry)
            outcomes[jid] = safe_entry
            if outcomes_path:
                _atomic_write_json(outcomes_path, outcomes)
            ipc.notify({"cmd": "journey_progress", "id": jid, "entry": safe_entry})
            _emit_client_marker(cfg, "EVOMU_JOURNEY_END", jid, "passed=False rpcs=0 pre_reset_failed=True")
            ipc.notify({"cmd": "journey_end", "id": jid, "passed": False})
            continue

        j_rpcs = []
        ctx["current_journey_rpcs"] = j_rpcs
        rpc_sink[0] = j_rpcs
        passed = False
        metrics = {}
        tb_str = None
        shot_path = None
        try:
            if jid in _C2_JOURNEYS:
                ensure_c2_ready()
            _sync_quasar_gateway(sm, char_id, raise_on_error=True)
            res = handler(ctx)
            if isinstance(res, tuple):
                passed, metrics = bool(res[0]), (res[1] if len(res) > 1 and isinstance(res[1], dict) else {})
            else:
                passed = bool(res)
        except Exception:
            passed = False
            tb_str = traceback.format_exc()
            _trace(cfg, "EXCEPTION in %s:\n%s" % (jid, tb_str))
            try:
                sys.stdout.write("[client-1] journey=%s exception:\n%s\n" % (jid, tb_str))
                sys.stdout.flush()
            except Exception:
                pass
        finally:
            rpc_sink[0] = None

        restart_deferred = bool(ctx.get("downtime_restart_deferred"))
        if not cfg.get("silent", False) and not restart_deferred:
            shot_path = _capture_inclient_screenshot(out_dir, jid, ipc=ipc)

        if not restart_deferred:
            try:
                _reset_baseline_state(sm, ipc, ctx["baseline"], char_id=ctx["char_id"])
            except Exception:
                post_tb = traceback.format_exc()
                _trace(cfg, "POST-RESET EXCEPTION after %s:\n%s" % (jid, post_tb))
                try:
                    sys.stdout.write("[client-1] journey=%s post-reset exception:\n%s\n" % (jid, post_tb))
                    sys.stdout.flush()
                except Exception:
                    pass
                passed = False
                metrics["post_reset_failed"] = True
                tb_str = ("%s\n%s" % (tb_str, post_tb)) if tb_str else post_tb

        combined_rpcs = (
            list(cfg.get("downtime_phase1_rpcs") or []) + list(j_rpcs)
            if is_downtime_phase2
            else list(j_rpcs)
        )
        safe_metrics = _json_safe(metrics)
        guard_info = _collect_guard_telemetry(guard_seq_before)
        sim_info = collect_sim_time_telemetry(sim_seq_before)
        entry = {
            "passed": bool(passed),
            "bridge_verified": bool(passed),
            "real_client_verified": bool(passed),
            "rpcs_sent": combined_rpcs,
            "metrics": safe_metrics,
            "screenshot": shot_path,
            "traceback": tb_str,
            "evidence": _format_evidence(bool(passed), combined_rpcs, safe_metrics, shot_path, tb_str),
        }
        entry.update(guard_info)
        entry.update(sim_info)
        safe_entry = _json_safe(entry)
        outcomes[jid] = safe_entry
        if outcomes_path:
            _atomic_write_json(outcomes_path, outcomes)
        ipc.notify({"cmd": "journey_progress", "id": jid, "entry": safe_entry})
        _trace(cfg, "done %s: passed=%r" % (jid, bool(passed)))
        try:
            sys.stdout.write("[client-1] done %s: passed=%r\n" % (jid, bool(passed)))
            sys.stdout.flush()
        except Exception:
            pass

        _emit_client_marker(cfg, "EVOMU_JOURNEY_END", jid, "passed=%r rpcs=%d" % (bool(passed), len(combined_rpcs)))
        ipc.notify({"cmd": "journey_end", "id": jid, "passed": bool(passed)})
        _enforce_darwin_background_cocoa()
        if restart_deferred:
            break

    if outcomes_path:
        _atomic_write_json(outcomes_path, outcomes)
    return outcomes


def run_from_startup():
    cfg_path = os.environ.get("EVOMU_INCLIENT_CFG", "")
    if not cfg_path or not os.path.exists(cfg_path):
        return
    cfg = json.load(open(cfg_path, "r"))
    ipc = IpcClient(cfg.get("ipc_port", 0))
    bg_stop = [False]
    try:
        _enforce_darwin_background_cocoa()
        try:
            import uthread as _bg_uthread

            def _bg_cocoa_watchdog():
                while not bg_stop[0]:
                    _enforce_darwin_background_cocoa()
                    _sleep_ms(250)

            _bg_uthread.new(_bg_cocoa_watchdog)
        except Exception:
            pass
        for _ in range(120):
            _enforce_darwin_background_cocoa()
            sm = getattr(__builtin__, "sm", None)
            if sm is not None and hasattr(sm, "IsServiceRunning") and sm.IsServiceRunning("machoNet"):
                break
            _sleep_ms(250)
        _enforce_darwin_background_cocoa()
        try:
            import evomu_site
            evomu_site._HOOKED_LOGMODULE = False
            evomu_site._install_logmodule_hook()
        except Exception:
            pass
        try:
            import logging
            class _TraceErrHandler(logging.Handler):
                def emit(self, record):
                    if record.levelno >= logging.ERROR or record.exc_info:
                        msg = self.format(record)
                        _trace(cfg, "PYLOG_ERR %s: %s" % (record.name, msg[:800]))
            _teh = _TraceErrHandler()
            logging.getLogger().addHandler(_teh)
        except Exception:
            pass
        outcomes = _execute_all_journeys(cfg, ipc)
        ipc.notify({"cmd": "driver_finished", "count": len(outcomes)})
    except Exception:
        tb = traceback.format_exc()
        sys.stderr.write("[evomu_inclient_driver] FAILURE:\n%s\n" % tb)
        sys.stderr.flush()
        ipc.notify({"cmd": "driver_failed", "error": tb[-1500:]})
    finally:
        bg_stop[0] = True
        _enforce_darwin_background_cocoa()
        ipc.close()
        try:
            import bluepy
            bluepy.Terminate(0)
        except Exception:
            os._exit(0)


def schedule_startup():
    global _STARTED
    if _STARTED:
        return
    _STARTED = True
    try:
        import uthread
        uthread.new(run_from_startup)
    except Exception:
        import threading
        t = threading.Thread(target=run_from_startup)
        t.setDaemon(True)
        t.start()
