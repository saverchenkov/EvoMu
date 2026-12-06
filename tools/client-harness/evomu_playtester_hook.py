# -*- coding: utf-8 -*-
"""In-client Stackless Python 2.7 interactive hook for the EvoMu Autonomous Playtester.

Loaded inside the real V24.01 `exefile` process when `EVOMU_PLAYTESTER_MODE=1`.
Provides a localhost TCP JSON-RPC server that:
  1. Ensures the client logs in and enters the initial hangar/space view.
  2. Records an in-band flight recorder of client MachoNet & Quasar requests and UI modals.
  3. Inspects the live `uicore` scene graph (open windows, tabs, clickable buttons, modals, context menus).
  4. Queries live session, ship, Dogma, Destiny ballpark, warp FX (`effects.Warping`), and Quasar channel telemetry.
  5. Executes UI-first actions (widget clicks, drags, key/command shortcuts, window toggles, real-time warp,
     skill training/plan UI flows, PLEX/NES store flows, and slash command fuzzing).
"""

import __builtin__
import collections
import functools
import json
import math
import os
import re
import socket
import sys
import threading
import time
import traceback
import types as _py_types
import weakref

import evomu_inclient_helpers as H

sys.dont_write_bytecode = True

try:
    from collections import OrderedDict as _OrderedDict
except Exception:
    _OrderedDict = None

_STARTED = False
_FLIGHT_RECORDER = []
_FLIGHT_RECORDER_MAX_LEN = 1200
_FLIGHT_RECORDER_TRIM_TO = 1000
_MAX_STEP_MACHO_CALLS = 500
_FLIGHT_SEQ = 0
_CONSUMED_FLIGHT_ERR_SEQ = 0
_LAST_OBSERVED_SEQ = 0
_RECENT_MODALS = []
_RECENT_SCATTERS = []
_SCATTER_SEQ = 0
_HOOKED_REMOTESVC = False
_HOOK_RELOAD_GEN = 0
_MACHO_CALL_TASKLET_DEPTH = {}
_HYGIENE_FLIGHT_SUPPRESS_DEPTH = {}
_BOUND_OID_SERVICE_MAP = _OrderedDict() if _OrderedDict is not None else {}
_BOUND_OID_RE = re.compile(r"^N=\d+:\d+")
_TEXT_TYPES = (str, unicode) if sys.version_info[0] < 3 else (str, bytes)
_PY2_INSTANCE_TYPE = getattr(_py_types, "InstanceType", None)
_SKIP_RECORD_TYPES = tuple(
    t for t in (
        _py_types.FunctionType,
        _py_types.MethodType,
        _py_types.BuiltinFunctionType,
        _py_types.BuiltinMethodType,
        type,
        getattr(_py_types, "ClassType", None),
    )
    if t is not None
)
_QUASAR_IN_FLIGHT = {}
_QUASAR_IN_FLIGHT_SEQ = 0
_PY_INT_TYPES = (int, type(1 << 65))
_LAST_SNAPSHOT = None
_LAST_SNAPSHOT_SM = None
_LAST_SNAPSHOT_TS = 0.0


def _unwrap_pt_wrapper(fn):
    cur = fn
    for _ in range(8):
        if cur is None or getattr(cur, "_evomu_pt_wrapped", False) is not True:
            break
        nxt = getattr(cur, "_evomu_pt_orig", None)
        if nxt is None:
            raw_fn = getattr(cur, "__func__", getattr(cur, "im_func", cur))
            code = getattr(raw_fn, "__code__", getattr(raw_fn, "func_code", None))
            clos = getattr(raw_fn, "__closure__", getattr(raw_fn, "func_closure", None))
            if code is not None and clos is not None:
                for name, cell in zip(getattr(code, "co_freevars", ()), clos):
                    if name.startswith("orig_") or name.startswith("raw_orig_"):
                        try:
                            nxt = cell.cell_contents
                            break
                        except Exception:
                            pass
        if nxt is None or nxt is cur:
            break
        cur = nxt
    return cur


def _needs_pt_wrap(fn):
    if fn is None:
        return False
    if getattr(fn, "_evomu_pt_wrapped", False) is not True:
        return True
    return getattr(fn, "_evomu_pt_gen", None) != _HOOK_RELOAD_GEN


def _get_macho_tasklet_id():
    sl = sys.modules.get("stackless")
    if sl is None:
        try:
            import stackless as sl
        except Exception:
            return 0
    try:
        return id(sl.getcurrent())
    except Exception:
        return 0

_WARP_TELEMETRY = {
    "hooked": False,
    "in_warp": False,
    "started_count": 0,
    "finished_count": 0,
    "last_warp_saw_mode3": False,
    "last_warp_saw_fx_warping": False,
    "last_warp_saw_signal": False,
    "last_warp_peak_speed_mps": 0.0,
    "last_warp_samples": [],
}


def _coerce_text(val, max_len=96):
    if not isinstance(val, _TEXT_TYPES):
        return ""
    if sys.version_info[0] >= 3 and isinstance(val, bytes):
        try:
            s = val.decode("utf-8", "replace")
        except Exception:
            return ""
    elif sys.version_info[0] < 3 and isinstance(val, unicode):
        try:
            s = val.encode("utf-8", "replace")
        except Exception:
            return ""
    else:
        s = val
    return s.strip()[:max_len]


def _is_canonical_service_name(svc_name):
    s = _coerce_text(svc_name, 64)
    if not s or s in ("moniker", "bound_object", "None"):
        return False
    if s.startswith("N=") or s.isdigit():
        return False
    return True


def _normalize_oid_key(val):
    return _coerce_text(val, 96)


def _safe_own_dict(obj):
    if obj is None:
        return None
    try:
        if _PY2_INSTANCE_TYPE is not None and type(obj) is _PY2_INSTANCE_TYPE:
            # CPython 2.7 instance_getattr1 fast-paths "__dict__" without invoking __getattr__,
            # whereas object.__getattribute__ raises AttributeError on classic instances.
            d = getattr(obj, "__dict__", None)
        else:
            d = object.__getattribute__(obj, "__dict__")
        if isinstance(d, dict):
            return d
    except Exception:
        pass
    return None


def _safe_own_slot_attr(obj, attr_name, default=None):
    if obj is None:
        return default
    if _PY2_INSTANCE_TYPE is not None and type(obj) is _PY2_INSTANCE_TYPE:
        own_d = _safe_own_dict(obj)
        return own_d.get(attr_name, default) if own_d is not None else default
    try:
        return object.__getattribute__(obj, attr_name)
    except Exception:
        return default


def _safe_own_attr(obj, attr_name):
    own_d = _safe_own_dict(obj)
    if own_d is not None and attr_name in own_d:
        return own_d[attr_name]
    return _safe_own_slot_attr(obj, attr_name)


def _get_moniker_service_name(self_mon):
    try:
        for k in ("_Moniker__serviceName", "serviceName", "_serviceName", "__serviceName__"):
            sv = _safe_own_attr(self_mon, k)
            if _is_canonical_service_name(sv):
                return _coerce_text(sv, 48)
    except Exception:
        pass
    return "moniker"


def _record_bound_service_bindings_inner(obj, svc_s, _depth=0, _seen=None):
    if obj is None or _depth > 2:
        return
    if isinstance(obj, (bool, float, _PY_INT_TYPES)) or isinstance(obj, _TEXT_TYPES) or isinstance(obj, _SKIP_RECORD_TYPES):
        return
    if _seen is None:
        _seen = set()
    oid_obj = id(obj)
    if oid_obj in _seen:
        return
    _seen.add(oid_obj)

    if isinstance(obj, (tuple, list)):
        for item in obj[:8]:
            _record_bound_service_bindings_inner(item, svc_s, _depth + 1, _seen)
        return
    if isinstance(obj, dict):
        cnt = 0
        for v in obj.values():
            _record_bound_service_bindings_inner(v, svc_s, _depth + 1, _seen)
            cnt += 1
            if cnt >= 8:
                break
        return

    id_keys = (
        "objectID",
        "persistantObjectID",
        "__objectID__",
        "__persistantObjectID__",
        "_ObjectCall__objectID",
    )
    nested_keys = ("_Moniker__boundObject", "__boundObject__", "boundObject")
    own_d = _safe_own_dict(obj)
    found_keys = []
    for k in id_keys:
        v = own_d.get(k) if own_d is not None else _safe_own_slot_attr(obj, k)
        if isinstance(v, _TEXT_TYPES) and not isinstance(v, _SKIP_RECORD_TYPES):
            ks = _normalize_oid_key(v)
            if ks and _BOUND_OID_RE.match(ks):
                found_keys.append(ks)
    if own_d is not None:
        for v in own_d.values():
            if isinstance(v, _TEXT_TYPES):
                vs = _normalize_oid_key(v)
                if vs and _BOUND_OID_RE.match(vs):
                    found_keys.append(vs)
    for nk in nested_keys:
        nv = own_d.get(nk) if own_d is not None else _safe_own_slot_attr(obj, nk)
        if nv is not None:
            _record_bound_service_bindings_inner(nv, svc_s, _depth + 1, _seen)

    for fk in found_keys:
        _BOUND_OID_SERVICE_MAP.pop(fk, None)
        while len(_BOUND_OID_SERVICE_MAP) >= 4096:
            if _OrderedDict is not None and isinstance(_BOUND_OID_SERVICE_MAP, _OrderedDict):
                _BOUND_OID_SERVICE_MAP.popitem(last=False)
            else:
                for old_k in sorted(_BOUND_OID_SERVICE_MAP.keys())[:1024]:
                    _BOUND_OID_SERVICE_MAP.pop(old_k, None)
                break
        _BOUND_OID_SERVICE_MAP[fk] = svc_s


def _record_bound_service_bindings(obj, svc_name, _depth=0, _seen=None):
    try:
        if not _is_canonical_service_name(svc_name):
            return
        svc_s = _coerce_text(svc_name, 48)
        _record_bound_service_bindings_inner(obj, svc_s, _depth=_depth, _seen=_seen)
    except Exception:
        pass


def _resolve_bound_service_name(self_wrap, pid, oid):
    try:
        for k in ("serviceName", "_serviceName", "__serviceName__", "_Moniker__serviceName"):
            sv = _safe_own_attr(self_wrap, k)
            if _is_canonical_service_name(sv):
                return _coerce_text(sv, 48)
        for candidate in (oid, pid):
            ck = _normalize_oid_key(candidate)
            if ck and _BOUND_OID_RE.match(ck) and ck in _BOUND_OID_SERVICE_MAP:
                mapped = _BOUND_OID_SERVICE_MAP[ck]
                if _is_canonical_service_name(mapped):
                    return mapped
    except Exception:
        pass
    return ""


def _sanitize_flight_kwargs(raw_kw):
    if not isinstance(raw_kw, dict) or not raw_kw:
        return None
    out = {}
    for k, v in raw_kw.items():
        if len(out) >= 16:
            break
        ks = _coerce_text(k, 48)
        if not ks:
            continue
        if isinstance(v, bool):
            out[ks] = v
        elif v is None:
            out[ks] = None
        elif isinstance(v, _PY_INT_TYPES):
            out[ks] = int(v)
        elif isinstance(v, float):
            if v == v and abs(v) != float("inf"):
                out[ks] = v
        elif isinstance(v, _TEXT_TYPES):
            out[ks] = _coerce_text(v, 96)
    return out or None


def _record_flight(kind, service, method, args_summary, status, duration_ms, error="", kwargs=None):
    global _FLIGHT_SEQ
    try:
        if _HYGIENE_FLIGHT_SUPPRESS_DEPTH.get(_get_macho_tasklet_id(), 0) > 0:
            return
    except Exception:
        pass
    _FLIGHT_SEQ += 1
    entry = {
        "seq": _FLIGHT_SEQ,
        "ts": round(time.time(), 3),
        "kind": _safe_str(kind, 32),
        "service": _safe_str(service, 64),
        "method": _safe_str(method, 64),
        "args": _utf8_trunc(args_summary, 160),
        "status": _safe_str(status, 32),
        "duration_ms": round(float(duration_ms), 2),
        "error": _utf8_trunc(error, 240) if error else "",
    }
    san_kw = _sanitize_flight_kwargs(kwargs)
    if san_kw:
        entry["kwargs"] = san_kw
    _FLIGHT_RECORDER.append(entry)
    if len(_FLIGHT_RECORDER) > _FLIGHT_RECORDER_MAX_LEN:
        del _FLIGHT_RECORDER[:-_FLIGHT_RECORDER_TRIM_TO]


def _get_uicore():
    uc = getattr(__builtin__, "uicore", None)
    if uc is not None:
        return uc
    try:
        from carbonui.uicore import uicore as _uc
        return _uc
    except Exception:
        return None


def _get_message_owner():
    eve_obj = getattr(__builtin__, "eve", None)
    if eve_obj is not None and hasattr(eve_obj, "Message"):
        _wrap_message_owner(eve_obj)
        return eve_obj
    uc = _get_uicore()
    if uc is not None and hasattr(uc, "Message"):
        _wrap_message_owner(uc)
        return uc
    return None


def _format_user_error(exc):
    msg_key = getattr(exc, "msg", "") or ""
    msg_dict = getattr(exc, "dict", None)
    if isinstance(msg_dict, dict) and msg_dict.get("info"):
        label = "%s: %s" % (msg_key or "CustomInfo", msg_dict.get("info"))
    elif msg_key:
        label = "%s" % (msg_key,)
    else:
        label = str(exc)
    return "UserError(%s)" % (_safe_str(label, 120),)


def _notify_user_error(exc, async_uthread=True):
    owner = _get_message_owner()
    if owner is None:
        return False
    msg_key = getattr(exc, "msg", "") or "CustomInfo"
    msg_dict = getattr(exc, "dict", None)
    if async_uthread:
        try:
            import uthread as _ut_msg
            _ut_msg.new(owner.Message, msg_key, msg_dict)
            return True
        except Exception:
            pass
    try:
        owner.Message(msg_key, msg_dict)
        return True
    except Exception:
        return False


def _wrap_message_owner(owner):
    if owner is None or not hasattr(owner, "Message"):
        return
    orig_msg = getattr(owner, "Message", None)
    if orig_msg is None or getattr(orig_msg, "_evomu_pt_wrapped", False):
        return

    def _wrapped_msg(*args, **kwargs):
        try:
            _RECENT_MODALS.append({
                "ts": round(time.time(), 3),
                "msg_key": str(args[0]) if args else "",
                "params": repr(args[1])[:240] if len(args) > 1 else "",
            })
            if len(_RECENT_MODALS) > 40:
                del _RECENT_MODALS[:-30]
        except Exception:
            pass
        return orig_msg(*args, **kwargs)

    _wrapped_msg._evomu_pt_wrapped = True
    try:
        setattr(owner, "Message", _wrapped_msg)
    except Exception:
        pass


def _record_scatter_event(event_name, args):
    global _SCATTER_SEQ
    try:
        ename = str(event_name)
        if ename.startswith("On"):
            now_ts = round(time.time(), 3)
            args_s = repr(args)[:140]
            if _RECENT_SCATTERS:
                last = _RECENT_SCATTERS[-1]
                if last.get("event") == ename and last.get("args") == args_s and abs(now_ts - float(last.get("ts", 0.0))) < 0.005:
                    return
            _SCATTER_SEQ += 1
            _RECENT_SCATTERS.append({
                "seq": _SCATTER_SEQ,
                "ts": now_ts,
                "event": ename,
                "args": args_s,
            })
            if len(_RECENT_SCATTERS) > 120:
                del _RECENT_SCATTERS[:-90]
    except Exception:
        pass


def _is_plain_int(val):
    return isinstance(val, _PY_INT_TYPES) and not isinstance(val, bool)


def _cleanup_quasar_in_flight(now=None):
    if not _QUASAR_IN_FLIGHT:
        return 0
    cur_t = time.time() if now is None else float(now)
    stale = []
    for qid, info in list(_QUASAR_IN_FLIGHT.items()):
        if not isinstance(info, dict):
            stale.append(qid)
            continue
        deadline = float(info.get("deadline", 0.0) or 0.0)
        if deadline > 0.0 and cur_t >= deadline:
            stale.append(qid)
            continue
        chan_ref = info.get("chan_ref")
        if chan_ref is not None:
            try:
                chan = chan_ref()
            except Exception:
                chan = None
            if chan is None or getattr(chan, "_open", True) is False:
                stale.append(qid)
    for qid in stale:
        _QUASAR_IN_FLIGHT.pop(qid, None)
    return len(_QUASAR_IN_FLIGHT)


def _has_in_flight_quasar(sm, now=None):
    if _cleanup_quasar_in_flight(now) > 0:
        return True
    try:
        sm_svcs = getattr(sm, "services", None) if sm is not None else None
        pgw = sm_svcs.get("publicGatewaySvc") if isinstance(sm_svcs, dict) else None
        gw = getattr(pgw, "publicGateway", None) if pgw is not None else None
        if gw is not None and hasattr(gw, "get_request_broker_details"):
            bd = gw.get_request_broker_details()
            if isinstance(bd, dict):
                pr = bd.get("pending_requests", 0)
                ps = bd.get("pending_responses", 0)
                if (_is_plain_int(pr) and pr > 0) or (_is_plain_int(ps) and ps > 0):
                    return True
    except Exception:
        pass
    return False


def _has_in_flight_rpc(sm):
    if sum(_MACHO_CALL_TASKLET_DEPTH.values()) > 0:
        return True
    return _has_in_flight_quasar(sm)


def _alloc_quasar_flight_token(req_name, start_ts=None, timeout_sec=15.0, resp_chan=None):
    global _QUASAR_IN_FLIGHT_SEQ
    _QUASAR_IN_FLIGHT_SEQ += 1
    qid = _QUASAR_IN_FLIGHT_SEQ
    t0 = time.time() if start_ts is None else float(start_ts)
    try:
        tmo = float(timeout_sec) if timeout_sec is not None else 15.0
    except Exception:
        tmo = 15.0
    deadline = t0 + min(max(tmo, 1.0), 15.0)
    chan_ref = None
    if resp_chan is not None:
        try:
            chan_ref = weakref.ref(resp_chan)
        except TypeError:
            chan_ref = None
    _QUASAR_IN_FLIGHT[qid] = {
        "ts": t0,
        "deadline": deadline,
        "chan_ref": chan_ref,
        "method": req_name,
    }
    return qid, t0


def _format_quasar_error(exc):
    resp_prim = getattr(exc, "response_primitive", None)
    status_code = getattr(resp_prim, "status_code", None)
    if _is_plain_int(status_code):
        return "status=%d %r" % (status_code, exc)
    return repr(exc)


def _wrap_quasar_response_channel(resp_chan, req_name, mname, start_ts, timeout_sec):
    orig_recv = getattr(resp_chan, "receive", None)
    if orig_recv is None or not callable(orig_recv):
        return False
    if getattr(orig_recv, "_evomu_pt_wrapped", False):
        return True
    qid, t0 = _alloc_quasar_flight_token(
        req_name,
        start_ts=start_ts,
        timeout_sec=timeout_sec,
        resp_chan=resp_chan,
    )

    def _wrapped_receive(*r_args, **r_kwargs):
        try:
            recv_res = orig_recv(*r_args, **r_kwargs)
            dur_ms = (time.time() - t0) * 1000.0
            _record_flight("quasar", "publicGateway", _safe_str(req_name, 64), mname, "OK", dur_ms)
            return recv_res
        except Exception as exc:
            dur_ms = (time.time() - t0) * 1000.0
            _record_flight(
                "quasar",
                "publicGateway",
                _safe_str(req_name, 64),
                mname,
                "ERR",
                dur_ms,
                _format_quasar_error(exc),
            )
            raise
        finally:
            _QUASAR_IN_FLIGHT.pop(qid, None)

    _wrapped_receive._evomu_pt_wrapped = True
    _wrapped_receive._evomu_pt_orig = orig_recv
    _wrapped_receive._evomu_pt_gen = _HOOK_RELOAD_GEN
    try:
        resp_chan.receive = _wrapped_receive
        return True
    except Exception:
        _QUASAR_IN_FLIGHT.pop(qid, None)
        return False


def _install_flight_recorder_hooks(sm):
    global _HOOKED_REMOTESVC
    _disable_background_focus_deferral()
    try:
        _wrap_message_owner(_get_uicore())
        _wrap_message_owner(getattr(__builtin__, "eve", None))
    except Exception:
        pass

    if sm is not None:
        try:
            orig_scatter_no_stars = getattr(sm, "ScatterEventWithoutTheStars", None)
            if orig_scatter_no_stars is not None and not getattr(orig_scatter_no_stars, "_evomu_pt_wrapped", False):
                def _wrapped_scatter_no_stars(event_name, args, keywords=None):
                    _record_scatter_event(event_name, args)
                    return orig_scatter_no_stars(event_name, args, keywords)

                _wrapped_scatter_no_stars._evomu_pt_wrapped = True
                sm.ScatterEventWithoutTheStars = _wrapped_scatter_no_stars
        except Exception:
            pass

    try:
        from eve.client.script.ui.inflight.bracketsAndTargets.bracket_attachment_mixin import (
            BracketAttachmentMixin as _bam_cls,
            ReverseScaleDpi as _bam_rev_dpi,
            ScaleDpi as _bam_scale_dpi,
        )
        if _bam_cls is not None and not getattr(_bam_cls, "_evomu_pt_offset_guarded_v2", False):
            def _get_x_offset(self_b):
                b = getattr(self_b, "_displayX_binding", None)
                if b is None or not getattr(b, "offset", None):
                    return 0
                return _bam_rev_dpi(b.offset[0])

            def _set_x_offset(self_b, val):
                b = getattr(self_b, "_displayX_binding", None)
                if b is not None:
                    b.offset = (_bam_scale_dpi(val), 0, 0, 0)

            def _get_y_offset(self_b):
                b = getattr(self_b, "_displayY_binding", None)
                if b is None or not getattr(b, "offset", None):
                    return 0
                return _bam_rev_dpi(b.offset[0])

            def _set_y_offset(self_b, val):
                b = getattr(self_b, "_displayY_binding", None)
                if b is not None:
                    b.offset = (_bam_scale_dpi(val), 0, 0, 0)

            _bam_cls.x_offset = property(_get_x_offset, _set_x_offset)
            _bam_cls.y_offset = property(_get_y_offset, _set_y_offset)
            _bam_cls._evomu_pt_offset_guarded_v2 = True
    except Exception:
        pass

    try:
        sm_svcs = getattr(sm, "services", None) if sm is not None else None
        pgw_svc = sm_svcs.get("publicGatewaySvc") if isinstance(sm_svcs, dict) else None
        if pgw_svc is not None:
            _pg_methods = (
                "send_request",
                "send_character_request",
                "send_user_request",
                "send_blocking_character_request_and_receive_response",
                "send_blocking_user_request_and_receive_response",
            )
            for pg_mname in _pg_methods:
                cur_pg_fn = getattr(pgw_svc, pg_mname, None)
                if cur_pg_fn is not None and _needs_pt_wrap(cur_pg_fn):
                    orig_pg_fn = _unwrap_pt_wrapper(cur_pg_fn)

                    def _make_pg_wrapper(orig_fn, mname):
                        is_blocking = mname.startswith("send_blocking_")

                        def _wrapped_pg(*args, **kwargs):
                            req_obj = (
                                args[0]
                                if args
                                else (kwargs.get("request") or kwargs.get("request_payload"))
                            )
                            r_name = type(req_obj).__name__ if req_obj is not None else mname
                            timeout_sec = kwargs.get("timeout_seconds")
                            if timeout_sec is None and len(args) >= 3:
                                timeout_sec = args[2]
                            t0 = time.time()
                            qid = None
                            if is_blocking:
                                qid, t0 = _alloc_quasar_flight_token(
                                    r_name,
                                    start_ts=t0,
                                    timeout_sec=timeout_sec,
                                )
                            try:
                                res = orig_fn(*args, **kwargs)
                                if (
                                    not is_blocking
                                    and isinstance(res, tuple)
                                    and len(res) >= 2
                                    and getattr(res[1], "receive", None) is not None
                                    and _wrap_quasar_response_channel(
                                        res[1], r_name, mname, t0, timeout_sec
                                    )
                                ):
                                    return res
                                dur_ms = (time.time() - t0) * 1000.0
                                _record_flight(
                                    "quasar",
                                    "publicGateway",
                                    _safe_str(r_name, 64),
                                    mname,
                                    "OK",
                                    dur_ms,
                                )
                                return res
                            except Exception as exc:
                                dur_ms = (time.time() - t0) * 1000.0
                                _record_flight(
                                    "quasar",
                                    "publicGateway",
                                    _safe_str(r_name, 64),
                                    mname,
                                    "ERR",
                                    dur_ms,
                                    _format_quasar_error(exc),
                                )
                                raise
                            finally:
                                if qid is not None:
                                    _QUASAR_IN_FLIGHT.pop(qid, None)

                        _wrapped_pg._evomu_pt_wrapped = True
                        _wrapped_pg._evomu_pt_orig = orig_fn
                        _wrapped_pg._evomu_pt_gen = _HOOK_RELOAD_GEN
                        return _wrapped_pg

                    setattr(pgw_svc, pg_mname, _make_pg_wrapper(orig_pg_fn, pg_mname))
    except Exception:
        pass

    if _HOOKED_REMOTESVC or sm is None:
        return
    _HOOKED_REMOTESVC = True

    try:
        cur_remote = getattr(sm, "RemoteSvc", None)
        if _needs_pt_wrap(cur_remote):
            orig_remote = _unwrap_pt_wrapper(cur_remote)

            class _RemoteMethodProxy(object):
                def __init__(self, svc_name, method_name, fn):
                    self._svc = svc_name
                    self._meth = method_name
                    self._fn = fn

                def __call__(self, *args, **kwargs):
                    tid = _get_macho_tasklet_id()
                    _MACHO_CALL_TASKLET_DEPTH[tid] = _MACHO_CALL_TASKLET_DEPTH.get(tid, 0) + 1
                    t0 = time.time()
                    try:
                        res = self._fn(*args, **kwargs)
                        _record_bound_service_bindings(res, self._svc)
                        dur_ms = (time.time() - t0) * 1000.0
                        _record_flight("macho", self._svc, self._meth, repr(args)[:140], "OK", dur_ms, kwargs=kwargs)
                        return res
                    except Exception as exc:
                        dur_ms = (time.time() - t0) * 1000.0
                        _record_flight("macho", self._svc, self._meth, repr(args)[:140], "ERR", dur_ms, repr(exc), kwargs=kwargs)
                        raise
                    finally:
                        rem = _MACHO_CALL_TASKLET_DEPTH.get(tid, 1) - 1
                        if rem <= 0:
                            _MACHO_CALL_TASKLET_DEPTH.pop(tid, None)
                        else:
                            _MACHO_CALL_TASKLET_DEPTH[tid] = rem

            class _RemoteSvcProxy(object):
                def __init__(self, svc_name, inner):
                    self._svc = svc_name
                    self._inner = inner

                def __getattr__(self, name):
                    attr = getattr(self._inner, name)
                    if callable(attr) and not str(name).startswith("_"):
                        return _RemoteMethodProxy(self._svc, str(name), attr)
                    return attr

            def _wrapped_remote_svc(svc_name, *args, **kwargs):
                inner = orig_remote(svc_name, *args, **kwargs)
                if inner is None:
                    return None
                return _RemoteSvcProxy(str(svc_name), inner)

            _wrapped_remote_svc._evomu_pt_wrapped = True
            _wrapped_remote_svc._evomu_pt_orig = orig_remote
            _wrapped_remote_svc._evomu_pt_gen = _HOOK_RELOAD_GEN
            sm.RemoteSvc = _wrapped_remote_svc

        cur_proxy = getattr(sm, "ProxySvc", None)
        if _needs_pt_wrap(cur_proxy):
            orig_proxy = _unwrap_pt_wrapper(cur_proxy)

            def _wrapped_proxy_svc(svc_name, *args, **kwargs):
                inner = orig_proxy(svc_name, *args, **kwargs)
                if inner is None:
                    return None
                return _RemoteSvcProxy(str(svc_name), inner)

            _wrapped_proxy_svc._evomu_pt_wrapped = True
            _wrapped_proxy_svc._evomu_pt_orig = orig_proxy
            _wrapped_proxy_svc._evomu_pt_gen = _HOOK_RELOAD_GEN
            sm.ProxySvc = _wrapped_proxy_svc
    except Exception:
        pass

    try:
        from carbon.common.script.net import moniker as _moniker_mod
        mon_cls = getattr(_moniker_mod, "Moniker", None)
        cur_mcall = getattr(mon_cls, "MonikeredCall", None) if mon_cls is not None else None

        if _needs_pt_wrap(cur_mcall):
            orig_mcall = _unwrap_pt_wrapper(cur_mcall)
            raw_orig_mcall = getattr(orig_mcall, "__func__", getattr(orig_mcall, "im_func", orig_mcall))

            def _wrapped_monikered_call(self_mon, call, *args, **kwargs):
                svc_n = _get_moniker_service_name(self_mon)
                meth_n = str(call[0]) if isinstance(call, (tuple, list)) and len(call) > 0 else str(call)
                call_args = call[1] if isinstance(call, (tuple, list)) and len(call) > 1 else args
                call_kw = {}
                if isinstance(kwargs, dict) and kwargs:
                    call_kw.update(kwargs)
                if isinstance(call, (tuple, list)) and len(call) > 2 and isinstance(call[2], dict):
                    call_kw.update(call[2])
                tid = _get_macho_tasklet_id()
                _MACHO_CALL_TASKLET_DEPTH[tid] = _MACHO_CALL_TASKLET_DEPTH.get(tid, 0) + 1
                t0 = time.time()
                try:
                    res = raw_orig_mcall(self_mon, call, *args, **kwargs)
                    _record_bound_service_bindings(res, svc_n)
                    _record_bound_service_bindings(self_mon, svc_n)
                    dur_ms = (time.time() - t0) * 1000.0
                    _record_flight("macho", svc_n, meth_n, repr(call_args)[:140], "OK", dur_ms, kwargs=call_kw)
                    return res
                except Exception as exc:
                    dur_ms = (time.time() - t0) * 1000.0
                    _record_flight("macho", svc_n, meth_n, repr(call_args)[:140], "ERR", dur_ms, repr(exc), kwargs=call_kw)
                    raise
                finally:
                    rem = _MACHO_CALL_TASKLET_DEPTH.get(tid, 1) - 1
                    if rem <= 0:
                        _MACHO_CALL_TASKLET_DEPTH.pop(tid, None)
                    else:
                        _MACHO_CALL_TASKLET_DEPTH[tid] = rem

            _wrapped_monikered_call._evomu_pt_wrapped = True
            _wrapped_monikered_call._evomu_pt_orig = orig_mcall
            _wrapped_monikered_call._evomu_pt_gen = _HOOK_RELOAD_GEN
            mon_cls.MonikeredCall = _wrapped_monikered_call

        cur_mbind = getattr(mon_cls, "Bind", None) if mon_cls is not None else None
        if _needs_pt_wrap(cur_mbind):
            orig_mbind = _unwrap_pt_wrapper(cur_mbind)
            raw_orig_mbind = getattr(orig_mbind, "__func__", getattr(orig_mbind, "im_func", orig_mbind))

            def _wrapped_moniker_bind(self_mon, *args, **kwargs):
                svc_n = _get_moniker_service_name(self_mon)
                res = raw_orig_mbind(self_mon, *args, **kwargs)
                _record_bound_service_bindings(res, svc_n)
                _record_bound_service_bindings(self_mon, svc_n)
                return res

            _wrapped_moniker_bind._evomu_pt_wrapped = True
            _wrapped_moniker_bind._evomu_pt_orig = orig_mbind
            _wrapped_moniker_bind._evomu_pt_gen = _HOOK_RELOAD_GEN
            mon_cls.Bind = _wrapped_moniker_bind

        from carbon.common.script.net import ObjectCallGPCS as _oc_mod
        oc_wrap_cls = getattr(_oc_mod, "MachoObjectCallWrapper", None)
        cur_oc_call = getattr(oc_wrap_cls, "__call__", None) if oc_wrap_cls is not None else None
        if _needs_pt_wrap(cur_oc_call):
            orig_oc_call = _unwrap_pt_wrapper(cur_oc_call)
            raw_orig_oc_call = getattr(orig_oc_call, "__func__", getattr(orig_oc_call, "im_func", orig_oc_call))

            def _wrapped_bound_object_call(self_wrap, *args, **kwargs):
                tid = _get_macho_tasklet_id()
                if _MACHO_CALL_TASKLET_DEPTH.get(tid, 0) > 0:
                    return raw_orig_oc_call(self_wrap, *args, **kwargs)
                pid = _safe_own_attr(self_wrap, "persistantObjectID")
                oid = _safe_own_attr(self_wrap, "objectID")
                resolved_svc = _resolve_bound_service_name(self_wrap, pid, oid)
                svc_n = resolved_svc or _safe_str(pid if pid is not None else (oid if oid is not None else "bound_object"), 48)
                meth_n = _safe_str(_safe_own_attr(self_wrap, "method") or "", 48)
                call_kw = kwargs if isinstance(kwargs, dict) and kwargs else _safe_own_attr(self_wrap, "kwargs")
                _MACHO_CALL_TASKLET_DEPTH[tid] = _MACHO_CALL_TASKLET_DEPTH.get(tid, 0) + 1
                t0 = time.time()
                try:
                    res = raw_orig_oc_call(self_wrap, *args, **kwargs)
                    _record_bound_service_bindings(res, svc_n)
                    dur_ms = (time.time() - t0) * 1000.0
                    _record_flight("macho", svc_n, meth_n, repr(args)[:140], "OK", dur_ms, kwargs=call_kw)
                    return res
                except Exception as exc:
                    dur_ms = (time.time() - t0) * 1000.0
                    _record_flight("macho", svc_n, meth_n, repr(args)[:140], "ERR", dur_ms, repr(exc), kwargs=call_kw)
                    raise
                finally:
                    rem = _MACHO_CALL_TASKLET_DEPTH.get(tid, 1) - 1
                    if rem <= 0:
                        _MACHO_CALL_TASKLET_DEPTH.pop(tid, None)
                    else:
                        _MACHO_CALL_TASKLET_DEPTH[tid] = rem

            _wrapped_bound_object_call._evomu_pt_wrapped = True
            _wrapped_bound_object_call._evomu_pt_orig = orig_oc_call
            _wrapped_bound_object_call._evomu_pt_gen = _HOOK_RELOAD_GEN
            oc_wrap_cls.__call__ = _wrapped_bound_object_call
    except Exception:
        pass

    # Hook CoreServiceCall.RemoteServiceCallWithoutTheStars so client services that
    # cached sm.ProxySvc(...) / sm.RemoteSvc(...) during boot (before our sm wrapper
    # was installed, e.g. ContractsSvc.contractProxySvc) still record macho_calls
    # without double-recording calls already wrapped by _RemoteSvcProxy or Moniker.
    try:
        from carbon.common.script.net import ServiceCallGPCS as _sc_mod
        core_sc_cls = getattr(_sc_mod, "CoreServiceCall", None)
        cur_rsc_no_stars = getattr(core_sc_cls, "RemoteServiceCallWithoutTheStars", None) if core_sc_cls is not None else None
        if _needs_pt_wrap(cur_rsc_no_stars):
            orig_rsc_no_stars = _unwrap_pt_wrapper(cur_rsc_no_stars)
            raw_orig_rsc = getattr(orig_rsc_no_stars, "__func__", getattr(orig_rsc_no_stars, "im_func", orig_rsc_no_stars))

            def _wrapped_remote_service_call(self_sc, sess, nodeID, service, method, *rest, **kw):
                tid = _get_macho_tasklet_id()
                if _MACHO_CALL_TASKLET_DEPTH.get(tid, 0) > 0:
                    return raw_orig_rsc(self_sc, sess, nodeID, service, method, *rest, **kw)
                call_args = rest[0] if len(rest) > 0 else kw.get("args", ())
                call_kw = None
                if len(rest) > 1 and isinstance(rest[1], dict):
                    call_kw = rest[1]
                elif isinstance(kw.get("kwargs"), dict):
                    call_kw = kw.get("kwargs")
                elif isinstance(kw.get("keywords"), dict):
                    call_kw = kw.get("keywords")
                elif kw:
                    call_kw = dict((k, v) for (k, v) in kw.items() if k not in ("args", "kwargs", "keywords"))
                svc_n = _safe_str(service, 48) or (str(service)[:48] if service is not None else "")
                meth_n = _safe_str(method, 48) or (str(method)[:48] if method is not None else "")
                _MACHO_CALL_TASKLET_DEPTH[tid] = _MACHO_CALL_TASKLET_DEPTH.get(tid, 0) + 1
                t0 = time.time()
                try:
                    res = raw_orig_rsc(self_sc, sess, nodeID, service, method, *rest, **kw)
                    _record_bound_service_bindings(res, svc_n)
                    dur_ms = (time.time() - t0) * 1000.0
                    _record_flight("macho", svc_n, meth_n, repr(call_args)[:140], "OK", dur_ms, kwargs=call_kw)
                    return res
                except Exception as exc:
                    dur_ms = (time.time() - t0) * 1000.0
                    _record_flight("macho", svc_n, meth_n, repr(call_args)[:140], "ERR", dur_ms, repr(exc), kwargs=call_kw)
                    raise
                finally:
                    rem = _MACHO_CALL_TASKLET_DEPTH.get(tid, 1) - 1
                    if rem <= 0:
                        _MACHO_CALL_TASKLET_DEPTH.pop(tid, None)
                    else:
                        _MACHO_CALL_TASKLET_DEPTH[tid] = rem

            _wrapped_remote_service_call._evomu_pt_wrapped = True
            _wrapped_remote_service_call._evomu_pt_orig = orig_rsc_no_stars
            _wrapped_remote_service_call._evomu_pt_gen = _HOOK_RELOAD_GEN
            core_sc_cls.RemoteServiceCallWithoutTheStars = _wrapped_remote_service_call
    except Exception:
        pass

    try:
        orig_scatter = getattr(sm, "ScatterEvent", None)
        if orig_scatter is not None and not getattr(orig_scatter, "_evomu_pt_wrapped", False):
            def _wrapped_scatter(event_name, *args, **kwargs):
                _record_scatter_event(event_name, args)
                return orig_scatter(event_name, *args, **kwargs)

            _wrapped_scatter._evomu_pt_wrapped = True
            sm.ScatterEvent = _wrapped_scatter
    except Exception:
        pass


def _on_pt_warp_started(*_args, **_kwargs):
    _WARP_TELEMETRY["in_warp"] = True
    _WARP_TELEMETRY["started_count"] += 1
    _WARP_TELEMETRY["last_warp_saw_signal"] = True


def _on_pt_warp_finished(*_args, **_kwargs):
    _WARP_TELEMETRY["in_warp"] = False
    _WARP_TELEMETRY["finished_count"] += 1


def _install_warp_telemetry(sm):
    if _WARP_TELEMETRY["hooked"]:
        return
    try:
        from eve.client.script.environment.effects import warp_signals
        sig_start = getattr(warp_signals, "on_warp_activated", None) or getattr(warp_signals, "on_warp_started", None)
        if sig_start is not None:
            sig_start.connect(_on_pt_warp_started)
        warp_signals.on_warp_finished.connect(_on_pt_warp_finished)
        _WARP_TELEMETRY["hooked"] = True
    except Exception:
        pass


def _utf8_trunc(val, max_len=120):
    if val is None:
        return ""
    try:
        if sys.version_info[0] < 3:
            if isinstance(val, unicode):
                u = val
            elif isinstance(val, str):
                u = val.decode("utf-8", "replace")
            else:
                try:
                    u = unicode(val)
                except Exception:
                    u = str(val).decode("utf-8", "replace")
            if max_len is not None and max_len >= 0:
                u = u[:max_len]
            return u.encode("utf-8", "replace")
        u = str(val)
        if max_len is not None and max_len >= 0:
            return u[:max_len]
        return u
    except Exception:
        return ""


def _safe_str(val, max_len=120):
    if val is None:
        return ""
    try:
        if sys.version_info[0] < 3:
            if isinstance(val, unicode):
                u = val
            elif isinstance(val, str):
                u = val.decode("utf-8", "replace")
            else:
                try:
                    u = unicode(val)
                except Exception:
                    u = str(val).decode("utf-8", "replace")
            u = u" ".join(u.split())
            if max_len is not None and max_len >= 0:
                u = u[:max_len]
            return u.encode("utf-8", "replace")
        u = " ".join(str(val).split())
        if max_len is not None and max_len >= 0:
            return u[:max_len]
        return u
    except Exception:
        return ""


def _json_safe(obj):
    if sys.version_info[0] >= 3:
        return obj
    if obj is None or isinstance(obj, (bool, float, unicode)):
        return obj
    if isinstance(obj, (int, long)):
        return obj
    if isinstance(obj, str):
        return obj.decode("utf-8", "replace")
    if isinstance(obj, dict):
        out = {}
        for k, v in obj.items():
            if isinstance(k, str):
                sk = k.decode("utf-8", "replace")
            elif isinstance(k, unicode):
                sk = k
            else:
                try:
                    sk = unicode(k)
                except Exception:
                    sk = str(k).decode("utf-8", "replace")
            out[sk] = _json_safe(v)
        return out
    if isinstance(obj, (list, tuple)):
        return [_json_safe(x) for x in obj]
    return obj


def _to_utf8(val):
    if val is None:
        return ""
    if sys.version_info[0] < 3:
        try:
            if isinstance(val, unicode):
                return val.encode("utf-8", "replace")
            return str(val)
        except Exception:
            return ""
    try:
        return str(val)
    except Exception:
        return ""


def _to_unicode(val):
    if val is None:
        return u""
    if sys.version_info[0] < 3:
        try:
            if isinstance(val, unicode):
                return val
            if isinstance(val, str):
                return val.decode("utf-8", "replace")
            return unicode(val)
        except Exception:
            try:
                return _to_utf8(val).decode("utf-8", "replace")
            except Exception:
                return u""
    try:
        return str(val)
    except Exception:
        return ""


def _widget_abs_rect(node):
    try:
        cls_n = node.__class__.__name__ if node is not None else ""
        if "TreeViewEntry" in cls_n:
            hc = getattr(node, "topRightCont", None) or getattr(node, "headerCont", None)
            if hc is not None and not getattr(hc, "destroyed", False) and hasattr(hc, "GetAbsolute"):
                res_hc = hc.GetAbsolute()
                if isinstance(res_hc, (tuple, list)) and len(res_hc) == 4 and int(res_hc[2]) > 0 and int(res_hc[3]) > 0:
                    return int(res_hc[0]), int(res_hc[1]), int(res_hc[2]), int(res_hc[3])
        if hasattr(node, "GetAbsolute"):
            res = node.GetAbsolute()
            if isinstance(res, (tuple, list)) and len(res) == 4:
                return int(res[0]), int(res[1]), int(res[2]), int(res[3])
        l = int(getattr(node, "displayX", getattr(node, "left", 0)) or 0)
        t = int(getattr(node, "displayY", getattr(node, "top", 0)) or 0)
        w = int(getattr(node, "displayWidth", getattr(node, "width", 0)) or 0)
        h = int(getattr(node, "displayHeight", getattr(node, "height", 0)) or 0)
        return l, t, w, h
    except Exception:
        return 0, 0, 0, 0


def _widget_clipped_rect(node):
    rx, ry, rw, rh = _widget_abs_rect(node)
    if rw <= 0 or rh <= 0 or node is None:
        return rx, ry, rw, rh
    x0, y0, x1, y1 = rx, ry, rx + rw, ry + rh
    seen = set([id(node)])
    cur = getattr(node, "parent", None)
    for _ in range(24):
        if cur is None or id(cur) in seen:
            break
        seen.add(id(cur))
        cname = getattr(cur, "name", "")
        if cname == "desktop" or cname in _LAYER_SCAN_ORDER:
            break
        clip_flag = getattr(cur, "clipChildren", False)
        if isinstance(clip_flag, (bool, int)) and clip_flag:
            has_explicit_rect = (
                hasattr(cur, "GetAbsolute")
                or hasattr(cur, "width")
                or hasattr(cur, "displayWidth")
            )
            if has_explicit_rect:
                ax, ay, aw, ah = _widget_abs_rect(cur)
                if aw <= 0 or ah <= 0:
                    return rx, ry, 0, 0
                x0 = max(x0, ax)
                y0 = max(y0, ay)
                x1 = min(x1, ax + aw)
                y1 = min(y1, ay + ah)
                if x1 <= x0 or y1 <= y0:
                    return rx, ry, 0, 0
        cur = getattr(cur, "parent", None)
    return int(x0), int(y0), int(x1 - x0), int(y1 - y0)


def _is_visible(node):
    if node is None or getattr(node, "destroyed", False):
        return False
    if not getattr(node, "display", True):
        return False
    state = getattr(node, "state", None)
    # In CarbonUI (carbonui.uiconst): UI_NORMAL=0, UI_DISABLED=1, UI_HIDDEN=2, UI_PICKCHILDREN=3
    if state == 2:
        return False
    return True


def _is_pickable(node):
    if not _is_visible(node):
        return False
    state = getattr(node, "state", None)
    # When a container or widget has state == 1 (UI_DISABLED / TR2_SPS_OFF) or isDisabled,
    # Trinity skips picking the node and its entire subtree.
    if state in (1, 2):
        return False
    if getattr(node, "disabled", False) or getattr(node, "isDisabled", False):
        return False
    return True


def _is_under_widget(node, ancestor, max_depth=24):
    cur = node
    for _ in range(max_depth):
        if cur is None:
            return False
        if cur is ancestor:
            return True
        cur = getattr(cur, "parent", None)
    return False


_INERT_TOOLTIP_CLICK_BASE_CLASSES = (
    "ButtonIcon",
    "Container",
    "ContainerAutoSize",
    "LayoutGrid",
    "Base",
    "UIBase",
    "FrameWithPointer",
    "object",
)


def _find_defining_class_attr(node, attr_name):
    for cls in getattr(type(node), "__mro__", ()):
        cls_dict = getattr(cls, "__dict__", {})
        if attr_name in cls_dict:
            return (cls.__name__, cls_dict[attr_name])
    return (None, None)


def _is_inert_tooltip_click_handler(
    node,
    resolved,
    inst_dict,
    inert_eveui_wrapper,
    event_name="OnClick",
    wrapper_name="on_click_wrapper",
):
    h_fn, h_args, h_label = resolved
    if h_args or h_label != event_name or event_name in inst_dict:
        return False
    if inert_eveui_wrapper and isinstance(h_fn, functools.partial):
        if getattr(h_fn.func, "__name__", None) == wrapper_name and h_fn.args == (node,):
            return True
    defining_cls, cls_raw = _find_defining_class_attr(node, event_name)
    if defining_cls not in _INERT_TOOLTIP_CLICK_BASE_CLASSES:
        return False
    h_func = getattr(h_fn, "__func__", None)
    cls_func = getattr(cls_raw, "__func__", cls_raw)
    return (
        getattr(h_fn, "__self__", None) is node
        and h_func is not None
        and h_func is cls_func
    )


def _is_inert_eveui_method(node, inst_dict, attr_name, allow_button_icon_visual=False):
    if attr_name in inst_dict:
        hv = inst_dict.get(attr_name)
        if callable(hv) or (isinstance(hv, tuple) and len(hv) >= 1 and callable(hv[0])):
            return (False, False)
    if not callable(getattr(node, attr_name, None)):
        return (True, False)
    defining_cls, _ = _find_defining_class_attr(node, attr_name)
    if defining_cls not in _INERT_TOOLTIP_CLICK_BASE_CLASSES:
        return (False, False)
    if attr_name == "on_click":
        if hasattr(node, "_on_click") and not callable(getattr(node, "_on_click", None)):
            return (True, True)
        return (False, False)
    if allow_button_icon_visual and defining_cls == "ButtonIcon":
        return (True, True)
    return (False, False)


def _is_tooltip_panel_trigger(node):
    if node is None:
        return False
    sr_node = getattr(getattr(node, "sr", None), "node", None)
    has_loader = any(
        callable(getattr(node, attr, None))
        for attr in ("LoadTooltipPanel", "ConstructTooltipPanel", "GetTooltipPanelClassInfo")
    ) or (sr_node is not None and callable(getattr(sr_node, "LoadTooltipPanel", None)))
    if not has_loader:
        return False
    if callable(getattr(node, "func", None)) or callable(getattr(node, "cmd", None)):
        return False
    inst_dict = getattr(node, "__dict__", None) or {}
    on_click_ok, inert_on_click = _is_inert_eveui_method(node, inst_dict, "on_click")
    if not on_click_ok:
        return False
    on_md_ok, inert_on_mouse_down = _is_inert_eveui_method(
        node, inst_dict, "on_mouse_down", allow_button_icon_visual=True
    )
    if not on_md_ok:
        return False
    resolved_click = _resolve_carbon_click_handler(node, "OnClick")
    if resolved_click is not None and not _is_inert_tooltip_click_handler(
        node,
        resolved_click,
        inst_dict,
        inert_on_click,
        event_name="OnClick",
        wrapper_name="on_click_wrapper",
    ):
        return False
    resolved_md = _resolve_carbon_click_handler(node, "OnMouseDown")
    if resolved_md is not None and not _is_inert_tooltip_click_handler(
        node,
        resolved_md,
        inst_dict,
        inert_on_mouse_down,
        event_name="OnMouseDown",
        wrapper_name="on_mouse_down_wrapper",
    ):
        return False
    for hname in ("OnClick", "Click", "OnMouseDown"):
        hv = inst_dict.get(hname)
        if callable(hv) or (isinstance(hv, tuple) and len(hv) >= 1 and callable(hv[0])):
            return False
    for hname in ("Click", "OnClick", "OnMouseDown"):
        defining_cls, _ = _find_defining_class_attr(node, hname)
        if defining_cls is not None and defining_cls not in _INERT_TOOLTIP_CLICK_BASE_CLASSES:
            return False
    return True


def _is_tooltip_owner_alive(tp):
    owner = getattr(tp, "owner", None)
    if owner is None or getattr(owner, "destroyed", False):
        return False
    uic = _get_uicore()
    desktop = getattr(uic, "desktop", None) if uic is not None else None
    cur = owner
    root = None
    for _ in range(48):
        if cur is None:
            break
        if not _is_visible(cur):
            return False
        root = cur
        cur = getattr(cur, "parent", None)
    if desktop is not None and root is not desktop:
        return False
    return True


def _close_pinned_tooltip_panel(tp, th=None):
    if tp is None:
        return
    try:
        tp._evomu_pinned = False
    except Exception:
        pass
    try:
        if not getattr(tp, "destroyed", False) and callable(getattr(tp, "Close", None)):
            tp.Close()
    except Exception:
        pass
    if th is None:
        uic = _get_uicore()
        uilib = getattr(uic, "uilib", None) if uic is not None else None
        th = getattr(uilib, "tooltipHandler", None) if uilib is not None else None
    try:
        if th is not None and getattr(th, "tooltipPanel", None) is tp:
            th.tooltipPanel = None
    except Exception:
        pass


def _dismiss_pinned_tooltip_if_outside(node, close_if_owner=False):
    uic = _get_uicore()
    if uic is None:
        return False
    uilib = getattr(uic, "uilib", None)
    th = getattr(uilib, "tooltipHandler", None) if uilib is not None else None
    candidates = []
    seen_ids = set()
    if th is not None:
        tp = getattr(th, "tooltipPanel", None)
        if tp is not None:
            candidates.append(tp)
            seen_ids.add(id(tp))
    try:
        layer = getattr(uic, "layer", None)
        menu_layer = getattr(layer, "menu", None) if layer is not None else None
        for ch in list(getattr(menu_layer, "children", []) or []):
            if id(ch) in seen_ids:
                continue
            if getattr(ch, "_evomu_pinned", False) or "TooltipPanel" in getattr(getattr(ch, "__class__", None), "__name__", ""):
                candidates.append(ch)
                seen_ids.add(id(ch))
    except Exception:
        pass
    closed_owner = False
    for cand in candidates:
        if cand is None or getattr(cand, "destroyed", False):
            if th is not None and getattr(th, "tooltipPanel", None) is cand:
                try:
                    th.tooltipPanel = None
                except Exception:
                    pass
            continue
        is_pinned = bool(getattr(cand, "_evomu_pinned", False))
        owner_alive = _is_tooltip_owner_alive(cand)
        if not is_pinned and owner_alive:
            continue
        if node is not None and owner_alive and _is_under_widget(node, cand):
            continue
        is_same_owner = node is not None and owner_alive and getattr(cand, "owner", None) is node
        _close_pinned_tooltip_panel(cand, th=th)
        if close_if_owner and is_same_owner:
            closed_owner = True
    return bool(closed_owner)


def _clear_py2_exc():
    exc_clear = getattr(sys, "exc_clear", None)
    if callable(exc_clear):
        exc_clear()


def _set_uilib_mouseover(uilib, node):
    if uilib is None or node is None:
        return
    prop = getattr(type(uilib), "mouseOver", None)
    try:
        if isinstance(prop, property) and getattr(prop, "fset", None) is None:
            if hasattr(uilib, "_mouseOver"):
                try:
                    uilib._mouseOver = weakref.ref(node)
                except TypeError:
                    _clear_py2_exc()
        else:
            uilib.mouseOver = node
    except Exception:
        _clear_py2_exc()


def _prime_label_inline_link(node, uilib=None, click_x=None, click_y=None):
    """Ensure LabelCore inline <url=...> links populate _mouseOverUrl before OnClick/GetMenu."""
    if node is None:
        return
    has_inlines = getattr(node, "_inlineObjects", None)
    check_fn = getattr(node, "CheckInlines", None)
    if not has_inlines and not callable(check_fn):
        return
    if uilib is None:
        uic_p = _get_uicore()
        uilib = getattr(uic_p, "uilib", None) if uic_p is not None else None
    _set_uilib_mouseover(uilib, node)
    if callable(check_fn):
        try:
            check_fn()
        except Exception:
            _clear_py2_exc()
    if getattr(node, "_mouseOverUrl", None):
        return
    links = []
    for inl in list(has_inlines or []):
        if getattr(inl, "inlineType", None) == "link" and getattr(inl, "data", None):
            links.append(inl)
    if not links:
        return
    rx, ry, rw, _ = _widget_abs_rect(node)
    target_inl = None
    if len(links) == 1:
        target_inl = links[0]
    elif click_x is not None and click_y is not None:
        cx = int(click_x)
        cy = int(click_y)
        best_d2 = None
        for inl in links:
            ix0 = rx + float(getattr(inl, "inlineX", 0) or 0)
            ix1 = rx + float(getattr(inl, "inlineXEnd", 0) or 0)
            iy0 = ry + float(getattr(inl, "inlineY", 0) or 0)
            iy1 = iy0 + float(getattr(inl, "inlineHeight", 14) or 14)
            if ix0 <= cx <= ix1 and iy0 <= cy <= iy1:
                target_inl = inl
                break
            mx = 0.5 * (ix0 + ix1)
            my = 0.5 * (iy0 + iy1)
            d2 = (cx - mx) * (cx - mx) + (cy - my) * (cy - my)
            if best_d2 is None or d2 < best_d2:
                best_d2 = d2
                target_inl = inl
    else:
        target_inl = links[0]
    if target_inl is None:
        return
    ix0 = rx + float(getattr(target_inl, "inlineX", 0) or 0)
    ix1 = rx + float(getattr(target_inl, "inlineXEnd", 0) or 0)
    iy0 = ry + float(getattr(target_inl, "inlineY", 0) or 0)
    ih = float(getattr(target_inl, "inlineHeight", 14) or 14)
    if ix1 <= ix0 and rw > 0:
        ix1 = rx + min(rw, float(getattr(target_inl, "inlineX", 0) or 0) + 12.0)
    tx = int(0.5 * (ix0 + ix1))
    ty = int(iy0 + 0.5 * ih)
    if uilib is not None:
        try:
            uilib.x = tx
            uilib.y = ty
        except Exception:
            _clear_py2_exc()
        _set_uilib_mouseover(uilib, node)
    if callable(check_fn):
        try:
            check_fn()
        except Exception:
            _clear_py2_exc()
    if not getattr(node, "_mouseOverUrl", None):
        try:
            node._mouseOverUrl = target_inl.data
        except Exception:
            _clear_py2_exc()


def _trigger_tooltip_panel(node):
    uic = _get_uicore()
    if uic is None:
        return None
    uilib = getattr(uic, "uilib", None)
    th = getattr(uilib, "tooltipHandler", None) if uilib is not None else None
    if th is None:
        return None
    try:
        uilib.leftbtn = 0
    except Exception:
        _clear_py2_exc()
    _set_uilib_mouseover(uilib, node)
    try:
        th.lastMouseOver = None
    except Exception:
        _clear_py2_exc()
    prev_tp = getattr(th, "tooltipPanel", None)
    if prev_tp is not None and not getattr(prev_tp, "destroyed", False):
        try:
            prev_tp._evomu_pinned = False
            if callable(getattr(prev_tp, "Close", None)):
                prev_tp.Close()
            th.tooltipPanel = None
        except Exception:
            pass
    loaded = False
    if hasattr(th, "_LoadTooltipPanel"):
        th._LoadTooltipPanel(node, True)
        tp = getattr(th, "tooltipPanel", None)
        if tp is not None and not getattr(tp, "destroyed", False) and getattr(tp, "children", None):
            loaded = True
    elif hasattr(th, "LoadTooltipImmediate"):
        th.LoadTooltipImmediate()
        tp = getattr(th, "tooltipPanel", None)
        loaded = tp is not None and not getattr(tp, "destroyed", False)
    if not loaded:
        return None
    tp = getattr(th, "tooltipPanel", None)
    if tp is not None and not getattr(tp, "destroyed", False):
        try:
            from eve.client.script.ui.control.pointerPanel import RefreshPanelPosition
            RefreshPanelPosition(tp)
        except Exception:
            pass
        try:
            tp.opacity = 1.0
        except Exception:
            pass
        try:
            for _mname in ("IsMouseInside", "IsOwnerPickable"):
                _orig = getattr(tp, _mname, None)
                if callable(_orig) and not getattr(tp, "_evomu_wrapped_" + _mname, False):
                    def _make_pinned(_fn=_orig, _tp=tp, _th=th):
                        def _wrapped(*a, **kw):
                            if getattr(_tp, "_evomu_pinned", False) and not getattr(_tp, "destroyed", False):
                                if not _is_tooltip_owner_alive(_tp):
                                    _close_pinned_tooltip_panel(_tp, th=_th)
                                    return False
                                return True
                            return _fn(*a, **kw)
                        return _wrapped
                    setattr(tp, _mname, _make_pinned())
                    setattr(tp, "_evomu_wrapped_" + _mname, True)
            tp._evomu_pinned = True
        except Exception:
            pass
        return "OpenTooltipPanel(%s)" % (_safe_str(getattr(node, "name", ""), 48),)
    return None


def _strip_tags(text):
    if not text:
        return ""
    u = _to_unicode(text)
    try:
        u = u.replace(u"<t>", u" ").replace(u"<br>", u" ")
    except Exception:
        pass
    out = []
    in_tag = 0
    for ch in u:
        if ch == u"<":
            in_tag += 1
        elif ch == u">" and in_tag > 0:
            in_tag -= 1
        elif in_tag == 0:
            out.append(ch)
    res = u" ".join(u"".join(out).split())
    if sys.version_info[0] < 3 and isinstance(res, unicode):
        return res.encode("utf-8", "replace")
    return res


def _is_ancestor_chain_visible(sub_node, stop_at=None):
    cur = sub_node
    for _ in range(5):
        if cur is None or cur is stop_at:
            break
        if not _is_visible(cur):
            return False
        cur = getattr(cur, "parent", None)
    return True


def _extract_widget_label(node):
    if node is None:
        return ""
    col_lbls = getattr(node, "columnLabels", None)
    if isinstance(col_lbls, (list, tuple)) and col_lbls:
        col_parts = []
        try:
            for cl in col_lbls:
                if not _is_visible(cl):
                    continue
                ct = _strip_tags(_safe_str(getattr(cl, "text", None), 120))
                if ct and ct != "-" and not ct.startswith("<") and ct not in col_parts:
                    col_parts.append(ct)
        except Exception:
            pass
        if col_parts:
            return _safe_str(" | ".join(col_parts[:4]), 90)
    for attr in ("text", "caption", "label", "_label_text", "rawText", "hint"):
        val = getattr(node, attr, None)
        if val is None or callable(val):
            continue
        if hasattr(val, "text") and not isinstance(val, (str, unicode)):
            if not _is_ancestor_chain_visible(val, node):
                continue
            val = getattr(val, "text", None)
        s = _strip_tags(_safe_str(val, 120))
        if s and not s.startswith("<"):
            return _safe_str(s, 80)
    for child_obj_attr in ("_label", "label", "caption", "title", "_message_label"):
        sub_obj = getattr(node, child_obj_attr, None)
        if sub_obj is not None and not isinstance(sub_obj, (str, unicode)):
            if not _is_ancestor_chain_visible(sub_obj, node):
                continue
            s = _strip_tags(_safe_str(getattr(sub_obj, "text", None), 120))
            if s:
                return _safe_str(s, 80)
    sr = getattr(node, "sr", None)
    if sr is not None:
        for sub in ("label", "caption", "text"):
            sub_node = getattr(sr, sub, None)
            if sub_node is not None:
                if not isinstance(sub_node, (str, unicode)) and not _is_ancestor_chain_visible(sub_node, node):
                    continue
                s = _strip_tags(_safe_str(getattr(sub_node, "text", sub_node), 120))
                if s and not s.startswith("<"):
                    return _safe_str(s, 80)
        sr_node = getattr(sr, "node", None)
        if sr_node is not None:
            for k in ("label", "name", "text", "caption"):
                v = sr_node.get(k) if isinstance(sr_node, dict) else getattr(sr_node, k, None)
                s = _strip_tags(_safe_str(v, 120))
                if s and not s.startswith("<"):
                    return _safe_str(s, 80)
    children = getattr(node, "children", None)
    if children:
        parts = []
        try:
            for ch in list(children)[:8]:
                if not _is_visible(ch):
                    continue
                ch_txt = getattr(ch, "text", None)
                if ch_txt and not callable(ch_txt):
                    s = _strip_tags(_safe_str(ch_txt, 120))
                    if s and not s.startswith("<") and s not in parts:
                        parts.append(s)
                for gch in list(getattr(ch, "children", []) or [])[:6]:
                    if not _is_visible(gch):
                        continue
                    g_txt = getattr(gch, "text", None)
                    if g_txt and not callable(g_txt):
                        s = _strip_tags(_safe_str(g_txt, 120))
                        if s and not s.startswith("<") and s not in parts:
                            parts.append(s)
        except Exception:
            pass
        if parts:
            return _safe_str(" | ".join(parts[:3]), 80)
    nm = _safe_str(getattr(node, "name", ""), 80)
    if nm and nm not in ("main", "cont", "underlay", "wrapper", "content"):
        return nm
    return ""


_NON_INTERACTIVE_CONTAINER_CLASSES = (
    "Container",
    "ContainerAutoSize",
    "Fill",
    "Frame",
    "Sprite",
    "Transform",
    "Line",
    "GridContainer",
    "FlowContainer",
    "ScrollContainer",
    "StretchSpriteHorizontal",
    "StretchSpriteVertical",
    "WindowUnderlay",
    "ButtonUnderlay",
    "CheckboxUnderlay",
    "WindowControlButton",
    "DefaultWindowHeader",
    "WindowStackHeader",
    "TabGroup",
    "ToggleButtonGroup",
    "StationButtonGrid",
    "ButtonWrapper",
    "ButtonGroup",
)


def _has_real_click_handler(node):
    if node is None:
        return False
    if _is_editable_input_node(node):
        return True
    cls_name = node.__class__.__name__
    if cls_name in _NON_INTERACTIVE_CONTAINER_CLASSES or cls_name.endswith("Underlay"):
        return False
    if cls_name.endswith("Wnd") or cls_name.endswith("Window") or cls_name.endswith("WindowStack") or hasattr(node, "windowID"):
        return False
    try:
        if hasattr(node, "HasEventHandler"):
            if node.HasEventHandler("OnClick") or node.HasEventHandler("OnDblClick"):
                return True
    except Exception:
        pass
    if (
        hasattr(node, "Click")
        or getattr(node, "func", None) is not None
        or callable(getattr(node, "on_click", None))
        or callable(getattr(node, "on_double_click", None))
    ):
        return True
    ctrl_node = getattr(node, "controller", None)
    if ctrl_node is not None and (
        callable(getattr(ctrl_node, "on_click", None))
        or callable(getattr(ctrl_node, "on_double_click", None))
    ):
        return True
    if any(
        k in cls_name
        for k in (
            "Button",
            "Tab",
            "Entry",
            "MenuEntry",
            "Checkbox",
            "Combo",
            "Slot",
            "Card",
            "Btn",
            "Header",
            "Link",
            "RadioButton",
            "Slider",
            "TextField",
            "SearchInput",
        )
    ):
        return True
    return False


_LAYER_SCAN_ORDER = (
    "menu",
    "modal",
    "systemmenu",
    "utilmenu",
    "abovemain",
    "main",
    "sidePanels",
    "sidepanels",
    "neocom",
    "alwaysvisible",
    "viewstate",
    "hangar",
    "station",
    "inflight",
    "charsel",
)


def _iter_visible_layers(uicore):
    seen = set()
    layers = getattr(uicore, "layer", None)
    if layers is not None:
        for lname in _LAYER_SCAN_ORDER:
            lobj = getattr(layers, lname, None)
            if lobj is not None and id(lobj) not in seen and _is_visible(lobj):
                seen.add(id(lobj))
                yield lname, lobj
    desktop = getattr(uicore, "desktop", None)
    if desktop is not None:
        for ch in list(getattr(desktop, "children", []) or []):
            if ch is None or id(ch) in seen or not _is_visible(ch):
                continue
            cname = _safe_str(getattr(ch, "name", ""), 48)
            if cname in ("l_hint", "l_dragging", "l_loading", "l_loadingFill", "l_mloading", "l_videoOverlay"):
                continue
            seen.add(id(ch))
            yield (cname[2:] if cname.startswith("l_") else cname), ch


def _auto_position_structure_deployment(w):
    """Ensure StructurePlacementEntity is at a valid conflict-free 3D offset in headless mode."""
    try:
        sm_obj = getattr(__builtin__, "sm", None)
        sd_svc = getattr(sm_obj, "services", {}).get("structureDeployment") if sm_obj is not None else None
        if sd_svc is None and sm_obj is not None and hasattr(sm_obj, "GetService"):
            sd_svc = sm_obj.GetService("structureDeployment")
        entity = getattr(sd_svc, "entity", None) if sd_svc is not None else None
        if entity is not None and hasattr(entity, "FindDeploymentConflict"):
            if entity.FindDeploymentConflict() is not None:
                base_dist = float(getattr(entity, "radius", 10000.0) or 10000.0) + 15000.0
                for extra in (0.0, 20000.0, 50000.0, 100000.0, 200000.0, 400000.0):
                    dist = min(750000.0, base_dist + extra)
                    found_valid = False
                    for deg in (0, 45, 90, 135, 180, 225, 270, 315):
                        rad = deg * 0.017453292519943295
                        pos = (dist * math.cos(rad), 0.0, dist * math.sin(rad))
                        for m_attr in ("model_valid", "model_invalid", "model_refinary_invalid", "model"):
                            m_obj = getattr(entity, m_attr, None)
                            tc = getattr(m_obj, "translationCurve", None) if m_obj is not None else None
                            if tc is not None:
                                tc.value = pos
                        if entity.FindDeploymentConflict() is None:
                            found_valid = True
                            break
                    if found_valid:
                        if hasattr(entity, "UpdateModel"):
                            entity.UpdateModel()
                        if w is not None and hasattr(w, "TriggerUIForValidLocation"):
                            w.TriggerUIForValidLocation()
                        break
        sched = getattr(w, "scheduleCont", None) if w is not None else None
        if sched is not None and not getattr(sched, "destroyed", False) and _is_visible(sched):
            if hasattr(sched, "GetGivenName") and len(sched.GetGivenName() or "") < 3:
                name_edit = getattr(sched, "nameEdit", None)
                prefix = getattr(sched, "ssPrefix", "") or getattr(name_edit, "prefix", "") or ""
                if name_edit is not None and hasattr(name_edit, "SetValue"):
                    default_name = prefix + "Citadel"
                    name_edit.SetValue(default_name)
                    if hasattr(w, "OnNameChanged"):
                        w.OnNameChanged()
    except Exception:
        _clear_py2_exc()


def _is_effectively_opaque(node, root=None, max_depth=24):
    """Return True when node and ancestors up to root are visible and cumulative opacity > 0.01."""
    cur = node
    eff = 1.0
    for _ in range(max_depth):
        if cur is None:
            return True
        try:
            if not _is_visible(cur):
                return False
            op = getattr(cur, "opacity", None)
            if op is not None and not isinstance(op, bool) and isinstance(op, _PY_INT_TYPES + (float,)):
                fop = float(op)
                if math.isnan(fop) or math.isinf(fop):
                    return False
                eff *= min(1.0, fop)
                if eff <= 0.01:
                    return False
            if root is not None and cur is root:
                return True
            cur = getattr(cur, "parent", None)
        except Exception:
            _clear_py2_exc()
            return False
    return True


def _inspect_window_content(w):
    """Inspect bounded visible tabs, rows, loading indicators, and sample text labels inside a window."""
    summary = {
        "has_loading": False,
        "has_error": False,
        "tab_count": 0,
        "row_count": 0,
        "text_count": 0,
        "populated_count": 0,
        "sample_texts": [],
    }
    if w is None or getattr(w, "destroyed", False):
        return summary
    if bool(getattr(w, "loading", False) or getattr(w, "isLoading", False)):
        summary["has_loading"] = True
    wcap = _strip_tags(_safe_str(getattr(w, "caption", "") or "", 100)).strip().lower()
    seen = set()
    samples = []
    tab_count = 0
    row_count = 0
    text_count = 0
    queue = [(w, 0)]
    visited = 0
    skip_chrome = ("DefaultWindowHeader", "WindowUnderlay", "WindowControlButton", "StretchSpriteHorizontal", "StretchSpriteVertical")
    while queue and visited < 400:
        node, depth = queue.pop(0)
        if node is None or id(node) in seen or getattr(node, "destroyed", False):
            continue
        seen.add(id(node))
        if node is not w and not _is_visible(node):
            continue
        cls_n = node.__class__.__name__
        if node is not w and cls_n in skip_chrome:
            continue
        visited += 1
        nname = _safe_str(getattr(node, "name", ""), 64).lower()
        cls_l = cls_n.lower()
        if (
            "loadingwheel" in cls_l
            or nname in ("loading", "loadingwheel", "loadingindicator", "busyindicator")
        ) and _is_effectively_opaque(node, w):
            summary["has_loading"] = True
        if hasattr(node, "GetNodes"):
            try:
                nodes = node.GetNodes() or []
                row_count += len(nodes)
            except Exception:
                pass
        if hasattr(node, "tabs") and isinstance(getattr(node, "tabs", None), (list, tuple)):
            try:
                tab_count += len(getattr(node, "tabs") or ())
            except Exception:
                pass
        if node is not w and ("tab" in cls_l and "tabgroup" not in cls_l):
            tab_count += 1
        elif node is not w and any(cls_l.endswith(suf) for suf in ("entry", "row", "order", "item", "notificationentry", "skillentry", "servicebtn")):
            row_count += 1
        raw_txt = getattr(node, "text", None)
        if raw_txt and not callable(raw_txt) and not isinstance(raw_txt, (bool, int, float)):
            clean_txt = _strip_tags(_safe_str(raw_txt, 100)).strip()
            low_txt = clean_txt.lower()
            if clean_txt:
                if low_txt in ("loading", "loading...", "please wait", "loading data..."):
                    if _is_effectively_opaque(node, w):
                        summary["has_loading"] = True
                elif any(err_k in low_txt for err_k in ("error loading", "failed to load", "unable to load", "unexpected error")):
                    summary["has_error"] = True
                elif low_txt != wcap and low_txt not in ("x", "?", "-", "_"):
                    text_count += 1
                    if clean_txt not in samples and len(samples) < 10:
                        samples.append(clean_txt[:60])
        if depth < 16:
            for ch in list(getattr(node, "children", []) or [])[:50]:
                if id(ch) not in seen:
                    queue.append((ch, depth + 1))
    summary["tab_count"] = int(tab_count)
    summary["row_count"] = int(row_count)
    summary["text_count"] = int(text_count)
    summary["populated_count"] = int(tab_count + row_count + text_count)
    summary["sample_texts"] = samples
    return summary


def _extract_window_filter_state(w):
    """Read active quick-filter input and filter chip labels from an open window without remote RPCs."""
    if w is None or getattr(w, "destroyed", False):
        return "", []
    qf_val = ""
    try:
        qf_obj = getattr(w, "quickFilter", None)
        if qf_obj is not None:
            for attr in ("GetQuickFilterInput", "GetValue"):
                fn = getattr(qf_obj, attr, None)
                if callable(fn):
                    try:
                        raw_q = fn()
                        if raw_q:
                            qf_val = _strip_tags(_safe_str(raw_q, 64)).strip()
                            if qf_val:
                                break
                    except Exception:
                        pass
            if not qf_val:
                for attr in ("lastStrFilter", "quickFilterInput"):
                    raw_q = getattr(qf_obj, attr, None)
                    if raw_q:
                        qf_val = _strip_tags(_safe_str(raw_q, 64)).strip()
                        if qf_val:
                            break
    except Exception:
        qf_val = ""
    active_filters = []
    try:
        af_fn = getattr(w, "GetActiveFilters", None)
        raw_afs = af_fn() if callable(af_fn) else None
        if isinstance(raw_afs, (list, tuple, set)):
            for af in list(raw_afs)[:8]:
                if isinstance(af, (tuple, list)) and af:
                    lbl = _safe_str(af[0], 40)
                elif isinstance(af, dict):
                    lbl = _safe_str(af.get("name") or af.get("label") or af.get("filterName") or "", 40)
                else:
                    lbl = _safe_str(getattr(af, "name", None) or getattr(af, "label", None) or af, 40)
                lbl = _strip_tags(lbl).strip()
                if lbl and lbl not in active_filters:
                    active_filters.append(lbl)
    except Exception:
        active_filters = []
    return qf_val, active_filters


def _resolve_secondary_view_surface(vs, sec_vi, uicore=None, sec_name_hint=""):
    """Resolve `(sec_view_obj, sec_layer)` for an active ViewState secondary view."""
    sec_name = sec_name_hint or (_safe_str(getattr(sec_vi, "name", "") or "", 48) if sec_vi is not None else "")
    sec_view_obj = getattr(sec_vi, "view", None) if sec_vi is not None else None
    if sec_view_obj is None and vs is not None and sec_name and hasattr(vs, "GetView"):
        try:
            sec_view_obj = vs.GetView(sec_name)
        except Exception:
            sec_view_obj = None
    if sec_view_obj is None and vs is not None:
        sec_view_obj = getattr(vs, "secondaryView", None)
    sec_layer = getattr(sec_view_obj, "layer", None) if sec_view_obj is not None else None
    if sec_layer is None and sec_vi is not None:
        sec_layer = getattr(sec_vi, "layer", None)
    if sec_layer is None and sec_name:
        uc = uicore if uicore is not None else _get_uicore()
        layers = getattr(uc, "layer", None) if uc is not None else None
        if layers is not None:
            cand = getattr(layers, sec_name, None)
            if cand is not None and not getattr(cand, "destroyed", False) and _is_visible(cand):
                sec_layer = cand
            if sec_layer is None:
                vs_lyr = getattr(layers, "viewstate", None)
                if vs_lyr is not None:
                    sec_tok = _normalize_window_tok(sec_name)
                    for ch in list(getattr(vs_lyr, "children", []) or []):
                        if ch is None or getattr(ch, "destroyed", False) or not _is_visible(ch):
                            continue
                        cname = _safe_str(getattr(ch, "name", "") or "", 64)
                        ctok = _normalize_window_tok(cname[2:] if cname.startswith("l_") else cname)
                        if ctok == sec_tok or (sec_tok and sec_tok in ctok):
                            sec_layer = ch
                            break
    if sec_layer is None and sec_view_obj is None and vs is not None:
        sec_view_obj = getattr(vs, "activeView", None)
    if sec_layer is None and sec_view_obj is not None:
        sec_layer = getattr(sec_view_obj, "layer", None)
    return sec_view_obj, sec_layer


def _collect_charsel_slots(cs_layer):
    """Collect deduplicated character slot widgets across V24 and legacy charsel layouts."""
    if cs_layer is None:
        return []
    out = []
    seen = set()

    def _add(sl):
        if sl is None or id(sl) in seen:
            return
        if "emptyslot" in sl.__class__.__name__.lower():
            return
        seen.add(id(sl))
        out.append(sl)

    for sl in list(getattr(cs_layer, "slots", None) or []):
        _add(sl)
    slots_by_cid = getattr(cs_layer, "slotsByCharID", None)
    if isinstance(slots_by_cid, dict):
        for _, sl in sorted(slots_by_cid.items(), key=lambda kv: str(kv[0])):
            _add(sl)
    for sl in list(getattr(cs_layer, "characterSlotList", None) or []):
        _add(sl)
    slots_by_idx = getattr(cs_layer, "slotsByIdx", None)
    if isinstance(slots_by_idx, dict):
        for _, sl in sorted(slots_by_idx.items(), key=lambda kv: str(kv[0])):
            _add(sl)
    return out


def _lookup_eveowner_name(cid_i):
    if not cid_i:
        return ""
    try:
        cinfo = getattr(__builtin__, "cfg", None)
        eveowners = getattr(cinfo, "eveowners", None)
        if eveowners is not None and hasattr(eveowners, "GetIfExists"):
            owner = eveowners.GetIfExists(cid_i)
            return _safe_str(getattr(owner, "name", "") or "", 64).strip()
    except Exception:
        pass
    return ""


def _extract_charsel_detail_name(det):
    if det is None:
        return ""
    for candidate in (det, getattr(det, "charDetails", None)):
        if candidate is None:
            continue
        raw = (
            getattr(candidate, "characterName", None)
            or (candidate.get("characterName") if isinstance(candidate, dict) else None)
            or getattr(candidate, "name", None)
            or (candidate.get("name") if isinstance(candidate, dict) else None)
            or ""
        )
        cleaned = _strip_tags(_safe_str(raw, 64)).strip()
        if cleaned:
            return cleaned
    return ""


def _extract_charsel_slot_cid(sl):
    if sl is None:
        return 0
    cd = getattr(sl, "characterDetails", None) or getattr(sl, "charDetails", None)
    inner_cd = getattr(cd, "charDetails", None) if cd is not None else None
    cid_val = getattr(sl, "charID", None) or getattr(sl, "characterID", None)
    if cid_val is None and cd is not None:
        cid_val = getattr(cd, "charID", None) or getattr(cd, "characterID", None)
    if cid_val is None and inner_cd is not None:
        cid_val = getattr(inner_cd, "characterID", None) or getattr(inner_cd, "charID", None)
    try:
        return int(cid_val) if cid_val else 0
    except Exception:
        return 0


def _inspect_charsel_state(sm):
    """Read visible character-selection UI slots/characters without issuing remote RPCs."""
    out = {"active": False, "characters": [], "names": [], "slot_count": 0}
    uc = _get_uicore()
    layers = getattr(uc, "layer", None) if uc is not None else None
    cs = getattr(layers, "charsel", None) if layers is not None else None
    is_open = bool(cs is not None and (getattr(cs, "isopen", False) or _is_visible(cs)))
    vs = getattr(sm, "services", {}).get("viewState") if sm is not None else None
    if not is_open and vs is not None and hasattr(vs, "GetCurrentViewInfo"):
        try:
            vi = vs.GetCurrentViewInfo()
            is_open = bool(getattr(vi, "name", None) == "charsel")
        except Exception:
            pass
    out["active"] = is_open
    if cs is None:
        return out
    seen_cids = set()
    seen_names = set()
    chars = []
    slots = _collect_charsel_slots(cs)
    out["slot_count"] = len(slots)

    def _record_char(cid_i, cname):
        clean_name = _strip_tags(_safe_str(cname, 64)).strip() if cname else ""
        if not clean_name and cid_i:
            clean_name = _lookup_eveowner_name(cid_i)
        if cid_i and cid_i not in seen_cids:
            seen_cids.add(cid_i)
            chars.append({"character_id": cid_i, "name": clean_name})
            if clean_name and clean_name not in seen_names:
                seen_names.add(clean_name)
        elif cid_i and clean_name:
            for existing in chars:
                if existing.get("character_id") == cid_i and not existing.get("name"):
                    existing["name"] = clean_name
                    break
            if clean_name not in seen_names:
                seen_names.add(clean_name)
        elif clean_name and clean_name not in seen_names:
            seen_names.add(clean_name)

    cs_data = getattr(cs, "characterSelectionData", None)
    if cs_data is None and sm is not None:
        svcs_cs = getattr(sm, "services", None)
        cc_svc = svcs_cs.get("cc") if isinstance(svcs_cs, dict) else None
        if cc_svc is not None:
            cs_data = getattr(cc_svc, "characterSelectionData", None)
    details_map = getattr(cs_data, "details", None) if cs_data is not None else None
    if isinstance(details_map, dict):
        for cid, det in details_map.items():
            try:
                cid_i = int(cid)
            except Exception:
                continue
            _record_char(cid_i, _extract_charsel_detail_name(det))

    for ch_row in list(getattr(cs, "chars", None) or []):
        cid_r = getattr(ch_row, "characterID", None) or getattr(ch_row, "charID", None)
        if cid_r is None and isinstance(ch_row, dict):
            cid_r = ch_row.get("characterID") or ch_row.get("charID")
        try:
            cid_i = int(cid_r) if cid_r else 0
        except Exception:
            cid_i = 0
        if cid_i:
            _record_char(cid_i, _extract_charsel_detail_name(ch_row))

    for sl in slots:
        cd = getattr(sl, "characterDetails", None) or getattr(sl, "charDetails", None)
        cid_i = _extract_charsel_slot_cid(sl)
        name_lbl = getattr(sl, "characterNameLabel", None)
        cname = _strip_tags(_safe_str(getattr(name_lbl, "text", None) or "", 64)).strip() if name_lbl is not None else ""
        if not cname:
            cname = _safe_str(getattr(sl, "characterName", None) or "", 64).strip()
        if not cname and cd is not None:
            cname = _extract_charsel_detail_name(cd)
        if not cname and cid_i:
            cname = _lookup_eveowner_name(cid_i)
        if not cname and (cid_i or cd is not None):
            lbl = _extract_widget_label(sl)
            cname = lbl.split("|")[0].strip() if lbl else ""
        if cid_i or cname:
            _record_char(cid_i, cname)

    out["characters"] = chars
    out["names"] = [c["name"] for c in chars if c.get("name")] or sorted(seen_names)
    return out


def _is_window_minimized(wnd):
    if wnd is None:
        return False
    try:
        return bool(getattr(wnd, "minimized", False) or (hasattr(wnd, "IsMinimized") and wnd.IsMinimized()))
    except Exception:
        return False


def _is_chain_visible(node, stop_at=None, max_depth=24, allow_minimized=False):
    cur = node
    for _ in range(max_depth):
        if cur is None:
            break
        cur_min = _is_window_minimized(cur)
        if cur_min and not allow_minimized:
            return False
        if cur is stop_at:
            return _is_visible(cur) or (allow_minimized and cur_min)
        if not _is_visible(cur) and not (allow_minimized and cur_min):
            return False
        cur = getattr(cur, "parent", None)
    return True


def _maximize_dscan_surface(ds_cont, ds_host):
    maximized = False
    targets = [ds_host] if (ds_cont is ds_host) else [ds_host, ds_cont]
    for target_node in targets:
        if target_node is None or not _is_window_minimized(target_node):
            continue
        if hasattr(target_node, "Maximize"):
            try:
                target_node.Maximize()
                maximized = True
            except Exception:
                pass
    if maximized:
        H._sleep_ms(300)


def _collect_dscan_candidate_roots(uicore):
    win_roots = []
    layer_roots = []
    seen = set()

    def _add(bucket, obj):
        if obj is not None and id(obj) not in seen and not getattr(obj, "destroyed", False):
            seen.add(id(obj))
            bucket.append(obj)

    if uicore is not None:
        reg = getattr(uicore, "registry", None)
        if reg is not None and hasattr(reg, "GetWindows"):
            try:
                for w in list(reg.GetWindows() or []):
                    _add(win_roots, w)
            except Exception:
                pass
    for mod_path, cls_name in (
        ("eve.client.script.ui.inflight.scannerFiles.directionalScannerWindow", "DirectionalScanner"),
        ("eve.client.script.ui.shared.mapView.solarSystemViewPanel", "SolarSystemViewPanel"),
    ):
        try:
            mod = __import__(mod_path, fromlist=[cls_name])
            cls_obj = getattr(mod, cls_name, None)
            if cls_obj is not None and hasattr(cls_obj, "GetIfOpen"):
                _add(win_roots, cls_obj.GetIfOpen())
        except Exception:
            pass
    if uicore is not None:
        for _, lobj in _iter_visible_layers(uicore):
            try:
                for ch in list(getattr(lobj, "children", []) or []):
                    _add(win_roots, ch)
            except Exception:
                pass
            _add(layer_roots, lobj)
    return win_roots + layer_roots


def _find_solar_system_map_panel(uicore=None, include_minimized=False):
    if uicore is None:
        uicore = _get_uicore()
    for w in _collect_dscan_candidate_roots(uicore):
        is_min = _is_window_minimized(w)
        if is_min and not include_minimized:
            continue
        if not _is_visible(w) and not (is_min and include_minimized):
            continue
        wid = _safe_str(getattr(w, "windowID", None) or getattr(w, "name", ""), 64)
        cls_n = w.__class__.__name__
        if wid == "solar_system_map_panel" or cls_n == "SolarSystemViewPanel" or hasattr(w, "mapView"):
            return w
    return None


def _find_directional_scanner_surface(uicore=None, include_minimized=False):
    """Locate visible standalone DirectionalScanner or embedded DirectionalScannerPalette.

    Returns (kind, container, host_window, is_minimized) or (None, None, None, False).
    """
    if uicore is None:
        uicore = _get_uicore()
    roots = _collect_dscan_candidate_roots(uicore)

    for w in roots:
        wid = _safe_str(getattr(w, "windowID", None) or getattr(w, "name", ""), 64)
        cls_n = w.__class__.__name__
        is_standalone = bool(
            wid == "directionalScannerWindow"
            or cls_n == "DirectionalScanner"
            or (cls_n.startswith("DirectionalScanner") and "Palette" not in cls_n)
        )
        if not is_standalone:
            continue
        is_min = _is_window_minimized(w)
        if is_min and not include_minimized:
            continue
        if _is_visible(w) or (is_min and include_minimized):
            return ("standalone", w, w, is_min)

    for host in roots:
        is_host_min = _is_window_minimized(host)
        if is_host_min and not include_minimized:
            continue
        if not _is_visible(host) and not (is_host_min and include_minimized):
            continue
        mv = getattr(host, "mapView", None)
        pal = getattr(mv, "directionalScannerPalette", None) if mv is not None else None
        if pal is None:
            pal = getattr(host, "directionalScannerPalette", None)
        if pal is None:
            q = [(host, 0)]
            q_seen = set()
            while q and len(q_seen) < 300:
                cur, depth = q.pop(0)
                if cur is None or id(cur) in q_seen or getattr(cur, "destroyed", False):
                    continue
                q_seen.add(id(cur))
                if cur is not host:
                    cur_min = _is_window_minimized(cur)
                    if cur_min and not include_minimized:
                        continue
                    if not _is_visible(cur) and not (cur_min and include_minimized):
                        continue
                cur_cls = cur.__class__.__name__
                cur_name = _safe_str(getattr(cur, "name", ""), 64)
                if cur_cls == "DirectionalScannerPalette" or cur_name == "DirectionalScannerPalette":
                    pal = cur
                    break
                if depth < 14 and "Marker" not in cur_cls and "Bracket" not in cur_cls:
                    for ch in list(getattr(cur, "children", []) or [])[:40]:
                        if id(ch) not in q_seen:
                            q.append((ch, depth + 1))
        if (
            pal is not None
            and not getattr(pal, "destroyed", False)
            and (_is_visible(pal) or (include_minimized and _is_window_minimized(pal)))
            and _is_chain_visible(pal, host, allow_minimized=include_minimized)
        ):
            eff_min = bool(is_host_min or _is_window_minimized(pal))
            if eff_min and not include_minimized:
                continue
            return ("embedded", pal, host, eff_min)

    return (None, None, None, False)


_ISK_NUM_RE = re.compile(r"^[+-]?\d+(?:\.\d+)?$")
_QTY_NUM_RE = re.compile(r"^\d+$")


def _parse_eve_isk_text(raw_val):
    """Parse an EVE-formatted ISK string (e.g. '15,300.00 ISK', '-100.00 ISK') into a rounded float."""
    if raw_val is None or isinstance(raw_val, bool):
        return None
    if isinstance(raw_val, (float, _PY_INT_TYPES)):
        fv = float(raw_val)
        if math.isnan(fv) or math.isinf(fv):
            return None
        return round(fv, 2)
    s = _strip_tags(_safe_str(raw_val, 160)).strip()
    if not s:
        return None
    # FmtISKWithDescription appends "(Sixteen thousand ...)" after the numeric amount.
    if "(" in s:
        s = s.split("(", 1)[0].strip()
    s_low = s.lower()
    if s_low.endswith("isk"):
        s = s[:-3].strip()
    # Normalize NBSP / thin-space / grouping commas safely in both Py2.7 and Py3.
    s = _to_utf8(s)
    s = s.replace("\xc2\xa0", "").replace("\xe2\x80\x89", "").replace(" ", "").replace(",", "")
    if not s or not _ISK_NUM_RE.match(s):
        return None
    try:
        fv = float(s)
        if math.isnan(fv) or math.isinf(fv):
            return None
        return round(fv, 2)
    except Exception:
        return None


def _parse_eve_qty_text(raw_val):
    """Parse an EVE-formatted integer stack quantity label (e.g. '200', '1,000') into an int."""
    if raw_val is None or isinstance(raw_val, bool):
        return None
    if isinstance(raw_val, _PY_INT_TYPES):
        iv = int(raw_val)
        return iv if iv >= 0 else None
    s = _strip_tags(_safe_str(raw_val, 64)).strip()
    if not s:
        return None
    s = _to_utf8(s)
    s = s.replace("\xc2\xa0", "").replace("\xe2\x80\x89", "").replace(" ", "").replace(",", "")
    if not s or not _QTY_NUM_RE.match(s):
        return None
    try:
        return int(s)
    except Exception:
        return None


def _iter_visible_ui_windows(uicore):
    """Return deduplicated visible non-destroyed top-level windows from uicore."""
    if uicore is None:
        return []
    wins = []
    seen = set()

    def _add_win(w):
        if w is None or id(w) in seen or getattr(w, "destroyed", False):
            return
        if not _is_visible(w):
            return
        seen.add(id(w))
        wins.append(w)

    reg = getattr(uicore, "registry", None)
    if reg is not None and hasattr(reg, "GetWindows"):
        try:
            for w in list(reg.GetWindows() or []):
                _add_win(w)
        except Exception:
            pass
    layers_root = getattr(uicore, "layer", None)
    if layers_root is not None:
        for lname in ("modal", "abovemain", "main"):
            lobj = getattr(layers_root, lname, None)
            for ch in list(getattr(lobj, "children", []) or []):
                cls_n = ch.__class__.__name__
                if (
                    hasattr(ch, "windowID")
                    or "Window" in cls_n
                    or "Wnd" in cls_n
                    or "Dialog" in cls_n
                    or "MessageBox" in cls_n
                    or "Panel" in cls_n
                ):
                    _add_win(ch)
    return wins


def _read_widget_text_safe(node, max_len=160):
    if node is None or getattr(node, "destroyed", False):
        return ""
    raw = getattr(node, "text", None)
    if raw is None or callable(raw) or isinstance(raw, (bool, int, float)):
        return ""
    return _strip_tags(_safe_str(raw, max_len)).strip()


def _is_station_items_hangar_window(w):
    """Identify an open Station Item Hangar UI window/view (excluding Ship Hangar & Ship Cargo)."""
    wid_raw = getattr(w, "windowID", None)
    if isinstance(wid_raw, tuple) and wid_raw:
        wid_raw = wid_raw[0]
    toks = (
        _safe_str(wid_raw or "", 64)
        + " "
        + _safe_str(getattr(w, "name", "") or "", 64)
        + " "
        + w.__class__.__name__
    ).lower()
    if "stationships" in toks or "shiphangar" in toks or "shipcargo" in toks or "activeshipcargo" in toks:
        return False
    if "stationitems" in toks or "itemhangar" in toks:
        return True
    inv_ctrl = getattr(w, "invController", None)
    if inv_ctrl is not None:
        ctrl_tok = (
            inv_ctrl.__class__.__name__
            + " "
            + _safe_str(getattr(inv_ctrl, "name", "") or "", 64)
        ).lower()
        if "stationitems" in ctrl_tok or "itemhangar" in ctrl_tok:
            return True
        if "stationships" in ctrl_tok or "shipcargo" in ctrl_tok or "shiphangar" in ctrl_tok:
            return False
    for id_attr in ("currInvID", "invID"):
        inv_id = getattr(w, id_attr, None)
        if isinstance(inv_id, (tuple, list)) and inv_id:
            if _safe_str(inv_id[0], 64).lower() == "stationitems":
                return True
        elif isinstance(inv_id, _TEXT_TYPES) and _safe_str(inv_id, 64).lower() == "stationitems":
            return True
    return False


def _extract_rendered_invitem_qty(entry, sr_node=None):
    """Read the stack quantity displayed by a rendered hangar InvItem UI widget without querying invCache."""
    # Priority 1: explicit visible quantity badge label rendered inside the InvItem widget (Icon/Cards view).
    # Check the full ancestor chain up to `entry` so a hidden `qtypar` parent (e.g. stack dropped to 1)
    # suppresses stale child `quantity_label` text.
    sr = getattr(entry, "sr", None)
    qtypar = getattr(entry, "qtypar", None) or (getattr(sr, "qtypar", None) if sr is not None else None)
    qtypar_vis = (
        qtypar is not None
        and not getattr(qtypar, "destroyed", False)
        and _is_ancestor_chain_visible(qtypar, entry)
    )
    qtypar_children = list(getattr(qtypar, "children", []) or []) if qtypar is not None else []
    lbl_cands = [
        getattr(entry, "quantity_label", None),
        getattr(sr, "qtylabel", None) if sr is not None else None,
        getattr(sr, "quantity_label", None) if sr is not None else None,
    ]
    if qtypar_vis:
        for ch in qtypar_children:
            lbl_cands.append(ch)
    for lc in lbl_cands:
        if lc is None or getattr(lc, "destroyed", False):
            continue
        if qtypar is not None and not qtypar_vis and lc in qtypar_children:
            continue
        if not _is_ancestor_chain_visible(lc, entry):
            continue
        q_txt = _read_widget_text_safe(lc, 64)
        parsed = _parse_eve_qty_text(q_txt)
        if parsed is not None:
            return parsed

    # Priority 2a: rendered list/details view `columnLabels` widgets (EVE Details view: Name | Quantity | ...).
    col_lbls = getattr(entry, "columnLabels", None)
    if isinstance(col_lbls, (list, tuple)) and col_lbls:
        # Prefer any visible column explicitly named qty/quantity, then standard column 1 (Quantity).
        ordered_cols = []
        for cl in col_lbls:
            cl_name = _safe_str(getattr(cl, "name", "") or "", 64).lower()
            if "qty" in cl_name or "quantity" in cl_name:
                ordered_cols.append(cl)
        if len(col_lbls) >= 2 and col_lbls[1] not in ordered_cols:
            ordered_cols.append(col_lbls[1])
        for cl in ordered_cols:
            if cl is None or getattr(cl, "destroyed", False) or not _is_ancestor_chain_visible(cl, entry):
                continue
            parsed_col = _parse_eve_qty_text(_read_widget_text_safe(cl, 64))
            if parsed_col is not None:
                return parsed_col

    # Priority 2b: rendered list/details view `<t>` tab-separated label widget (`sr.label` / `entry.label`)
    # or virtualized node `<t>` label string (`sr_node.label` when no live widget panel is materialized).
    tab_raw_cands = []
    for wl in (
        getattr(sr, "label", None) if sr is not None else None,
        getattr(entry, "label", None),
        getattr(entry, "itemNameLabel", None),
    ):
        if wl is None or isinstance(wl, _TEXT_TYPES):
            continue
        if getattr(wl, "destroyed", False) or not _is_ancestor_chain_visible(wl, entry):
            continue
        raw_t = getattr(wl, "text", None)
        if isinstance(raw_t, _TEXT_TYPES):
            tab_raw_cands.append(raw_t)
    if sr_node is not None and entry is sr_node:
        raw_node_lbl = getattr(sr_node, "label", None)
        if isinstance(raw_node_lbl, _TEXT_TYPES):
            tab_raw_cands.append(raw_node_lbl)
    for raw_t in tab_raw_cands:
        raw_s = _safe_str(raw_t, 512)
        if "<t>" in raw_s.lower():
            parts = raw_s.replace("<T>", "<t>").split("<t>")
            if len(parts) >= 2:
                col1_txt = _strip_tags(parts[1]).strip()
                parsed_tab = _parse_eve_qty_text(col1_txt)
                if parsed_tab is not None:
                    return parsed_tab

    # Priority 3: widget-bound `rec` stacksize fallback (for icon-view qty == 1 where EVE intentionally hides
    # `qtypar`, or virtualized scroll nodes without a rendered label).
    rec = getattr(entry, "rec", None)
    if rec is None and sr_node is not None:
        rec = getattr(sr_node, "rec", None) or getattr(sr_node, "item", None)
    if rec is not None:
        raw_ss = getattr(rec, "stacksize", None)
        if raw_ss is not None and not isinstance(raw_ss, bool):
            ss_i = _coerce_optional_int(raw_ss)
            if ss_i is not None:
                return 1 if ss_i < 0 else ss_i
        raw_q = getattr(rec, "quantity", None)
        if raw_q is not None and not isinstance(raw_q, bool):
            q_i = _coerce_optional_int(raw_q)
            if q_i is not None:
                return 1 if q_i < 0 else q_i
    return 1


def _inspect_hangar_ui_view(uicore):
    """Read visible item stacks directly from the open StationItems hangar UI view (never server/invCache)."""
    res = {
        "hangar_view_open": False,
        "hangar_view_window_id": None,
        "hangar_view_item_count": 0,
        "hangar_view_quantities": {},
        "hangar_view_type_ids": [],
    }
    if uicore is None:
        return res

    hangar_win = None
    for w in _iter_visible_ui_windows(uicore):
        try:
            if _is_window_minimized(w):
                continue
        except Exception:
            pass
        if _is_station_items_hangar_window(w):
            hangar_win = w
            break
    if hangar_win is None:
        return res

    wid_raw = getattr(hangar_win, "windowID", None) or getattr(hangar_win, "name", None)
    if isinstance(wid_raw, tuple) and wid_raw:
        wid_raw = wid_raw[0]
    res["hangar_view_open"] = True
    res["hangar_view_window_id"] = _safe_str(wid_raw or hangar_win.__class__.__name__, 64)

    qty_by_type = {}
    seen_nodes = set()
    seen_item_ids = set()
    seen_entry_count = [0]
    scrolls = []

    queue = []
    inv_cont = getattr(hangar_win, "invCont", None)
    if inv_cont is not None and not getattr(inv_cont, "destroyed", False) and _is_visible(inv_cont):
        queue.append((inv_cont, 1))
    queue.append((hangar_win, 0))
    bfs_seen = set()
    visited = 0
    while queue and visited < 600:
        node, depth = queue.pop(0)
        if node is None or id(node) in bfs_seen or getattr(node, "destroyed", False):
            continue
        bfs_seen.add(id(node))
        if node is not hangar_win and not _is_visible(node):
            continue
        visited += 1

        if hasattr(node, "GetNodes"):
            scrolls.append(node)

        sr_obj = getattr(node, "sr", None)
        sr_node = getattr(sr_obj, "node", None) if sr_obj is not None else None
        inv_info = _extract_inventory_entry_info(node, sr_node=sr_node)
        if inv_info is not None:
            tid = inv_info.get("type_id")
            iid = inv_info.get("item_id")
            dedup_key = ("item", iid) if iid is not None else ("widget", id(node))
            if dedup_key not in seen_item_ids:
                seen_item_ids.add(dedup_key)
                if sr_node is not None:
                    seen_nodes.add(id(sr_node))
                qty_val = _extract_rendered_invitem_qty(node, sr_node=sr_node)
                if tid is not None and qty_val is not None and qty_val > 0:
                    tkey = str(int(tid))
                    qty_by_type[tkey] = qty_by_type.get(tkey, 0) + int(qty_val)
                    seen_entry_count[0] += 1
            continue

        if depth < 16:
            for ch in list(getattr(node, "children", []) or [])[:80]:
                if id(ch) not in bfs_seen:
                    queue.append((ch, depth + 1))

    # Include any virtualized scroll nodes inside the open hangar window not materialized as live widgets.
    for sc in scrolls[:8]:
        try:
            sc_nodes = list(sc.GetNodes() or [])[:200]
        except Exception:
            sc_nodes = []
        for snode in sc_nodes:
            if snode is None or id(snode) in seen_nodes:
                continue
            panel = getattr(snode, "panel", None)
            if panel is not None and not getattr(panel, "destroyed", False) and _is_visible(panel):
                inv_info = _extract_inventory_entry_info(panel, sr_node=snode)
                qty_src = panel
            else:
                rec = getattr(snode, "rec", None) or getattr(snode, "item", None)
                if rec is None:
                    continue
                tid_n = _coerce_optional_int(getattr(rec, "typeID", None))
                if tid_n is None or tid_n <= 0:
                    continue
                inv_info = {
                    "type_id": tid_n,
                    "item_id": _coerce_optional_int(getattr(rec, "itemID", None)),
                }
                qty_src = snode
            if inv_info is None:
                continue
            tid = inv_info.get("type_id")
            iid = inv_info.get("item_id")
            dedup_key = ("item", iid) if iid is not None else ("snode", id(snode))
            if dedup_key in seen_item_ids:
                continue
            seen_item_ids.add(dedup_key)
            seen_nodes.add(id(snode))
            qty_val = _extract_rendered_invitem_qty(qty_src, sr_node=snode)
            if tid is not None and qty_val is not None and qty_val > 0:
                tkey = str(int(tid))
                qty_by_type[tkey] = qty_by_type.get(tkey, 0) + int(qty_val)
                seen_entry_count[0] += 1

    res["hangar_view_item_count"] = seen_entry_count[0]
    res["hangar_view_quantities"] = qty_by_type
    res["hangar_view_type_ids"] = sorted([int(k) for k in qty_by_type.keys() if k.isdigit()])
    return res


def _inspect_market_ui_state(uicore, sm):
    """Read live open market dialogs (SellItems, ModifyOrder, MultiBuy), My Orders, and Price History UI."""
    out = {
        "sell_dialog": {"open": False},
        "modify_dialog": {"open": False},
        "multibuy_dialog": {"open": False},
        "my_orders_ui": {
            "open": False,
            "sell_count": 0,
            "buy_count": 0,
            "total_count": 0,
            "sell_orders": [],
            "buy_orders": [],
            "sell_by_type": {},
            "buy_by_type": {},
            "sell_type_ids": [],
            "buy_type_ids": [],
        },
        "price_history_ui": {
            "open": False,
            "type_id": None,
            "has_graph": False,
            "data_point_count": 0,
        },
    }
    if uicore is None:
        return out

    for w in _iter_visible_ui_windows(uicore):
        try:
            if _is_window_minimized(w):
                continue
        except Exception:
            pass
        wid_raw = getattr(w, "windowID", None) or getattr(w, "name", None)
        if isinstance(wid_raw, tuple) and wid_raw:
            wid_raw = wid_raw[0]
        wid_s = _safe_str(wid_raw or "", 64)
        wid_l = wid_s.lower()
        cls_l = w.__class__.__name__.lower()
        sr = getattr(w, "sr", None)

        # 1. Multi-Sell dialog (`SellItems`)
        if cls_l == "sellitems" or wid_l in ("sellitems", "sellitemswindow"):
            dur_val = None
            dur_combo = getattr(w, "durationCombo", None)
            if dur_combo is not None and hasattr(dur_combo, "GetValue"):
                try:
                    dur_val = _coerce_optional_int(dur_combo.GetValue())
                except Exception:
                    dur_val = None
            bf_node = getattr(w, "brokersFeeAmt", None) or (getattr(sr, "brokersFeeAmt", None) if sr is not None else None)
            st_node = getattr(w, "salesTaxAmt", None) or (getattr(sr, "salesTaxAmt", None) if sr is not None else None)
            scc_node = getattr(w, "sccSurchargeAmtLabel", None) or (getattr(sr, "sccSurchargeAmtLabel", None) if sr is not None else None)
            tot_node = getattr(w, "totalAmt", None) or (getattr(sr, "totalAmt", None) if sr is not None else None)

            bf_parsed = _parse_eve_isk_text(_read_widget_text_safe(bf_node)) if bf_node is not None else None
            st_parsed = _parse_eve_isk_text(_read_widget_text_safe(st_node)) if st_node is not None else None
            scc_parsed = _parse_eve_isk_text(_read_widget_text_safe(scc_node)) if (scc_node is not None and _is_visible(scc_node)) else None
            tot_parsed = _parse_eve_isk_text(_read_widget_text_safe(tot_node)) if tot_node is not None else None

            bf_isk = round(abs(bf_parsed), 2) if bf_parsed is not None else (0.0 if dur_val == 0 else None)
            st_isk = round(abs(st_parsed), 2) if st_parsed is not None else None
            scc_isk = round(abs(scc_parsed), 2) if scc_parsed is not None else 0.0

            sell_items = []
            raw_entries = list(getattr(w, "itemList", None) or [])
            if not raw_entries:
                iscr = getattr(w, "itemsScroll", None)
                if iscr is not None:
                    raw_entries = list(getattr(iscr, "children", None) or [])
            for ent in raw_entries[:30]:
                if ent is None or getattr(ent, "destroyed", False):
                    continue
                tid_e = _coerce_optional_int(getattr(ent, "typeID", None))
                if tid_e is None:
                    it_obj = getattr(ent, "item", None)
                    tid_e = _coerce_optional_int(getattr(it_obj, "typeID", None)) if it_obj is not None else None
                if tid_e is None:
                    continue
                qty_e = None
                if callable(getattr(ent, "GetQty", None)):
                    try:
                        qty_e = _coerce_optional_int(ent.GetQty())
                    except Exception:
                        qty_e = None
                if qty_e is None:
                    qe_w = getattr(ent, "qtyEdit", None)
                    if qe_w is not None and callable(getattr(qe_w, "GetValue", None)):
                        try:
                            qty_e = _coerce_optional_int(qe_w.GetValue())
                        except Exception:
                            qty_e = None
                price_e = None
                if callable(getattr(ent, "GetPrice", None)):
                    try:
                        price_e = _parse_eve_isk_text(ent.GetPrice())
                    except Exception:
                        price_e = None
                if price_e is None:
                    pe_w = getattr(ent, "priceEdit", None)
                    if pe_w is not None and callable(getattr(pe_w, "GetValue", None)):
                        try:
                            price_e = _parse_eve_isk_text(pe_w.GetValue())
                        except Exception:
                            price_e = None
                best_bid_e = None
                bb_obj = getattr(ent, "bestBid", None)
                if bb_obj is not None:
                    best_bid_e = _parse_eve_isk_text(getattr(bb_obj, "price", bb_obj))
                line_tot = None
                if callable(getattr(ent, "GetTotalSum", None)):
                    try:
                        line_tot = _parse_eve_isk_text(ent.GetTotalSum())
                    except Exception:
                        line_tot = None
                if line_tot is None and price_e is not None and qty_e is not None:
                    line_tot = round(float(price_e) * int(qty_e), 2)
                sell_items.append({
                    "type_id": tid_e,
                    "quantity": qty_e,
                    "price": price_e,
                    "best_bid": best_bid_e,
                    "line_total_isk": line_tot,
                })

            gross_isk = None
            if sell_items and all(it.get("line_total_isk") is not None for it in sell_items):
                gross_isk = round(sum(float(it["line_total_isk"]) for it in sell_items), 2)
            elif tot_parsed is not None:
                gross_isk = round(
                    float(tot_parsed)
                    + float(bf_isk or 0.0)
                    + float(st_isk or 0.0)
                    + float(scc_isk or 0.0),
                    2,
                )

            total_qty_sell = sum(int(it.get("quantity") or 0) for it in sell_items) if sell_items else 0
            first_price_sell = sell_items[0].get("price") if sell_items else None
            out["sell_dialog"] = {
                "open": True,
                "window_id": wid_s or "SellItems",
                "duration": dur_val,
                "broker_fee_isk": bf_isk,
                "sales_tax_isk": st_isk,
                "scc_surcharge_isk": scc_isk,
                "total_isk": tot_parsed,
                "gross_isk": gross_isk,
                "total_quantity": total_qty_sell,
                "first_price": first_price_sell,
                "item_count": len(sell_items),
                "items": sell_items,
            }
            continue

        # 2. Modify Order dialog (`marketmodifyaction` / `MarketActionWindow`)
        cur_ord = getattr(w, "currentOrder", None) or (getattr(sr, "currentOrder", None) if sr is not None else None)
        if wid_l == "marketmodifyaction" or (cls_l == "marketactionwindow" and cur_ord is not None):
            fee_node = (getattr(sr, "fee", None) if sr is not None else None) or getattr(w, "fee", None)
            scc_node = (getattr(sr, "sccSurcharge", None) if sr is not None else None) or getattr(w, "sccSurcharge", None)
            tot_node = (
                (getattr(sr, "totalModifyOrder", None) if sr is not None else None)
                or (getattr(sr, "totalModifyOrderLabel", None) if sr is not None else None)
                or getattr(w, "totalModifyOrder", None)
            )
            price_edit = (getattr(sr, "price", None) if sr is not None else None) or getattr(w, "price", None)
            new_p = None
            if price_edit is not None and callable(getattr(price_edit, "GetValue", None)):
                try:
                    new_p = _parse_eve_isk_text(price_edit.GetValue())
                except Exception:
                    new_p = None
            fee_p = _parse_eve_isk_text(_read_widget_text_safe(fee_node)) if fee_node is not None else None
            scc_p = _parse_eve_isk_text(_read_widget_text_safe(scc_node)) if (scc_node is not None and _is_visible(scc_node)) else None
            tot_p = _parse_eve_isk_text(_read_widget_text_safe(tot_node)) if tot_node is not None else None
            out["modify_dialog"] = {
                "open": True,
                "window_id": wid_s or "marketmodifyaction",
                "order_id": _coerce_optional_int(getattr(cur_ord, "orderID", None)) if cur_ord is not None else None,
                "type_id": _coerce_optional_int(getattr(cur_ord, "typeID", None)) if cur_ord is not None else None,
                "old_price": _parse_eve_isk_text(getattr(cur_ord, "price", None)) if cur_ord is not None else None,
                "new_price": new_p,
                "vol_remaining": _coerce_optional_int(getattr(cur_ord, "volRemaining", None)) if cur_ord is not None else None,
                "relist_fee_isk": round(abs(fee_p), 2) if fee_p is not None else None,
                "scc_surcharge_isk": round(abs(scc_p), 2) if scc_p is not None else 0.0,
                "total_modify_isk": round(abs(tot_p), 2) if tot_p is not None else None,
            }
            continue

        # 3. MultiBuy dialog (`MultiBuy`)
        if cls_l == "multibuy" or wid_l in ("multibuy", "multibuywnd"):
            mb_items = []
            raw_mb = list(getattr(w, "itemList", None) or [])
            if not raw_mb:
                by_tid = getattr(w, "entriesInScrollByTypeID", None)
                if isinstance(by_tid, dict):
                    raw_mb = list(by_tid.values())
            for ent in raw_mb[:50]:
                if ent is None or getattr(ent, "destroyed", False):
                    continue
                tid_m = _coerce_optional_int(getattr(ent, "typeID", None))
                if tid_m is None:
                    continue
                qty_m = None
                for qattr in ("GetTotalQty", "GetQty"):
                    qfn = getattr(ent, qattr, None)
                    if callable(qfn):
                        try:
                            qty_m = _coerce_optional_int(qfn())
                            if qty_m is not None:
                                break
                        except Exception:
                            pass
                if qty_m is None:
                    qty_m = _coerce_optional_int(getattr(ent, "qty", None))
                price_m = None
                if callable(getattr(ent, "GetPrice", None)):
                    try:
                        price_m = _parse_eve_isk_text(ent.GetPrice())
                    except Exception:
                        price_m = None
                line_m = None
                if callable(getattr(ent, "GetTotalSum", None)):
                    try:
                        line_m = _parse_eve_isk_text(ent.GetTotalSum())
                    except Exception:
                        line_m = None
                if line_m is None and price_m is not None and qty_m is not None:
                    line_m = round(float(price_m) * int(qty_m), 2)
                mb_items.append({
                    "type_id": tid_m,
                    "quantity": qty_m,
                    "price": price_m,
                    "line_total_isk": line_m,
                })
            tot_mb_node = getattr(w, "totalAmt", None)
            tot_mb = _parse_eve_isk_text(_read_widget_text_safe(tot_mb_node)) if tot_mb_node is not None else None
            if tot_mb is None and callable(getattr(w, "GetSum", None)):
                try:
                    tot_mb = _parse_eve_isk_text(w.GetSum())
                except Exception:
                    tot_mb = None
            out["multibuy_dialog"] = {
                "open": True,
                "window_id": wid_s or "MultiBuy",
                "item_count": len(mb_items),
                "type_ids": sorted(list(set(it["type_id"] for it in mb_items if it.get("type_id") is not None))),
                "total_isk": round(abs(tot_mb), 2) if tot_mb is not None else None,
                "items": mb_items,
            }
            continue

        # 4. My Orders window (`MarketOrdersWnd` / `PersonalMarketOrders` / `MarketOrders`)
        if cls_l in ("marketorderswnd", "personalmarketorders", "marketorders") or wid_l in ("marketorders", "personalmarketorders"):
            sell_rows = []
            buy_rows = []
            q_mo = [(w, 0)]
            seen_mo = set()
            vis_mo = 0
            while q_mo and vis_mo < 400:
                nd, dp = q_mo.pop(0)
                if nd is None or id(nd) in seen_mo or getattr(nd, "destroyed", False):
                    continue
                seen_mo.add(id(nd))
                if nd is not w and not _is_visible(nd):
                    continue
                vis_mo += 1
                nd_name = _safe_str(getattr(nd, "name", "") or "", 64).lower()
                if hasattr(nd, "GetNodes") and nd_name in ("sellscroll", "buyscroll", "orderssellscroll", "ordersbuyscroll"):
                    try:
                        nodes = list(nd.GetNodes() or [])[:100]
                    except Exception:
                        nodes = []
                    target_list = sell_rows if "sell" in nd_name else buy_rows
                    for onode in nodes:
                        ord_obj = getattr(onode, "order", None)
                        if ord_obj is None:
                            continue
                        oid = _coerce_optional_int(getattr(ord_obj, "orderID", None))
                        tid_o = _coerce_optional_int(getattr(ord_obj, "typeID", None))
                        pr_o = _parse_eve_isk_text(getattr(ord_obj, "price", None))
                        vr_o = _coerce_optional_int(getattr(ord_obj, "volRemaining", None))
                        ve_o = _coerce_optional_int(getattr(ord_obj, "volEntered", None))
                        st_o = _coerce_optional_int(getattr(ord_obj, "stationID", None))
                        es_o = _parse_eve_isk_text(getattr(ord_obj, "escrow", None))
                        target_list.append({
                            "order_id": oid,
                            "type_id": tid_o,
                            "price": pr_o,
                            "vol_remaining": vr_o,
                            "vol_entered": ve_o,
                            "station_id": st_o,
                            "escrow": es_o,
                            "is_bid": bool(getattr(ord_obj, "bid", False)),
                        })
                    continue
                if dp < 12:
                    for ch in list(getattr(nd, "children", []) or [])[:40]:
                        if id(ch) not in seen_mo:
                            q_mo.append((ch, dp + 1))

            def _index_orders_by_type(rows):
                by_t = {}
                for r in rows:
                    tid_r = r.get("type_id")
                    if tid_r is None:
                        continue
                    tk = str(int(tid_r))
                    if tk not in by_t:
                        by_t[tk] = {
                            "count": 0,
                            "price": r.get("price"),
                            "vol_remaining": 0,
                            "order_id": r.get("order_id"),
                        }
                    by_t[tk]["count"] += 1
                    by_t[tk]["vol_remaining"] += int(r.get("vol_remaining") or 0)
                return by_t

            sell_by_type = _index_orders_by_type(sell_rows)
            buy_by_type = _index_orders_by_type(buy_rows)
            out["my_orders_ui"] = {
                "open": True,
                "sell_count": len(sell_rows),
                "buy_count": len(buy_rows),
                "total_count": len(sell_rows) + len(buy_rows),
                "sell_orders": sell_rows[:30],
                "buy_orders": buy_rows[:30],
                "sell_by_type": sell_by_type,
                "buy_by_type": buy_by_type,
                "sell_type_ids": sorted([int(k) for k in sell_by_type.keys() if k.isdigit()]),
                "buy_type_ids": sorted([int(k) for k in buy_by_type.keys() if k.isdigit()]),
            }
            continue

        # 5. Regional Market window (`RegionalMarket` / `MarketBase` -> `PriceHistory`)
        if cls_l in ("regionalmarket", "marketbase") or wid_l in ("market", "regionalmarket"):
            ph_open = False
            ph_has_graph = False
            ph_points = 0
            ph_tid = _coerce_optional_int(getattr(w, "detailTypeID", None) or getattr(w, "typeID", None))
            mkt_inner = getattr(w, "market", None)
            if ph_tid is None and mkt_inner is not None:
                m_sr = getattr(mkt_inner, "sr", None)
                ph_tid = _coerce_optional_int(
                    getattr(m_sr, "detailTypeID", None) if m_sr is not None else None
                )
            q_mk = [(w, 0)]
            seen_mk = set()
            vis_mk = 0
            while q_mk and vis_mk < 450:
                nd, dp = q_mk.pop(0)
                if nd is None or id(nd) in seen_mk or getattr(nd, "destroyed", False):
                    continue
                seen_mk.add(id(nd))
                if nd is not w and not _is_visible(nd):
                    continue
                vis_mk += 1
                nd_cls = nd.__class__.__name__.lower()
                nd_name = _safe_str(getattr(nd, "name", "") or "", 64).lower()
                if ph_tid is None:
                    cand_tid = _coerce_optional_int(getattr(nd, "typeID", None) or getattr(nd, "detailTypeID", None))
                    if cand_tid is not None and cand_tid > 0:
                        ph_tid = cand_tid
                if nd_cls in ("pricehistory", "pricehistoryparent") or nd_name in ("pricehistory", "pricehistoryparent"):
                    ph_open = True
                    cur_g = getattr(nd, "currentGraph", None)
                    if cur_g is not None and not getattr(cur_g, "destroyed", False) and _is_visible(cur_g):
                        ph_has_graph = True
                    hdata = getattr(nd, "historyData", None) or getattr(nd, "data", None)
                    if isinstance(hdata, (list, tuple)):
                        ph_points = max(ph_points, len(hdata))
                if nd_cls == "marketgraph" or "marketgraph" in nd_cls:
                    ph_open = True
                    ph_has_graph = True
                    gdata = getattr(nd, "data", None) or getattr(nd, "historyData", None)
                    if isinstance(gdata, (list, tuple)):
                        ph_points = max(ph_points, len(gdata))
                if nd_name == "pricehistoryscroll" and hasattr(nd, "GetNodes"):
                    ph_open = True
                    ph_has_graph = True
                    try:
                        ph_points = max(ph_points, len(list(nd.GetNodes() or [])))
                    except Exception:
                        pass
                if dp < 14:
                    for ch in list(getattr(nd, "children", []) or [])[:50]:
                        if id(ch) not in seen_mk:
                            q_mk.append((ch, dp + 1))

            out["price_history_ui"] = {
                "open": bool(ph_open),
                "type_id": ph_tid,
                "has_graph": bool(ph_has_graph),
                "data_point_count": int(ph_points),
            }

    return out


def _inspect_wallet_ui_state(uicore):
    """Read visible Market Transactions and Wallet Journal rows rendered inside WalletWindow."""
    res = {
        "ui_open": False,
        "ui_market_transactions_count": 0,
        "ui_market_transaction_type_ids": [],
        "ui_market_transactions": [],
        "ui_journal_count": 0,
        "ui_journal_entry_types": [],
        "ui_journal_has_sales_tax": False,
        "ui_journal_has_broker_fee": False,
    }
    if uicore is None:
        return res

    wallet_win = None
    for w in _iter_visible_ui_windows(uicore):
        try:
            if _is_window_minimized(w):
                continue
        except Exception:
            pass
        wid_raw = getattr(w, "windowID", None) or getattr(w, "name", None)
        if isinstance(wid_raw, tuple) and wid_raw:
            wid_raw = wid_raw[0]
        tok = (_safe_str(wid_raw or "", 64) + " " + w.__class__.__name__).lower()
        if "walletwindow" in tok or wid_raw == "wallet":
            wallet_win = w
            break
    if wallet_win is None:
        return res

    res["ui_open"] = True
    mkt_txs = []
    mkt_tids = set()
    jrn_count = 0
    jrn_types = set()
    has_tax = False
    has_broker = False

    queue = [(wallet_win, 0, "")]
    seen = set()
    visited = 0
    while queue and visited < 500:
        node, depth, panel_kind = queue.pop(0)
        if node is None or id(node) in seen or getattr(node, "destroyed", False):
            continue
        seen.add(id(node))
        if node is not wallet_win and not _is_visible(node):
            continue
        visited += 1
        cls_l = node.__class__.__name__.lower()
        cur_kind = panel_kind
        if "markettransactionspanel" in cls_l:
            cur_kind = "market_tx"
        elif "transactionspanel" in cls_l and "market" not in cls_l:
            cur_kind = "journal"

        if hasattr(node, "GetNodes"):
            try:
                nodes = list(node.GetNodes() or [])[:100]
            except Exception:
                nodes = []
            for row in nodes:
                if row is None:
                    continue
                rname = _safe_str(getattr(row, "name", "") or "", 64).lower()
                rec = getattr(row, "rec", None)
                rdata = getattr(row, "data", None)
                lbl_txt = _strip_tags(_safe_str(getattr(row, "label", "") or "", 200)).lower()

                is_mkt_row = (
                    cur_kind == "market_tx"
                    or rname.startswith("markettransaction_")
                    or (rec is not None and getattr(rec, "typeID", None) is not None and getattr(rec, "transactionID", None) is not None)
                )
                is_jrn_row = (
                    not is_mkt_row
                    and (
                        cur_kind == "journal"
                        or rname.startswith("transaction_")
                        or (rec is not None and getattr(rec, "entryTypeID", None) is not None)
                        or (rdata is not None and getattr(rdata, "entryTypeID", None) is not None)
                    )
                )
                if is_mkt_row:
                    src = rec if rec is not None else (rdata if rdata is not None else row)
                    tid_t = _coerce_optional_int(getattr(src, "typeID", None) or getattr(row, "typeID", None))
                    qty_t = _coerce_optional_int(getattr(src, "quantity", None) or getattr(row, "quantity", None))
                    pr_t = _parse_eve_isk_text(getattr(src, "price", None) or getattr(row, "price", None))
                    tx_id = _coerce_optional_int(getattr(src, "transactionID", None) or getattr(row, "transactionID", None))
                    is_buy_t = getattr(rdata, "isBuyTransaction", None) if rdata is not None else None
                    if is_buy_t is None:
                        is_buy_t = getattr(src, "isBuy", None)
                    if tid_t is not None and tid_t > 0:
                        mkt_tids.add(tid_t)
                    if len(mkt_txs) < 25:
                        mkt_txs.append({
                            "type_id": tid_t,
                            "quantity": qty_t,
                            "price": pr_t,
                            "is_buy": bool(is_buy_t) if is_buy_t is not None else None,
                            "transaction_id": tx_id,
                        })
                elif is_jrn_row:
                    jrn_count += 1
                    et_id = _coerce_optional_int(
                        (getattr(rec, "entryTypeID", None) if rec is not None else None)
                        or (getattr(rdata, "entryTypeID", None) if rdata is not None else None)
                        or getattr(row, "entryTypeID", None)
                    )
                    if et_id is not None:
                        jrn_types.add(et_id)
                    type_str = _strip_tags(_safe_str(getattr(rdata, "typeString", "") if rdata is not None else "", 80)).lower()
                    desc_str = _strip_tags(_safe_str(getattr(rdata, "descriptionString", "") if rdata is not None else "", 160)).lower()
                    hay = type_str + " " + desc_str + " " + lbl_txt
                    # EVE journal refTypeID 54 = Transaction Tax, 46 = Brokers Fee.
                    if et_id == 54 or "transaction tax" in hay or "sales tax" in hay:
                        has_tax = True
                    if et_id == 46 or "broker" in hay:
                        has_broker = True

        if depth < 14:
            for ch in list(getattr(node, "children", []) or [])[:50]:
                if id(ch) not in seen:
                    queue.append((ch, depth + 1, cur_kind))

    res["ui_market_transactions_count"] = len(mkt_txs)
    res["ui_market_transaction_type_ids"] = sorted(list(mkt_tids))
    res["ui_market_transactions"] = mkt_txs
    res["ui_journal_count"] = int(jrn_count)
    res["ui_journal_entry_types"] = sorted(list(jrn_types))
    res["ui_journal_has_sales_tax"] = bool(has_tax)
    res["ui_journal_has_broker_fee"] = bool(has_broker)
    return res


def _inspect_uicore_tree():
    uicore = _get_uicore()
    if uicore is None:
        return {"open_windows": [], "modals": [], "context_menu": [], "clickable_widgets": [], "recent_modal_messages": [], "blocked_window_names": []}

    open_windows = []
    modals = []
    context_menu = []
    clickables = []
    blocked_window_names = []
    seen_blocked_names = set()

    def _add_blocked_name(raw_bw):
        if raw_bw is None or isinstance(raw_bw, bool):
            return
        if isinstance(raw_bw, tuple) and raw_bw:
            raw_bw = raw_bw[0]
        bw_str = _strip_tags(_safe_str(raw_bw, 64)).strip()
        if bw_str and bw_str.lower() not in seen_blocked_names:
            seen_blocked_names.add(bw_str.lower())
            blocked_window_names.append(bw_str)

    try:
        reg = getattr(uicore, "registry", None)
        if reg is not None:
            for b_attr in ("blockedWindowIDs", "_blockedWindowIDs", "blockedWindows", "_blockedWindows", "blockOpenWindowIDs"):
                raw_b = _safe_own_attr(reg, b_attr)
                if isinstance(raw_b, dict):
                    for bk, bv in list(raw_b.items())[:40]:
                        if bv:
                            _add_blocked_name(bk)
                elif isinstance(raw_b, (list, tuple, set, frozenset)):
                    for bitem in list(raw_b)[:40]:
                        _add_blocked_name(bitem)
        wins = list(reg.GetWindows() or []) if (reg is not None and hasattr(reg, "GetWindows")) else []
        layers_root = getattr(uicore, "layer", None)
        if layers_root is not None:
            for lname in ("modal", "abovemain", "main"):
                lobj = getattr(layers_root, lname, None)
                for ch in list(getattr(lobj, "children", []) or []):
                    cls_n = ch.__class__.__name__
                    if ch not in wins and (
                        hasattr(ch, "windowID")
                        or "Window" in cls_n
                        or "Wnd" in cls_n
                        or "Dialog" in cls_n
                        or "MessageBox" in cls_n
                        or "Panel" in cls_n
                    ):
                        wins.append(ch)
        seen_ids = set()
        desk = getattr(uicore, "desktop", None)
        desk_w = int(getattr(desk, "width", 1280) or 1280) if desk is not None else 1280
        desk_h = int(getattr(desk, "height", 800) or 800) if desk is not None else 800
        for w in (wins or []):
            if getattr(w, "destroyed", False) or not _is_visible(w):
                continue
            if w.__class__.__name__ == "CalendarWnd" and getattr(w, "calendarCore", "OK") is None:
                try:
                    w._OnResize = lambda *a, **kw: None
                    if hasattr(w, "Close"):
                        w.Close()
                except Exception:
                    pass
                continue
            if w.__class__.__name__ == "StructureDeploymentWnd":
                _auto_position_structure_deployment(w)
            try:
                is_min = bool(getattr(w, "minimized", False) or (hasattr(w, "IsMinimized") and w.IsMinimized()))
            except Exception:
                is_min = False
            x, y, wd, ht = _widget_abs_rect(w)
            if not is_min and wd > 40 and ht > 40 and wd < desk_w and ht < desk_h:
                clamped = False
                if y + ht > desk_h and y > 8:
                    try:
                        w.top = max(8, desk_h - ht - 8)
                        clamped = True
                    except Exception:
                        pass
                if x + wd > desk_w and x > 48:
                    try:
                        w.left = max(48, desk_w - wd - 8)
                        clamped = True
                    except Exception:
                        pass
                if clamped:
                    x, y, wd, ht = _widget_abs_rect(w)
            wname = _safe_str(getattr(w, "windowID", None) or getattr(w, "name", None), 64)
            if isinstance(wname, tuple):
                wname = _safe_str(wname[0], 64)
            wcap = _strip_tags(_safe_str(getattr(w, "caption", None) or _extract_widget_label(w), 100))
            cls_name = w.__class__.__name__
            dedup_key = "%s:%s:%d:%d" % (cls_name, wname, x, y)
            if dedup_key in seen_ids:
                continue
            seen_ids.add(dedup_key)
            is_modal = bool(
                getattr(w, "isModal", False)
                or "MessageBox" in cls_name
                or "Popup" in cls_name
                or "HybridWindow" in cls_name
            )
            w_content = _inspect_window_content(w)
            info = {
                "window_id": str(wname),
                "name": _safe_str(getattr(w, "name", wname), 64),
                "cls": cls_name,
                "caption": wcap,
                "x": x,
                "y": y,
                "w": wd,
                "h": ht,
                "minimized": is_min,
                "has_loading": w_content["has_loading"],
                "has_error": w_content["has_error"],
                "tab_count": w_content["tab_count"],
                "row_count": w_content["row_count"],
                "populated_count": w_content["populated_count"],
                "sample_texts": w_content["sample_texts"],
            }
            msg_lbl = getattr(w, "_message_label", None)
            if msg_lbl is not None and getattr(msg_lbl, "text", None):
                info["message_text"] = _strip_tags(_safe_str(getattr(msg_lbl, "text", ""), 200))
            if getattr(w, "msgKey", None):
                info["msg_key"] = _safe_str(getattr(w, "msgKey", ""), 80)
            w_filter_q, w_filters = _extract_window_filter_state(w)
            if w_filter_q:
                info["quick_filter"] = w_filter_q
            if w_filters:
                info["active_filters"] = w_filters
            if _safe_own_attr(w, "isBlockedFromOpening") is True or _safe_own_attr(w, "_blockedFromOpening") is True:
                _add_blocked_name(wname or wcap or cls_name)
            open_windows.append(info)
            if is_modal:
                modals.append(info)

        # Include NotificationCenter drawer and active secondary view (e.g. New Eden Store) when visible
        sm_obj = getattr(__builtin__, "sm", None)
        svcs = getattr(sm_obj, "services", {}) if sm_obj is not None else {}
        n_ui = svcs.get("notificationUIService")
        nc = getattr(n_ui, "notificationCenter", None) if n_ui is not None else None
        if nc is not None and not any(o.get("window_id") == "notifications" for o in open_windows):
            nc_cont = getattr(nc, "notificationContainer", None) or getattr(nc, "drawer", None) or nc
            is_showing = bool(getattr(nc, "isShowingDrawer", False))
            if is_showing or (nc_cont is not nc and _is_visible(nc_cont)):
                nc_c = _inspect_window_content(nc_cont)
                open_windows.append({
                    "window_id": "notifications",
                    "name": "NotificationCenter",
                    "cls": nc.__class__.__name__,
                    "caption": "Notifications",
                    "x": 0,
                    "y": 0,
                    "w": 320,
                    "h": 480,
                    "minimized": False,
                    "is_showing_drawer": is_showing,
                    "has_loading": nc_c["has_loading"],
                    "has_error": nc_c["has_error"],
                    "tab_count": nc_c["tab_count"],
                    "row_count": nc_c["row_count"],
                    "populated_count": nc_c["populated_count"],
                    "sample_texts": nc_c["sample_texts"],
                })
        vs = svcs.get("viewState")
        if vs is not None and hasattr(vs, "GetCurrentViewInfo"):
            try:
                vi = vs.GetCurrentViewInfo()
                vname = _safe_str(getattr(vi, "name", "") or "", 48)
                sec_vi = getattr(vs, "secondaryInfo", None)
                if sec_vi is not None and getattr(sec_vi, "name", None):
                    sec_name = _safe_str(getattr(sec_vi, "name", ""), 48)
                    if not any(sec_name.lower() in (o.get("window_id", "").lower(), o.get("cls", "").lower()) for o in open_windows):
                        sec_view_obj, sec_layer = _resolve_secondary_view_surface(vs, sec_vi, uicore=uicore, sec_name_hint=sec_name)
                        sec_c = _inspect_window_content(sec_layer)
                        open_windows.append({
                            "window_id": sec_name,
                            "name": sec_name,
                            "cls": sec_view_obj.__class__.__name__ if sec_view_obj is not None else sec_name,
                            "caption": "New Eden Store" if "store" in sec_name.lower() else sec_name,
                            "x": 0,
                            "y": 0,
                            "w": desk_w,
                            "h": desk_h,
                            "minimized": False,
                            "has_loading": sec_c["has_loading"],
                            "has_error": sec_c["has_error"],
                            "tab_count": sec_c["tab_count"],
                            "row_count": sec_c["row_count"],
                            "populated_count": sec_c["populated_count"],
                            "sample_texts": sec_c["sample_texts"],
                        })
            except Exception:
                pass
        ds_kind, ds_cont, ds_host, ds_min = _find_directional_scanner_surface(uicore, include_minimized=False)
        if ds_cont is not None and not ds_min and not any(
            "directionalscanner" in _normalize_window_tok(o.get("window_id") or o.get("cls") or "")
            for o in open_windows
        ):
            pal_x, pal_y, pal_w, pal_h = _widget_abs_rect(ds_cont)
            if (pal_w <= 0 or pal_h <= 0) and ds_host is not None:
                pal_x, pal_y, pal_w, pal_h = _widget_abs_rect(ds_host)
            pal_c = _inspect_window_content(ds_cont)
            ds_entry = {
                "window_id": "directionalScannerWindow",
                "name": _safe_str(getattr(ds_cont, "name", None) or ds_cont.__class__.__name__, 64),
                "cls": ds_cont.__class__.__name__,
                "caption": _strip_tags(_safe_str(getattr(ds_cont, "caption", None) or "Directional Scanner", 100)),
                "x": pal_x,
                "y": pal_y,
                "w": pal_w,
                "h": pal_h,
                "minimized": False,
                "has_loading": pal_c["has_loading"],
                "has_error": pal_c["has_error"],
                "tab_count": pal_c["tab_count"],
                "row_count": pal_c["row_count"],
                "populated_count": pal_c["populated_count"],
                "sample_texts": pal_c["sample_texts"],
            }
            if ds_kind == "embedded":
                ds_entry["embedded"] = True
                if ds_host is not None:
                    ds_entry["host_window_id"] = _safe_str(
                        getattr(ds_host, "windowID", None) or getattr(ds_host, "name", "") or ds_host.__class__.__name__,
                        64,
                    )
            open_windows.append(ds_entry)
    except Exception:
        pass

    visited_nodes = set()

    def _walk(node, path_prefix, depth, bucket, scroll_state=None):
        if depth > 18 or len(bucket) >= 320 or id(node) in visited_nodes or not _is_pickable(node):
            return
        if scroll_state is not None and scroll_state[0] >= 96:
            return
        visited_nodes.add(id(node))
        name = _safe_str(getattr(node, "name", ""), 64) or node.__class__.__name__
        cur_path = "%s/%s" % (path_prefix, name) if path_prefix else name
        cls_name = node.__class__.__name__
        is_editable = _is_editable_input_node(node)
        is_interactive = is_editable or _has_real_click_handler(node)
        if is_interactive:
            x, y, w, h = _widget_clipped_rect(node)
            if w >= 8 and h >= 8 and x >= 0 and y >= 0:
                lbl = _extract_widget_label(node)
                hint_str = _strip_tags(_safe_str(getattr(node, "hint", ""), 80))
                if not hint_str:
                    get_hint_fn = getattr(node, "GetHint", None)
                    if callable(get_hint_fn):
                        try:
                            gh_val = get_hint_fn()
                            if isinstance(gh_val, _HOOK_STR_TYPES):
                                hint_str = _strip_tags(_safe_str(gh_val, 80))
                        except Exception:
                            pass
                base_lbl = lbl
                is_dis = getattr(node, "enabled", None) is False
                if cls_name == "SelectedItemButton":
                    dis_hint = _strip_tags(_safe_str(getattr(node, "disabledHint", ""), 80))
                    if bool(dis_hint) or (hasattr(node, "IsEnabled") and not node.IsEnabled()):
                        is_dis = True
                    if is_dis and dis_hint and not hint_str:
                        hint_str = "DISABLED: %s" % (dis_hint,)
                if not hint_str and (not base_lbl or base_lbl == cls_name):
                    tex_obj = getattr(node, "texture_path", None) or getattr(node, "texturePath", None)
                    tex_name = getattr(tex_obj, "name", None) if tex_obj is not None else None
                    if isinstance(tex_name, _HOOK_STR_TYPES) and tex_name:
                        tex_text = _strip_tags(_safe_str(tex_name, 80)).replace("_", " ").strip()
                        if tex_text:
                            hint_str = _safe_str(tex_text, 80)
                if is_dis and not lbl.startswith("[DISABLED]"):
                    lbl = "[DISABLED] %s" % (lbl,) if lbl else "[DISABLED]"
                if not hint_str and cls_name == "MarketOrder":
                    if "buyParent/buyscroll" in cur_path:
                        hint_str = "Sellers (Sell Order - double-click or right-click Buy This)"
                    elif "sellParent/sellscroll" in cur_path:
                        hint_str = "Buyers (Buy Order - right-click Sell This)"
                if is_editable and not hint_str:
                    hint_str = "Editable text field (type_text; end with \\n to submit)"
                item = {
                    "path": cur_path[-120:],
                    "name": name,
                    "cls": cls_name,
                    "label": lbl,
                    "hint": hint_str,
                    "x": int(x + w // 2),
                    "y": int(y + h // 2),
                    "w": w,
                    "h": h,
                }
                if is_editable:
                    item["editable"] = True
                    cur_val = _get_editable_value_preview(node)
                    if cur_val:
                        item["value"] = cur_val
                if (cur_path.startswith("menu/") and "TooltipPanel" not in cur_path and "Tooltip" not in cur_path) or "MenuEntry" in cls_name:
                    context_menu.append(item)
                else:
                    bucket.append(item)
                    if scroll_state is not None:
                        scroll_state[0] += 1
        clip_flag = getattr(node, "clipChildren", False)
        if isinstance(clip_flag, (bool, int)) and clip_flag:
            if hasattr(node, "GetAbsolute") or hasattr(node, "width") or hasattr(node, "displayWidth"):
                cx, cy, cw, ch = _widget_clipped_rect(node)
                if cw < 4 or ch < 4:
                    return
        is_scroll_bucket = (
            cls_name in ("ScrollContainer", "BasicDynamicScroll", "Scroll")
            or name in ("clipCont", "__clipper")
        )
        child_scroll_state = [0] if (scroll_state is None and is_scroll_bucket) else scroll_state
        children = getattr(node, "children", None)
        if children:
            try:
                for ch in list(children):
                    _walk(ch, cur_path, depth + 1, bucket, child_scroll_state)
                    if child_scroll_state is not None and child_scroll_state[0] >= 96:
                        break
            except Exception:
                pass

    for lname, lobj in _iter_visible_layers(uicore):
        _walk(lobj, lname, 0, clickables)

    if len(clickables) > 75:
        head = clickables[:55]
        tail = clickables[55:]

        def _is_priority_clickable(w):
            p = w.get("path", "")
            wcls = w.get("cls", "")
            wnm = w.get("name", "")
            if w.get("editable") or "/l_shipui/" in p or p.startswith(("utilmenu/", "abovemain/", "menu/")):
                return True
            if wcls in ("ScanButton", "DirectionalScannerPalette", "ScannerPaletteHeader", "ProbeScannerPalette"):
                return True
            if wnm in ("ScanButton", "auInput", "distanceSlider", "angleSlider", "alignWithCameraBtn", "showConeBtn"):
                return True
            if "/scroll/" not in p.lower() and (
                "/DirectionalScannerPalette/" in p
                or "/DirectionalScanner/" in p
                or "/directionalScannerWindow/" in p
                or "/ScannerPaletteHeader/" in p
            ):
                return True
            return False

        priority_tail = [w for w in tail if _is_priority_clickable(w)]
        if priority_tail:
            prio_ids = set(id(w) for w in priority_tail)
            other_tail = [w for w in tail if id(w) not in prio_ids]
            clickables = head + priority_tail + other_tail

    return {
        "open_windows": open_windows[:40],
        "modals": modals[:10],
        "context_menu": context_menu[:30],
        "clickable_widgets": clickables[:140],
        "recent_modal_messages": list(_RECENT_MODALS[-10:]),
        "blocked_window_names": blocked_window_names[:20],
    }


def _find_widget(target, layers_root, hint_x=None, hint_y=None):
    uicore = _get_uicore()
    if uicore is None or not target:
        return None
    t_low = _to_utf8(target).lower()
    t_head = ""
    t_tail = ""
    t_tail_segs = 0
    if "/" in t_low and not t_low.startswith("/"):
        t_head, t_tail = t_low.split("/", 1)
        if t_head and t_tail:
            t_tail_segs = t_tail.count("/") + 1
    best = [None, -1]
    fallback = [None, -1]
    cur_modal = None
    try:
        reg = getattr(uicore, "registry", None)
        if reg is not None and hasattr(reg, "GetModalWindow"):
            cand_m = reg.GetModalWindow()
            if cand_m is not None and not getattr(cand_m, "destroyed", False):
                cur_modal = cand_m
    except Exception:
        cur_modal = None

    def _node_scope_tokens(nd, nd_name_low):
        toks = set()
        if nd_name_low:
            toks.add(nd_name_low)
        cls_low = _safe_str(getattr(getattr(nd, "__class__", None), "__name__", ""), 64).lower()
        if cls_low:
            toks.add(cls_low)
        wid_raw = getattr(nd, "windowID", None)
        if isinstance(wid_raw, tuple) and wid_raw:
            wid_raw = wid_raw[0]
        if wid_raw is not None:
            wid_low = _safe_str(wid_raw, 64).lower()
            if wid_low:
                toks.add(wid_low)
        return toks

    def _search(node, cur_path, depth, anc_scopes=()):
        if depth > 19 or not _is_pickable(node):
            return
        name = _safe_str(getattr(node, "name", ""), 64) or node.__class__.__name__
        path = "%s/%s" % (cur_path, name) if cur_path else name
        p_low = path.lower()
        n_low = name.lower()
        lbl = _extract_widget_label(node)
        l_low = lbl.lower() if lbl else ""
        base_score = 0
        if p_low == t_low or ("/" in t_low and p_low.endswith(t_low)):
            base_score = 100
        elif t_head and t_tail and (p_low == t_tail or p_low.endswith("/" + t_tail)):
            # Support window/container-qualified selectors like
            # `marketOrders/sellParent/sellscroll/.../entry_0` even when intermediate
            # CarbonUI layout containers sit between the window root and `sellParent`.
            max_anc_depth = depth - t_tail_segs
            for anc_d, anc_toks in anc_scopes:
                if anc_d <= max_anc_depth and t_head in anc_toks:
                    base_score = 100
                    break
        elif n_low == t_low or p_low.endswith("/" + t_low):
            base_score = 90
        elif l_low and l_low == t_low:
            base_score = 80
        elif len(t_low) >= 4 and l_low and t_low in l_low:
            base_score = 60

        if base_score > 0:
            score = base_score + depth
            if cur_modal is not None and _is_under_widget(node, cur_modal):
                score += 200
            if hint_x is not None and hint_y is not None and (hint_x > 0 or hint_y > 0):
                try:
                    wx, wy, ww, wh = _widget_clipped_rect(node)
                    if ww >= 4 and wh >= 4 and wx <= hint_x <= (wx + ww) and wy <= hint_y <= (wy + wh):
                        score += 50
                except Exception:
                    pass
            if _has_real_click_handler(node):
                if score > best[1]:
                    best[0] = node
                    best[1] = score
            elif hasattr(node, "OnClick") or hasattr(node, "Click") or hasattr(node, "OnMouseDown"):
                if score > fallback[1]:
                    fallback[0] = node
                    fallback[1] = score
        children = getattr(node, "children", None)
        if children:
            next_anc_scopes = anc_scopes + ((depth, _node_scope_tokens(node, n_low)),)
            try:
                for ch in list(children):
                    _search(ch, path, depth + 1, next_anc_scopes)
            except Exception:
                pass

    for lname, lobj in _iter_visible_layers(uicore):
        _search(lobj, lname, 0, ())
        if best[0] is not None and best[1] >= 140:
            return best[0]
    if best[0] is not None:
        return best[0]
    return fallback[0]


_MODAL_DISMISS_LABELS = {
    "maybe later": 100,
    "cancel": 95,
    "no": 90,
    "dismiss": 85,
    "close": 80,
}


def _find_modal_dismiss_button(wnd):
    """Find a visible non-confirm dismiss button (e.g. 'Maybe later', 'Cancel') inside a modal."""
    if wnd is None or getattr(wnd, "destroyed", False):
        return None
    best = [None, -1]

    def _walk(node, depth):
        if node is None or depth > 16 or not _is_visible(node):
            return
        if node is not wnd:
            lbl = _strip_tags(_extract_widget_label(node)).strip().lower()
            name = _safe_str(getattr(node, "name", ""), 64).strip().lower()
            prio = _MODAL_DISMISS_LABELS.get(lbl, _MODAL_DISMISS_LABELS.get(name, -1))
            if prio < 0 and ("cancel" in name or "dismiss" in name or "maybelater" in name.replace("_", "")):
                prio = 70
            if prio > best[1] and (
                _has_real_click_handler(node)
                or callable(getattr(node, "OnClick", None))
                or callable(getattr(node, "Click", None))
            ):
                best[0] = node
                best[1] = prio
        children = getattr(node, "children", None)
        if children:
            try:
                for ch in list(children):
                    _walk(ch, depth + 1)
            except Exception:
                pass

    _walk(wnd, 0)
    return best[0]


def _has_real_drop_handler(node):
    if node is None:
        return False
    d_cls = node.__class__.__name__
    d_name = _safe_str(getattr(node, "name", ""), 48)
    if (
        d_cls.endswith("Wnd")
        or d_cls.endswith("Window")
        or d_cls.endswith("WindowStack")
        or d_cls in ("Layer", "LayerCore", "Desktop", "InflightView")
        or d_cls.endswith("Layer")
        or d_name.startswith("l_")
        or hasattr(node, "windowID")
    ):
        return False
    if "TreeViewEntry" in d_cls:
        d_data = getattr(node, "data", None)
        has_ctrl = (
            getattr(node, "invController", None) is not None
            or getattr(d_data, "invController", None) is not None
            or getattr(node, "eventListener", None) is not None
        )
        if not has_ctrl:
            return False
    try:
        if hasattr(node, "HasEventHandler"):
            return bool(node.HasEventHandler("OnDropData"))
    except Exception:
        pass
    return False


def _find_widget_at_xy(px, py, layers_root, for_drop=False):
    uicore = _get_uicore()
    if uicore is None:
        return None
    best = [None, 10**12]

    def _hit(node, depth):
        if depth > 17 or not _is_pickable(node):
            return
        clip_flag = getattr(node, "clipChildren", False)
        if isinstance(clip_flag, (bool, int)) and clip_flag:
            if hasattr(node, "GetAbsolute") or hasattr(node, "width") or hasattr(node, "displayWidth"):
                cx, cy, cw, ch = _widget_clipped_rect(node)
                if cw <= 0 or ch <= 0 or not (cx <= px <= (cx + cw) and cy <= py <= (cy + ch)):
                    return
        x, y, w, h = _widget_clipped_rect(node)
        if w >= 6 and h >= 6 and x <= px <= (x + w) and y <= py <= (y + h):
            if for_drop:
                matched = _has_real_drop_handler(node)
            else:
                n_cls = node.__class__.__name__
                is_top_win = n_cls.endswith("Wnd") or n_cls.endswith("Window") or n_cls.endswith("WindowStack") or hasattr(node, "windowID")
                matched = _has_real_click_handler(node) or (not is_top_win and hasattr(node, "HasEventHandler") and node.HasEventHandler("GetMenu"))
            if matched:
                area = w * h
                cur_cls = best[0].__class__.__name__ if best[0] is not None else ""
                if area < best[1] or (cur_cls == "SE_BaseClassCore" and area < int(best[1] * 1.25)):
                    best[0] = node
                    best[1] = area
        children = getattr(node, "children", None)
        if children:
            try:
                for ch in list(children):
                    if depth == 0:
                        c_cls = ch.__class__.__name__
                        c_name = _safe_str(getattr(ch, "name", ""), 48)
                        is_win = getattr(ch, "windowID", None) is not None or c_cls.endswith("Window") or c_cls.endswith("Wnd") or c_cls == "WindowStack"
                        if is_win and _is_pickable(ch):
                            wx, wy, ww, wh = _widget_abs_rect(ch)
                            if ww >= 40 and wh >= 24 and wx <= px <= (wx + ww) and wy <= py <= (wy + wh):
                                _hit(ch, depth + 1)
                                break
                        elif c_name.startswith("l_modal_") and _is_pickable(ch):
                            hit_modal_win = False
                            for mch in list(getattr(ch, "children", []) or []):
                                mcls = mch.__class__.__name__
                                if (
                                    _is_pickable(mch)
                                    and (getattr(mch, "windowID", None) is not None or getattr(mch, "isModal", False) or "MessageBox" in mcls or mcls.endswith("Window") or mcls.endswith("Wnd"))
                                ):
                                    mx, my, mw, mh = _widget_abs_rect(mch)
                                    if mw >= 40 and mh >= 24 and mx <= px <= (mx + mw) and my <= py <= (my + mh):
                                        hit_modal_win = True
                                        break
                            if hit_modal_win:
                                _hit(ch, depth + 1)
                                break
                    _hit(ch, depth + 1)
            except Exception:
                pass

    for _, lobj in _iter_visible_layers(uicore):
        _hit(lobj, 0)
        if best[0] is not None and best[1] < 200000:
            return best[0]
    return best[0]


def _is_eveui_text_field(n):
    if n is None:
        return False
    ctrl = getattr(n, "controller", None)
    return bool(
        ctrl is not None
        and hasattr(ctrl, "replace_text")
        and hasattr(ctrl, "clear_text")
        and (hasattr(n, "insert_text") or hasattr(n, "on_char"))
    )


def _is_editable_input_node(n):
    if n is None:
        return False
    cls_n = n.__class__.__name__
    for non_edit in ("Label", "Button", "Combo", "Checkbox", "Slider", "Progress", "Scroll", "Menu"):
        if non_edit in cls_n:
            return False
    if _is_eveui_text_field(n):
        return True
    if hasattr(n, "SetValue") and ("Edit" in cls_n or "Input" in cls_n or hasattr(n, "OnChar")):
        return True
    if ("EditPlainText" in cls_n or "Edit" in cls_n or "TextField" in cls_n or "SearchInput" in cls_n) and (
        hasattr(n, "SetValue") or hasattr(n, "SetText") or hasattr(n, "insert_text")
    ):
        return True
    return False


def _get_editable_value_preview(n):
    if n is None:
        return ""
    try:
        ctrl = getattr(n, "controller", None)
        if ctrl is not None and hasattr(ctrl, "text") and ctrl.text is not None:
            return _strip_tags(_safe_str(ctrl.text, 40))
    except Exception:
        pass
    for attr in ("GetValue", "GetText"):
        fn = getattr(n, attr, None)
        if callable(fn):
            try:
                val = fn()
                if val is not None:
                    return _strip_tags(_safe_str(val, 40))
            except Exception:
                pass
    return _strip_tags(_safe_str(getattr(n, "text", ""), 40))


def _find_first_descendant_editable(root, max_depth=16):
    if root is None:
        return None
    queue = [(root, 0)]
    seen = set()
    visited = 0
    while queue and visited < 300:
        node, depth = queue.pop(0)
        if node is None or id(node) in seen or getattr(node, "destroyed", False):
            continue
        seen.add(id(node))
        if node is not root and not _is_visible(node):
            continue
        visited += 1
        if node is not root and _is_editable_input_node(node):
            return node
        if depth < max_depth:
            for ch in list(getattr(node, "children", []) or [])[:50]:
                if id(ch) not in seen:
                    queue.append((ch, depth + 1))
    return None


def _write_editable_widget_text(edit_node, u_txt, reg=None, preserve_existing=False):
    if edit_node is None:
        return False, "missing edit widget"
    if _is_eveui_text_field(edit_node):
        try:
            if reg is not None and hasattr(reg, "SetFocus"):
                reg.SetFocus(edit_node)
        except Exception:
            pass
        if preserve_existing:
            return True, None
        ctrl = edit_node.controller
        try:
            ctrl.clear_text()
        except Exception:
            pass
        if u_txt:
            if hasattr(edit_node, "insert_text"):
                edit_node.insert_text(u_txt)
            elif hasattr(ctrl, "replace_text"):
                ctrl.replace_text(u_txt)
            else:
                ctrl.insert_text(u_txt)
        return True, None
    if hasattr(edit_node, "SetValue") or hasattr(edit_node, "SetText"):
        try:
            if reg is not None and hasattr(reg, "SetFocus"):
                reg.SetFocus(edit_node)
        except Exception:
            pass
        if preserve_existing:
            return True, None
        prefix_val = getattr(edit_node, "prefix", None)
        if prefix_val and type(prefix_val).__name__ in ("str", "unicode") and not u_txt.startswith(prefix_val):
            u_txt = prefix_val + u_txt
        if hasattr(edit_node, "SetValue"):
            if hasattr(edit_node, "GetSmartCaretIndex") and hasattr(edit_node, "SetText"):
                # CCP assetsSearch.SearchBox.SetValue calls GetSmartCaretIndex(oldText, newText),
                # which raises IndexError when newText is a shorter suffix of oldText (or empty).
                try:
                    edit_node.SetText(u"")
                except Exception:
                    pass
            try:
                edit_node.SetValue(u_txt)
            except (ValueError, TypeError) as val_exc:
                return False, "numeric/value input %r rejected %r: %s" % (
                    _safe_str(getattr(edit_node, "name", edit_node.__class__.__name__), 48),
                    _safe_str(u_txt, 48),
                    val_exc,
                )
        else:
            edit_node.SetText(u_txt)
        if hasattr(edit_node, "OnChange"):
            try:
                edit_node.OnChange(u_txt)
            except Exception:
                pass
        if edit_node.__class__.__name__ in ("SingleLineEditMarketPrice", "SingleLineEditInteger") and hasattr(edit_node, "OnFocusLost"):
            # Market price/quantity fields recompute broker fees, relist fees, and totals on focus loss.
            try:
                edit_node.OnFocusLost()
            except Exception:
                pass
        return True, None
    return False, "widget lacks text input interface"


def _resolve_editable_widget(node):
    cur = node
    for _ in range(5):
        if cur is None:
            break
        if _is_editable_input_node(cur):
            return cur
        cur = getattr(cur, "parent", None)

    def _walk_down(n, depth):
        if n is None or depth > 3:
            return None
        for ch in list(getattr(n, "children", []) or []):
            if _is_editable_input_node(ch):
                return ch
            sub = _walk_down(ch, depth + 1)
            if sub is not None:
                return sub
        return None

    return _walk_down(node, 0)


def _find_any_visible_editable(layers):
    if layers is None:
        return None
    found = []

    def _walk(n, depth):
        if n is None or depth > 18 or getattr(n, "destroyed", False) or not _is_visible(n):
            return
        if _is_editable_input_node(n):
            cls_name = n.__class__.__name__
            prio = 2 if ("Edit" in cls_name or "Input" in cls_name or "Field" in cls_name) else 1
            found.append((prio, n))
        for ch in list(getattr(n, "children", []) or []):
            _walk(ch, depth + 1)

    for lname in ("modal", "abovemain", "main"):
        _walk(getattr(layers, lname, None), 0)
    if not found:
        return None
    found.sort(key=lambda x: x[0], reverse=True)
    return found[0][1]


def _set_slider_from_x(node, target_x=None):
    cur = node
    for _ in range(5):
        if cur is None:
            break
        cls_n = _safe_str(getattr(getattr(cur, "__class__", None), "__name__", ""), 48)
        if "Slider" in cls_n or (hasattr(cur, "SetValue") and hasattr(cur, "_OnEndUserAction")):
            try:
                bar = getattr(cur, "barCont", None) or cur
                sx, _sy, sw, _sh = _widget_abs_rect(bar)
                if sw <= 0:
                    sx, _sy, sw, _sh = _widget_abs_rect(cur)
                if target_x is not None and target_x > 0 and sw > 0:
                    frac = max(0.0, min(1.0, float(target_x - sx) / float(max(1, sw))))
                else:
                    frac = 0.5
                inc_vals = getattr(cur, "incrementValues", None)
                cur_val = getattr(cur, "value", None)
                if inc_vals and len(inc_vals) > 0:
                    idx = int(round(frac * float(len(inc_vals) - 1)))
                    idx = max(0, min(len(inc_vals) - 1, idx))
                    new_val = inc_vals[idx]
                    if new_val == cur_val and len(inc_vals) > 1:
                        idx = (idx + 1) % len(inc_vals)
                        new_val = inc_vals[idx]
                else:
                    min_v = float(getattr(cur, "minValue", 0.0) or 0.0)
                    max_v = float(getattr(cur, "maxValue", 1.0) or 1.0)
                    new_val = min_v + frac * (max_v - min_v)
                    if cur_val is not None and abs(float(cur_val) - new_val) < 1e-6:
                        new_val = min_v + (0.75 if frac < 0.6 else 0.25) * (max_v - min_v)
                cur.SetValue(new_val)
                if hasattr(cur, "_OnEndUserAction"):
                    cur._OnEndUserAction()
                return "Slider.SetValue(%s)" % (_safe_str(new_val, 32),)
            except Exception:
                pass
        cur = getattr(cur, "parent", None)
    return None


def _close_neocom_panels_if_outside(node):
    try:
        cur = node
        for _ in range(12):
            if cur is None:
                break
            cls_n = _safe_str(getattr(getattr(cur, "__class__", None), "__name__", ""), 48)
            nm = _safe_str(getattr(cur, "name", ""), 48)
            if "PanelEveMenu" in cls_n or "PanelBase" in cls_n or nm in ("NeocomMenuBtn", "eveMenuBtn", "charSheetBtn"):
                return
            cur = getattr(cur, "parent", None)
        sm = getattr(__builtin__, "sm", None)
        if sm is not None and hasattr(sm, "IsServiceRunning") and sm.IsServiceRunning("neocom"):
            neo = sm.GetService("neocom")
            if hasattr(neo, "CloseAllPanels"):
                neo.CloseAllPanels()
    except Exception:
        pass


def _close_utilmenu_if_outside(node):
    try:
        uic = _get_uicore()
        layer = getattr(uic, "layer", None) if uic is not None else None
        util_layer = getattr(layer, "utilmenu", None) if layer is not None else None
        if util_layer is None:
            return
        children = [ch for ch in list(getattr(util_layer, "children", []) or []) if not getattr(ch, "destroyed", False)]
        if not children:
            return
        if node is not None:
            mref = getattr(node, "_menu", None)
            try:
                node_menu = mref() if callable(mref) else mref
            except Exception:
                node_menu = None
            for ch in children:
                if _is_under_widget(node, ch) or getattr(ch, "controller", None) is node or (node_menu is not None and node_menu is ch):
                    return
        ordered = sorted(
            children,
            key=lambda c: 0 if (
                getattr(c, "controller", None) is not None
                or "ExpandedUtilMenu" in getattr(getattr(c, "__class__", None), "__name__", "")
            ) else 1,
        )
        for ch in ordered:
            if getattr(ch, "destroyed", False):
                continue
            try:
                if callable(getattr(ch, "Close", None)):
                    ch.Close()
            except Exception:
                pass
    except Exception:
        pass


def _is_top_level_window_node(node):
    """Return True for top-level windows/stacks, excluding child containers like FormWnd."""
    if node is None:
        return False
    if getattr(node, "isTopLevelWindow", False) or getattr(node, "windowID", None) is not None:
        return True
    wcls = _safe_str(getattr(getattr(node, "__class__", None), "__name__", ""), 64)
    if not wcls or wcls == "FormWnd":
        return False
    if not (wcls == "WindowStack" or wcls.endswith("Window") or wcls.endswith("Wnd")):
        return False
    anc = getattr(node, "parent", None)
    for _ in range(8):
        if anc is None:
            break
        if getattr(anc, "isTopLevelWindow", False) or getattr(anc, "windowID", None) is not None:
            return False
        anc = getattr(anc, "parent", None)
    return True


def _resolve_combo_dropdown(owner):
    try:
        dd_ref = getattr(owner, "_comboDropDown", None)
        return dd_ref() if callable(dd_ref) else dd_ref
    except Exception:
        return None


def _find_combo_owner_for_menu_container(ch):
    """Return the Combo widget that owns a dropdown Container in uicore.layer.menu."""
    if ch is None:
        return None
    candidates = []
    sr = getattr(ch, "sr", None)
    sr_scroll = getattr(sr, "scroll", None) if sr is not None else None
    if sr_scroll is not None:
        candidates.append(sr_scroll)
    for sub in list(getattr(ch, "children", []) or []):
        if sub is not None and sub is not sr_scroll:
            candidates.append(sub)
    for sc in candidates:
        for attr in ("OnKillFocus", "Confirm", "OnUp", "OnDown", "OnSelectionChange"):
            fn = getattr(sc, attr, None)
            if not callable(fn):
                continue
            owner = getattr(fn, "__self__", None)
            if owner is None:
                owner = getattr(fn, "im_self", None)
            if owner is None or getattr(owner, "destroyed", False) or not hasattr(owner, "_comboDropDown"):
                continue
            if _resolve_combo_dropdown(owner) is ch or getattr(owner, "optionMenu", None) is ch:
                return owner
    return None


def _cleanup_combo_dropdown(combo_owner, menu_container=None, preserve_pinned=False):
    """Reset Combo dropdown state cleanly so Combo._Expanded() cannot wedge True. # Fixes #1289"""
    if combo_owner is None:
        return
    ran_cleanup = False
    # Combo.Cleanup(False) calls ClearMenuLayer() (menu.Flush()), so skip it when a
    # pinned tooltip sibling on menu_layer must survive this outside click.
    if not preserve_pinned and callable(getattr(combo_owner, "Cleanup", None)):
        try:
            combo_owner.Cleanup(False)
            ran_cleanup = True
        except Exception:
            ran_cleanup = False
    if menu_container is not None and not getattr(menu_container, "destroyed", False):
        if callable(getattr(menu_container, "Close", None)):
            try:
                menu_container.Close()
            except Exception:
                pass
    dd_obj = _resolve_combo_dropdown(combo_owner)
    if not ran_cleanup or (dd_obj is not None and (dd_obj is menu_container or getattr(dd_obj, "destroyed", False))):
        try:
            combo_owner._comboDropDown = None
        except Exception:
            pass
        if callable(getattr(combo_owner, "CollapseBackground", None)):
            try:
                combo_owner.CollapseBackground()
            except Exception:
                pass


def _reset_stale_combo_dropdown(node):
    """Clear a destroyed Combo dropdown reference before OnClick checks _Expanded()."""
    if node is None or not hasattr(node, "_comboDropDown"):
        return
    dd = _resolve_combo_dropdown(node)
    if dd is not None and getattr(dd, "destroyed", False):
        # Preserve any unrelated live children in uicore.layer.menu.
        _cleanup_combo_dropdown(node, menu_container=dd, preserve_pinned=True)


def _close_context_menus_if_outside(node):
    try:
        uic = _get_uicore()
        layer = getattr(uic, "layer", None) if uic is not None else None
        menu_layer = getattr(layer, "menu", None) if layer is not None else None
        if menu_layer is None:
            return
        children = [ch for ch in list(getattr(menu_layer, "children", []) or []) if not getattr(ch, "destroyed", False)]
        if not children:
            return
        if node is not None:
            for ch in children:
                if _is_under_widget(node, ch):
                    return
        try:
            from carbonui.control.contextMenu.menuUtil import CloseContextMenus
            CloseContextMenus()
        except Exception:
            pass
        remaining = [
            ch for ch in list(getattr(menu_layer, "children", []) or [])
            if not getattr(ch, "destroyed", False)
        ]
        preserve_pinned = bool(
            node is not None and any(getattr(ch, "_evomu_pinned", False) for ch in remaining)
        )
        for ch in remaining:
            if getattr(ch, "destroyed", False):
                continue
            if node is not None and getattr(ch, "_evomu_pinned", False):
                continue
            try:
                if getattr(ch, "_evomu_pinned", False):
                    _close_pinned_tooltip_panel(ch)
                else:
                    combo_owner = _find_combo_owner_for_menu_container(ch)
                    if combo_owner is not None:
                        _cleanup_combo_dropdown(combo_owner, ch, preserve_pinned=preserve_pinned)
                    elif callable(getattr(ch, "Close", None)):
                        ch.Close()
            except Exception:
                pass
    except Exception:
        pass


def _stale_module_button_reason(node, sm=None):
    """Return a non-empty reason when a ModuleButton is stale (Capsule 670 active or item missing from godma invItems)."""
    if node is None:
        return ""
    cls_n = _safe_str(getattr(getattr(node, "__class__", None), "__name__", ""), 48)
    name_n = _safe_str(getattr(node, "name", ""), 64)
    mod_info = getattr(node, "moduleinfo", None)
    if cls_n != "ModuleButton" and not name_n.startswith("ModuleButton") and mod_info is None:
        return ""
    try:
        sm_obj = sm if sm is not None else getattr(__builtin__, "sm", None)
        godma = sm_obj.GetService("godma") if (sm_obj is not None and hasattr(sm_obj, "GetService")) else None
        if godma is None and sm_obj is not None:
            godma = getattr(sm_obj, "services", {}).get("godma")
        state_mgr = getattr(godma, "stateManager", None) if godma is not None else None
        inv_items = getattr(state_mgr, "invItems", None) if state_mgr is not None else None
        if inv_items is None:
            return ""
        sess = getattr(__builtin__, "session", None)
        ship_id = getattr(sess, "shipid", None)
        if ship_id is not None and hasattr(inv_items, "get"):
            ship_item = inv_items.get(ship_id)
            if getattr(ship_item, "typeID", None) == 670:
                return "StaleModuleButton(Capsule ship typeID=670)"
        mod_id = getattr(mod_info, "itemID", None) if mod_info is not None else None
        if mod_id is not None and hasattr(inv_items, "__contains__") and mod_id not in inv_items:
            return "StaleModuleButton(itemID=%s missing from godma.stateManager.invItems)" % (mod_id,)
    except Exception:
        pass
    return ""


_BR_TAG_RE = re.compile(r"<\s*br\s*/?\s*>", re.IGNORECASE)
_STR_VALUE_TYPES = (str, type(u""))
_EXPLICIT_MODULE_SLOT_PREFIXES_LOWER = (
    "modulebutton_",
    "inflighthighslot",
    "inflightmediumslot",
    "inflightlowslot",
    "hislot",
    "medslot",
    "lowslot",
)


def _is_explicit_module_slot_or_id(token):
    """Return True if token names a HUD slot path/key, ModuleButton_* widget, or numeric ID."""
    if not token or len(token.split()) > 1:
        return False
    leaf = token.rsplit("/", 1)[-1].strip()
    if not leaf:
        return False
    if leaf.isdigit():
        return True
    return leaf.lower().startswith(_EXPLICIT_MODULE_SLOT_PREFIXES_LOWER)


def _module_button_display_name(node):
    """Resolve a HUD ModuleButton's display name via evetypes or line-preserving metadata."""
    if node is None:
        return ""
    minfo = getattr(node, "moduleinfo", None)
    if minfo is not None:
        t_name = _safe_str(getattr(minfo, "typeName", None), 128).strip()
        if t_name:
            return t_name
        type_id = _coerce_optional_int(getattr(minfo, "typeID", None))
        if type_id is not None and type_id > 0:
            try:
                import evetypes as _evetypes
                if hasattr(_evetypes, "GetName"):
                    resolved = _safe_str(_evetypes.GetName(type_id), 128).strip()
                    if resolved:
                        return resolved
            except Exception:
                pass
    for attr in ("hint", "label", "caption", "text"):
        val = getattr(node, attr, None)
        if val is None or callable(val):
            continue
        if hasattr(val, "text") and not isinstance(val, _STR_VALUE_TYPES):
            val = getattr(val, "text", None)
            if val is None or callable(val):
                continue
        u_raw = _to_unicode(val)
        if not u_raw:
            continue
        u_lines_src = _BR_TAG_RE.sub(u"\n", u_raw[:2048])
        for raw_line in u_lines_src.splitlines():
            clean_line = _safe_str(_strip_tags(raw_line), 128).strip()
            if (
                clean_line
                and not clean_line.startswith("ModuleButton_")
                and not clean_line.startswith("<")
            ):
                return clean_line
    return ""


def _coerce_optional_int(val):
    if val is None or isinstance(val, bool):
        return None
    if type(val).__name__ in ("int", "long"):
        return int(val)
    return None


def _invoke_dbl_callable(fn):
    try:
        fn()
        return True, None
    except Exception as exc:
        if exc.__class__.__name__ == "UserError":
            _notify_user_error(exc, async_uthread=True)
            return False, _format_user_error(exc)
        raise


def _capture_dbl_click_ui_state(sm_obj):
    wins = []
    modal_count = 0
    has_registry = False
    try:
        uic = _get_uicore()
        reg = getattr(uic, "registry", None) if uic is not None else None
        if reg is not None and hasattr(reg, "GetWindows"):
            has_registry = True
            for w in list(reg.GetWindows() or []):
                if w is None or getattr(w, "destroyed", False) or not _is_visible(w):
                    continue
                wins.append((
                    id(w),
                    _safe_str(getattr(w, "windowID", None) or getattr(w, "name", ""), 64),
                    _safe_str(getattr(w, "caption", None) or "", 64),
                ))
        lyr = getattr(uic, "layer", None) if uic is not None else None
        modal_lyr = getattr(lyr, "modal", None) if lyr is not None else None
        for m in list(getattr(modal_lyr, "children", []) or []):
            if m is not None and not getattr(m, "destroyed", False) and _is_visible(m):
                modal_count += 1
    except Exception:
        pass
    sess = getattr(__builtin__, "session", None)
    ship_id = _coerce_optional_int(getattr(sess, "shipid", None)) if sess is not None else None
    view_sig = None
    is_deploying = False
    if sm_obj is not None:
        try:
            svcs = getattr(sm_obj, "services", None)
            vs = svcs.get("viewState") if isinstance(svcs, dict) else None
            if vs is not None:
                sec_vi = getattr(vs, "secondaryInfo", None)
                cur_vi = vs.GetCurrentViewInfo() if hasattr(vs, "GetCurrentViewInfo") else None
                view_sig = (
                    _safe_str(getattr(cur_vi, "name", None) or "", 48),
                    _safe_str(getattr(sec_vi, "name", None) or "", 48),
                )
            dep_svc = svcs.get("structureDeployment") if isinstance(svcs, dict) else None
            if dep_svc is not None:
                is_deploying = bool(getattr(dep_svc, "isDeploying", False) is True)
        except Exception:
            pass
    return {
        "has_registry": has_registry,
        "wins": tuple(wins),
        "modal_count": modal_count,
        "ship_id": ship_id,
        "view_sig": view_sig,
        "is_deploying": is_deploying,
        "flight_seq": _FLIGHT_SEQ,
        "scatter_seq": _SCATTER_SEQ,
    }


def _extract_inventory_entry_info(entry, sr_node=None):
    if entry is None:
        return None
    entry_cls = entry.__class__.__name__
    entry_name = _safe_str(getattr(entry, "name", ""), 64)
    rec = getattr(entry, "rec", None)
    if rec is None and sr_node is not None:
        rec = getattr(sr_node, "rec", None) or getattr(sr_node, "item", None)
    type_id = _coerce_optional_int(getattr(rec, "typeID", None)) if rec is not None else None
    if type_id is None and sr_node is not None:
        type_id = _coerce_optional_int(getattr(sr_node, "typeID", None))
    if (type_id is None or type_id <= 0) and entry_name.startswith("ItemEntry_"):
        suffix = entry_name[len("ItemEntry_"):]
        if suffix.isdigit():
            type_id = int(suffix)
    if type_id is None or type_id <= 0:
        return None
    if not (
        entry_name.startswith("ItemEntry_")
        or entry_cls in ("InvItem", "Item")
        or rec is not None
    ):
        return None
    item_id = _coerce_optional_int(getattr(rec, "itemID", None)) if rec is not None else None
    if item_id is None and sr_node is not None:
        item_id = _coerce_optional_int(getattr(sr_node, "itemID", None))
    if item_id is not None and item_id <= 0:
        item_id = None
    category_id = _coerce_optional_int(getattr(rec, "categoryID", None)) if rec is not None else None
    if category_id is None and sr_node is not None:
        category_id = _coerce_optional_int(getattr(sr_node, "categoryID", None))
    group_id = _coerce_optional_int(getattr(rec, "groupID", None)) if rec is not None else None
    if group_id is None and sr_node is not None:
        group_id = _coerce_optional_int(getattr(sr_node, "groupID", None))
    if category_id is None or group_id is None:
        try:
            import evetypes as _evetypes
            if category_id is None and hasattr(_evetypes, "GetCategoryID"):
                category_id = _coerce_optional_int(_evetypes.GetCategoryID(type_id))
            if group_id is None and hasattr(_evetypes, "GetGroupID"):
                group_id = _coerce_optional_int(_evetypes.GetGroupID(type_id))
        except Exception:
            pass
    is_container = bool(
        (sr_node is not None and getattr(sr_node, "isContainer", False) is True)
        or (getattr(entry, "isContainer", False) is True)
        or (group_id in (12, 340, 448, 649))
    )
    return {
        "type_id": type_id,
        "item_id": item_id,
        "category_id": category_id,
        "group_id": group_id,
        "is_container": is_container,
    }


def _maybe_showinfo_after_silent_item_dblclick(entry, sr_node, pre_state, sm_obj):
    info = _extract_inventory_entry_info(entry, sr_node=sr_node)
    if info is None:
        return None
    cat_id = info["category_id"]
    if cat_id in (6, 9) or info["is_container"]:
        return None
    sess = getattr(__builtin__, "session", None)
    in_space = bool(
        sess is not None
        and _coerce_optional_int(getattr(sess, "solarsystemid", None))
        and not _coerce_optional_int(getattr(sess, "stationid", None))
        and not _coerce_optional_int(getattr(sess, "structureid", None))
    )
    if cat_id == 65 and in_space:
        return None
    post_state = _capture_dbl_click_ui_state(sm_obj)
    state_unchanged = (
        post_state["wins"] == pre_state["wins"]
        and post_state["modal_count"] == pre_state["modal_count"]
        and post_state["ship_id"] == pre_state["ship_id"]
        and post_state["view_sig"] == pre_state["view_sig"]
        and post_state["is_deploying"] == pre_state["is_deploying"]
        and post_state["flight_seq"] == pre_state["flight_seq"]
        and post_state["scatter_seq"] == pre_state["scatter_seq"]
    )
    if not state_unchanged:
        return None
    # Require a window registry to prove no window opened unless this is a docked
    # structure whose InvItem.OnDblClick hits StructureDeployment.Deploy's early return (#1303).
    if not post_state["has_registry"] and not (cat_id == 65 and not in_space):
        return None
    if sm_obj is None:
        return None
    svcs = getattr(sm_obj, "services", None)
    info_svc = svcs.get("info") if isinstance(svcs, dict) else None
    if info_svc is None and hasattr(sm_obj, "GetService"):
        try:
            info_svc = sm_obj.GetService("info")
        except Exception:
            info_svc = None
    if info_svc is None or not hasattr(info_svc, "ShowInfo"):
        return None
    try:
        if info["item_id"] is not None:
            info_svc.ShowInfo(info["type_id"], itemID=info["item_id"])
        else:
            info_svc.ShowInfo(info["type_id"])
    except Exception as exc:
        if exc.__class__.__name__ == "UserError":
            _notify_user_error(exc, async_uthread=True)
            return _format_user_error(exc)
        raise
    after_state = _capture_dbl_click_ui_state(sm_obj)
    if after_state["has_registry"] and after_state["wins"] == post_state["wins"]:
        H._sleep_ms(150)
    return "ShowInfo"


def _run_double_click_action(entry, sr_node, dbl_attr, dbl_fn):
    sm_obj = getattr(__builtin__, "sm", None)
    pre_state = _capture_dbl_click_ui_state(sm_obj)
    ok, err_str = _invoke_dbl_callable(dbl_fn)
    if not ok:
        return err_str
    fallback = _maybe_showinfo_after_silent_item_dblclick(entry, sr_node, pre_state, sm_obj)
    if fallback:
        if fallback.startswith("UserError("):
            return fallback
        return "%s->%s" % (dbl_attr, fallback)
    return dbl_attr


try:
    _HOOK_STR_TYPES = (basestring,)
except NameError:
    _HOOK_STR_TYPES = (str, bytes)

try:
    _HOOK_INT_TYPES = (int, long, float)
except NameError:
    _HOOK_INT_TYPES = (int, float)

_CLUSTER_SHUTDOWN_MODAL_MARKERS = getattr(
    H,
    "_CLUSTER_SHUTDOWN_MODAL_MARKERS",
    (
        "clustershuttingdown",
        "cluster shutdown in progress",
        "daily cluster downtime",
        "non-gm logins are rejected",
        "cluster is currently shutting down",
        "server is shutting down",
    ),
)

_DISCONNECT_MODAL_MARKERS = _CLUSTER_SHUTDOWN_MODAL_MARKERS + (
    "connection lost",
    "socket was closed",
    "disconnected from",
)


def _is_under_visible_root(node, root):
    if node is None or root is None or not H._is_widget_visible(root):
        return False
    cur = node
    for _ in range(32):
        if cur is None:
            return False
        if not H._is_widget_visible(cur):
            return False
        if cur is root:
            return True
        cur = getattr(cur, "parent", None)
    return False


def _is_node_inside_modal(node):
    if node is None:
        return False
    uic = _get_uicore()
    if uic is None:
        return False
    for root in H._iter_visible_modal_roots(uic):
        if _is_under_visible_root(node, root):
            return True
    return False


def _is_node_inside_login_or_charsel(node):
    if node is None:
        return False
    uic = _get_uicore()
    lyr = getattr(uic, "layer", None) if uic is not None else None
    if lyr is not None:
        for lname in ("login", "charsel"):
            lobj = getattr(lyr, lname, None)
            if lobj is not None and _is_under_widget(node, lobj):
                return True
    cur = node
    for _ in range(20):
        if cur is None:
            break
        nm = getattr(cur, "name", None)
        if isinstance(nm, _HOOK_STR_TYPES) and str(nm).lower() in ("login", "charsel", "l_login", "l_charsel"):
            return True
        cur = getattr(cur, "parent", None)
    return False


def _active_disconnect_modal_info():
    uic = _get_uicore()
    if uic is None:
        return ("", None)
    for root in H._iter_visible_modal_roots(uic):
        frags = H._collect_widget_text_fragments(root, max_nodes=30)
        if not frags:
            continue
        low = " ".join(frags).lower()
        for marker in _DISCONNECT_MODAL_MARKERS:
            if marker in low:
                if marker in _CLUSTER_SHUTDOWN_MODAL_MARKERS:
                    return ("ClusterShuttingDown", root)
                return ("ConnectionLost", root)
    return ("", None)


def _active_disconnect_modal_tag():
    return _active_disconnect_modal_info()[0]


_SCALAR_SESSION_CHECK_KEYS = (
    "userid",
    "charid",
    "corpid",
    "allianceid",
    "warfactionid",
    "fleetid",
    "wingid",
    "squadid",
    "shipid",
    "locationid",
    "stationid",
    "structureid",
    "solarsystemid",
    "solarsystemid2",
    "constellationid",
    "regionid",
    "hqID",
    "baseID",
)
_SESSION_CHECK_ATTR_NAMES = (
    "sessionCheck",
    "_Moniker__sessionCheck",
    "_ObjectCall__sessionCheck",
)
_SESSION_CHECK_NESTED_KEYS = (
    "moniker",
    "_PasswordHandlerObjectWrapper__object",
    "_Moniker__boundObject",
    "__boundObject__",
    "boundObject",
)


def _session_disconnect_reason(sess):
    """Return a SessionDisconnected reason when a live EVE session is logged out or torn down.

    EVE client sessions always keep ``session.clientID == 0`` (CoreSession default) even
    while connected, so only ``userid``, ``charid``, and location attributes indicate health.
    """
    if sess is None:
        return ""
    if hasattr(sess, "userid") and not getattr(sess, "userid", None):
        return "SessionDisconnected(no_userid)"
    if hasattr(sess, "charid") and (
        hasattr(sess, "stationid")
        or hasattr(sess, "structureid")
        or hasattr(sess, "solarsystemid2")
        or hasattr(sess, "solarsystemid")
    ):
        has_world = bool(
            getattr(sess, "charid", None)
            and (
                getattr(sess, "stationid", None)
                or getattr(sess, "structureid", None)
                or getattr(sess, "solarsystemid2", None)
                or getattr(sess, "solarsystemid", None)
            )
        )
        if not has_world:
            return "SessionDisconnected(no_world_session)"
    return ""


def _has_live_world_session(sess_live):
    """Return True when the live session is authenticated on an active char and location."""
    if sess_live is None or _session_disconnect_reason(sess_live):
        return False
    return bool(
        getattr(sess_live, "charid", None)
        and (
            getattr(sess_live, "stationid", None)
            or getattr(sess_live, "structureid", None)
            or getattr(sess_live, "solarsystemid2", None)
            or getattr(sess_live, "solarsystemid", None)
        )
    )


def _live_session_attr(sess_live, attr_name):
    if sess_live is None:
        return None
    if attr_name == "locationid" and not hasattr(sess_live, "locationid"):
        return (
            getattr(sess_live, "stationid", None)
            or getattr(sess_live, "structureid", None)
            or getattr(sess_live, "solarsystemid", None)
            or getattr(sess_live, "solarsystemid2", None)
        )
    return getattr(sess_live, attr_name, None)


def _collect_session_check_dicts(obj, _depth=0, _seen=None):
    """Collect sessionCheck dicts from obj and wrapped moniker/boundObject proxies without __getattr__."""
    if obj is None or _depth > 3:
        return []
    if isinstance(obj, (bool, float, _PY_INT_TYPES, _HOOK_INT_TYPES)) or isinstance(obj, _TEXT_TYPES) or isinstance(obj, _SKIP_RECORD_TYPES):
        return []
    if isinstance(obj, (tuple, list, dict, set, frozenset)):
        return []
    if _seen is None:
        _seen = set()
    oid_obj = id(obj)
    if oid_obj in _seen:
        return []
    _seen.add(oid_obj)

    checks = []
    own_d = _safe_own_dict(obj)
    for attr_name in _SESSION_CHECK_ATTR_NAMES:
        sc = own_d.get(attr_name) if own_d is not None else _safe_own_slot_attr(obj, attr_name)
        if isinstance(sc, dict):
            checks.append(sc)
    if _depth < 3:
        for nested_name in _SESSION_CHECK_NESTED_KEYS:
            nested_obj = own_d.get(nested_name) if own_d is not None else _safe_own_slot_attr(obj, nested_name)
            if nested_obj is not None:
                checks.extend(_collect_session_check_dicts(nested_obj, _depth + 1, _seen))
    return checks


def _session_check_value_matches(live_val, key, expected):
    if expected is None:
        return live_val is None
    if isinstance(expected, (tuple, list, set, frozenset)):
        return any(_session_check_value_matches(live_val, key, item) for item in expected)
    if isinstance(expected, _HOOK_INT_TYPES) and not isinstance(expected, bool):
        if key != "userid" and int(expected) == 1:
            return bool(live_val)
        return live_val == expected
    return True


def _inventory_proxy_matches_session(iv, sess_live):
    for sess_check in _collect_session_check_dicts(iv):
        for ck, expected in sess_check.items():
            if ck in _SCALAR_SESSION_CHECK_KEYS:
                live_val = _live_session_attr(sess_live, ck)
                if not _session_check_value_matches(live_val, ck, expected):
                    return False
    return True


def _filter_session_safe_inventories(invs, sess_live):
    """Skip bound inventory proxies whose direct or wrapped sessionCheck mismatches the live session."""
    safe = {}
    for key, iv in list(invs.items()):
        if not _inventory_proxy_matches_session(iv, sess_live):
            continue
        safe[key] = iv
    return safe


def _preclick_block_reason(node):
    modal_tag, modal_root = _active_disconnect_modal_info()
    if modal_tag:
        if node is not None and _is_under_visible_root(node, modal_root):
            return ""
        return "ModalBlocked(%s)" % (modal_tag,)
    if node is not None and _is_node_inside_modal(node):
        return ""
    sess = getattr(__builtin__, "session", None)
    reason = _session_disconnect_reason(sess)
    if reason and not _is_node_inside_login_or_charsel(node):
        return reason
    return ""


def _click_rejection_error(click_res, slot_name=None):
    s = str(click_res)
    if s.startswith("NeedsLockedTarget"):
        if slot_name:
            return "Module %s requires a locked target (loaded targeting cursor); call lock_target first" % (slot_name,)
        return "Module requires a locked target (loaded targeting cursor); call lock_target first"
    if s.startswith("UserError("):
        return "Client action rejected with %s" % (click_res,)
    if s.startswith("StaleModuleButton("):
        if slot_name:
            return "Module %s is stale (%s)" % (slot_name, click_res)
        return "Stale module button skipped (%s)" % (click_res,)
    if s.startswith(("ModalBlocked(", "SessionDisconnected(")):
        return "Action blocked while disconnected or disconnect modal active (%s)" % (click_res,)
    return ""


def _resolve_carbon_click_handler(node, event_name):
    """Return (callable_fn, args, label) via CarbonUI/eveui FindEventHandler, or None."""
    find_evt_fn = getattr(node, "FindEventHandler", None)
    if not callable(find_evt_fn):
        return None
    has_evt_fn = getattr(node, "HasEventHandler", None)
    if callable(has_evt_fn):
        try:
            if not has_evt_fn(event_name):
                return None
        except Exception:
            pass
    try:
        found = find_evt_fn(event_name)
    except Exception:
        return None
    if not isinstance(found, (tuple, list)) or len(found) != 2:
        return None
    handler, h_args = found
    arg_seq = tuple(h_args) if isinstance(h_args, (list, tuple)) else ()
    if callable(handler):
        return (handler, arg_seq, event_name)
    if isinstance(handler, (tuple, list)) and len(handler) >= 1 and callable(handler[0]):
        return (handler[0], tuple(handler[1:]) + arg_seq, "%s(tuple)" % (event_name,))
    return None


def _resolve_dispatch_callable(node, kind, target_name, has_evt_fn=None):
    """Resolve (callable_fn, base_args, label) for a CarbonUI event or attribute handler."""
    if kind == "event":
        return _resolve_carbon_click_handler(node, target_name)
    if target_name in ("OnClick", "OnDblClick", "OnMouseDown", "OnMouseUp") and callable(has_evt_fn):
        try:
            if not has_evt_fn(target_name):
                return None
        except Exception:
            pass
    fn = getattr(node, target_name, None)
    if callable(fn):
        return (fn, (), target_name)
    if isinstance(fn, tuple) and len(fn) >= 1 and callable(fn[0]):
        return (fn[0], fn[1:], "%s(tuple)" % (target_name,))
    return None


def _dispatch_paired_mouse_up(node, has_evt_fn=None):
    """Release left-button press state via OnMouseUp when OnMouseDown handled a left click."""
    if node is None or getattr(node, "destroyed", False):
        return
    resolved_up = _resolve_dispatch_callable(
        node, "event", "OnMouseUp", has_evt_fn=has_evt_fn
    )
    if resolved_up is None:
        resolved_up = _resolve_dispatch_callable(
            node, "attr", "OnMouseUp", has_evt_fn=has_evt_fn
        )
    if resolved_up is None:
        return
    up_fn, up_args, _ = resolved_up
    up_args = _mouse_down_invoke_args(up_fn, up_args, False)
    up_fn(*up_args)


def _run_widget_click_callable(
    fn,
    invoke_args,
    label,
    node,
    cmd_pre,
    clicked_pinned_tp,
    pair_mouse_up=False,
    has_evt_fn=None,
):
    """Execute a resolved click callback with shared UserError, tooltip, and combat-cursor handling."""
    down_failed = True
    try:
        try:
            fn(*invoke_args)
            down_failed = False
        finally:
            if hasattr(node, "selecting") and getattr(node, "selecting", 0):
                try:
                    node.selecting = 0
                except Exception:
                    pass
            if pair_mouse_up:
                if down_failed:
                    try:
                        _dispatch_paired_mouse_up(node, has_evt_fn=has_evt_fn)
                    except Exception:
                        pass
                else:
                    _dispatch_paired_mouse_up(node, has_evt_fn=has_evt_fn)
    except Exception as exc:
        if clicked_pinned_tp is not None:
            _close_pinned_tooltip_panel(clicked_pinned_tp)
        if exc.__class__.__name__ == "UserError":
            _notify_user_error(exc, async_uthread=True)
            return _format_user_error(exc)
        raise
    if clicked_pinned_tp is not None:
        _close_pinned_tooltip_panel(clicked_pinned_tp)
    if cmd_pre is not None and getattr(cmd_pre, "combatFunctionLoaded", None) is not None and hasattr(cmd_pre, "UnloadCombatCommand"):
        try:
            cmd_pre.UnloadCombatCommand()
        except Exception:
            pass
        return "NeedsLockedTarget(%s)" % (label,)
    return label


def _get_carbon_mouse_button(right_click):
    try:
        import carbonui.uiconst as _uiconst
        return getattr(_uiconst, "MOUSERIGHT", 1) if right_click else getattr(_uiconst, "MOUSELEFT", 0)
    except Exception:
        return 1 if right_click else 0


def _accepts_extra_positional_arg(fn, bound_arg_count=0):
    """Return False only when fn's Python signature strictly cannot take another positional arg."""
    target = fn
    consumed = int(bound_arg_count or 0)
    for _ in range(16):
        if not isinstance(target, functools.partial):
            break
        p_args = target.args
        if isinstance(p_args, (tuple, list)):
            consumed += len(p_args)
        target = target.func
    if isinstance(target, _py_types.MethodType):
        if getattr(target, "__self__", None) is not None and getattr(target, "__func__", None) is not None:
            consumed += 1
            target = target.__func__
    code = getattr(target, "__code__", None) or getattr(target, "func_code", None)
    if not isinstance(code, _py_types.CodeType):
        return True
    co_flags = getattr(code, "co_flags", 0)
    co_argcount = getattr(code, "co_argcount", 0)
    if not isinstance(co_flags, int) or not isinstance(co_argcount, int):
        return True
    if co_flags & 0x04:
        return True
    return (co_argcount - consumed) >= 1


def _mouse_down_invoke_args(fn, base_args, right_click):
    arg_seq = tuple(base_args) if base_args else ()
    if _accepts_extra_positional_arg(fn, len(arg_seq)):
        return arg_seq + (_get_carbon_mouse_button(right_click),)
    return arg_seq


def _resolve_double_click_entry_action(target_node):
    """Resolve double-click callback on target_node via FindEventHandler, attributes, or controller."""
    resolved_dbl = _resolve_carbon_click_handler(target_node, "OnDblClick")
    if resolved_dbl is not None:
        d_fn, d_args, d_lbl = resolved_dbl
        dbl_call = (lambda _fn=d_fn, _args=d_args: _fn(*_args)) if d_args else d_fn
        return (d_lbl, dbl_call)
    has_evt_fn = getattr(target_node, "HasEventHandler", None)
    for dbl_attr in ("OnDblClick", "on_double_click", "DoubleClick"):
        if dbl_attr == "OnDblClick" and callable(has_evt_fn):
            try:
                if not has_evt_fn("OnDblClick"):
                    continue
            except Exception:
                pass
        dbl_fn = getattr(target_node, dbl_attr, None)
        if callable(dbl_fn):
            return (dbl_attr, dbl_fn)
        if isinstance(dbl_fn, tuple) and len(dbl_fn) >= 1 and callable(dbl_fn[0]):
            return (
                "%s(tuple)" % (dbl_attr,),
                (lambda _fn=dbl_fn[0], _args=dbl_fn[1:]: _fn(*_args)),
            )
    ctrl_obj = getattr(target_node, "controller", None)
    if ctrl_obj is not None and callable(getattr(ctrl_obj, "on_double_click", None)):
        return ("controller.on_double_click", ctrl_obj.on_double_click)
    return None


def _disabled_widget_result(target):
    return "disabled_widget(%s)" % (_safe_str(getattr(target, "name", "") or target.__class__.__name__, 48),)


def _invoke_widget_click(node, right_click=False, double_click=False, click_x=None, click_y=None):
    blocked_reason = _preclick_block_reason(node)
    if blocked_reason:
        return blocked_reason
    _close_neocom_panels_if_outside(node)
    _close_utilmenu_if_outside(node)
    _close_context_menus_if_outside(node)
    if node is not None:
        for ch in list(getattr(node, "children", []) or []):
            ch_cls = ch.__class__.__name__
            ch_name = _safe_str(getattr(ch, "name", ""), 48)
            if (
                ch_cls in ("ModuleButton", "ShipItemCard")
                or ch_name.startswith("ModuleButton")
                or (node.__class__.__name__ == "SE_BaseClassCore" and ("Card" in ch_cls or ch_name.startswith("ItemEntry_")))
            ):
                node = ch
                break
    stale_mod = _stale_module_button_reason(node)
    if stale_mod:
        return stale_mod
    try:
        uic_xy = _get_uicore()
        uilib = getattr(uic_xy, "uilib", None) if uic_xy is not None else None
        if uilib is not None:
            if click_x is not None and click_y is not None:
                uilib.x = int(click_x)
                uilib.y = int(click_y)
            elif node is not None:
                rx, ry, rw, rh = _widget_abs_rect(node)
                if rw > 0 and rh > 0:
                    uilib.x = int(rx + (rw // 2))
                    uilib.y = int(ry + (rh // 2))
            _set_uilib_mouseover(uilib, node)
            _prime_label_inline_link(node, uilib=uilib, click_x=click_x, click_y=click_y)
    except Exception:
        _clear_py2_exc()
    if _dismiss_pinned_tooltip_if_outside(node, close_if_owner=True):
        return "CloseTooltipPanel(%s)" % (_safe_str(getattr(node, "name", ""), 48),)
    if not right_click and getattr(node, "enabled", None) is False:
        return _disabled_widget_result(node)
    edit_w = _resolve_editable_widget(node)
    if edit_w is not None:
        try:
            uic = _get_uicore()
            reg = getattr(uic, "registry", None) if uic is not None else None
            if reg is not None and hasattr(reg, "SetFocus"):
                reg.SetFocus(edit_w)
        except Exception:
            pass
    if (
        right_click
        or getattr(node, "expandOnLeft", False)
        or _safe_str(getattr(getattr(node, "__class__", None), "__name__", ""), 48) in ("ListSurroundingsBtn", "MenuButtonIcon", "MenuButton")
    ):
        cur = node
        for _ in range(5):
            if cur is None:
                break
            cur_cls = _safe_str(getattr(getattr(cur, "__class__", None), "__name__", ""), 48)
            has_menu = hasattr(cur, "GetMenu") and (
                not hasattr(cur, "HasEventHandler")
                or cur.HasEventHandler("GetMenu")
                or right_click
                or getattr(cur, "expandOnLeft", False)
                or cur_cls in ("ListSurroundingsBtn", "MenuButtonIcon", "MenuButton")
            )
            if has_menu:
                try:
                    if right_click:
                        try:
                            sr = getattr(cur, "sr", None)
                            sr_node = getattr(sr, "node", None) if sr is not None else None
                            scroll = getattr(sr_node, "scroll", None) if sr_node is not None else None
                            if sr_node is not None and scroll is not None and not getattr(sr_node, "selected", False):
                                if hasattr(scroll, "SelectNode"):
                                    scroll.SelectNode(sr_node)
                            elif hasattr(cur, "Select") and not getattr(cur, "isSelected", False):
                                cur.Select()
                        except Exception:
                            pass
                    try:
                        from carbonui.control.contextMenu.menuUtil import CloseContextMenus
                        CloseContextMenus()
                    except Exception:
                        pass
                    from carbonui.control.contextMenu.contextMenu import ShowMenu
                    ShowMenu(cur)
                    try:
                        wx, wy, ww, wh = _widget_abs_rect(cur)
                        uic = _get_uicore()
                        mlayer = getattr(getattr(uic, "layer", None), "menu", None) if uic is not None else None
                        desk = getattr(uic, "desktop", None) if uic is not None else None
                        dw = int(getattr(desk, "width", 1280) or 1280) if desk is not None else 1280
                        dh = int(getattr(desk, "height", 800) or 800) if desk is not None else 800
                        if mlayer is not None and (wx > 0 or wy > 0):
                            for mch in list(getattr(mlayer, "children", []) or []):
                                if not getattr(mch, "destroyed", False) and _safe_str(getattr(mch, "name", ""), 32) == "menuview":
                                    _, _, mw, mh = _widget_abs_rect(mch)
                                    tx = int(click_x) if (click_x is not None and click_x > 0) else int(wx + min(ww // 2, 40))
                                    ty = int(wy + min(wh // 2, 16))
                                    mch.left = max(4, min(max(4, dw - max(mw, 160) - 4), tx))
                                    mch.top = max(4, min(max(4, dh - max(mh, 120) - 4), ty))
                    except Exception:
                        pass
                    return "ShowMenu(%s)" % (_safe_str(getattr(cur, "name", "") or cur_cls, 48),)
                except Exception:
                    show_tb = traceback.format_exc()
                    try:
                        menu = cur.GetMenu()
                        try:
                            import evomu_site as _es_m
                            _es_m._log_exc_line("ShowMenu(%s) failed:\n%s" % (_safe_str(getattr(cur, "name", "") or cur_cls, 48), show_tb))
                        except Exception:
                            pass
                        return "GetMenu(%d)" % (len(menu or []),)
                    except Exception as menu_exc:
                        if menu_exc.__class__.__name__ == "UserError":
                            _notify_user_error(menu_exc, async_uthread=True)
                            return _format_user_error(menu_exc)
                        is_explicit_menu = (
                            right_click
                            or bool(getattr(cur, "expandOnLeft", False))
                            or cur_cls in ("ListSurroundingsBtn", "MenuButtonIcon", "MenuButton")
                        )
                        if is_explicit_menu:
                            raise
                        try:
                            import evomu_site as _es_m
                            _es_m._log_exc_line("ShowMenu(%s) failed:\n%s" % (_safe_str(getattr(cur, "name", "") or cur_cls, 48), show_tb))
                            _es_m._log_exc_line("GetMenu(%s) failed:\n%s" % (_safe_str(getattr(cur, "name", "") or cur_cls, 48), traceback.format_exc()))
                        except Exception:
                            pass
            cur = getattr(cur, "parent", None)
    if getattr(node, "enabled", None) is False:
        return _disabled_widget_result(node)
    if not right_click:
        cur_menu = node
        for _ in range(4):
            if cur_menu is None:
                break
            cls_menu = _safe_str(getattr(getattr(cur_menu, "__class__", None), "__name__", ""), 48)
            if "MenuEntry" in cls_menu:
                m_data = getattr(cur_menu, "menuEntryData", None) or getattr(cur_menu, "menu_entry_data", None)
                has_sub = False
                try:
                    if hasattr(cur_menu, "HasSubMenuData") and cur_menu.HasSubMenuData():
                        has_sub = True
                    elif m_data is not None and (
                        (hasattr(m_data, "HasSubMenuData") and m_data.HasSubMenuData())
                        or getattr(m_data, "_subMenuData", None) is not None
                        or getattr(m_data, "subMenuData", None) is not None
                    ):
                        has_sub = True
                except Exception:
                    pass
                if has_sub and hasattr(cur_menu, "ReconstructSubMenuView"):
                    try:
                        uilib_sub = getattr(_get_uicore(), "uilib", None)
                        _set_uilib_mouseover(uilib_sub, cur_menu)
                    except Exception:
                        _clear_py2_exc()
                    try:
                        if hasattr(cur_menu, "_CollapseSiblingSubMenus"):
                            cur_menu._CollapseSiblingSubMenus()
                    except Exception:
                        pass
                    cur_menu.ReconstructSubMenuView()
                    return "ExpandSubMenu(%s)" % (_safe_str(getattr(cur_menu, "name", ""), 48),)
                if m_data is not None and callable(getattr(m_data, "func", None)):
                    try:
                        try:
                            if hasattr(cur_menu, "ExecuteFunction"):
                                cur_menu.ExecuteFunction()
                            else:
                                m_data.ExecuteFunction()
                        except Exception as exc:
                            if exc.__class__.__name__ == "UserError":
                                _notify_user_error(exc, async_uthread=True)
                                return _format_user_error(exc)
                            raise
                    finally:
                        if hasattr(cur_menu, "_OnFunctionCalled"):
                            try:
                                cur_menu._OnFunctionCalled()
                            except Exception:
                                pass
                        try:
                            from carbonui.control.contextMenu.menuUtil import CloseContextMenus
                            CloseContextMenus()
                        except Exception:
                            pass
                    return "ExecuteFunction(%s)" % (_safe_str(getattr(cur_menu, "name", ""), 48),)
            cur_menu = getattr(cur_menu, "parent", None)

        cls_node = _safe_str(getattr(getattr(node, "__class__", None), "__name__", ""), 48)
        if cls_node == "SelectedItemButton":
            dis_hint = _strip_tags(_safe_str(getattr(node, "disabledHint", ""), 80))
            if bool(dis_hint) or (hasattr(node, "IsEnabled") and not node.IsEnabled()):
                return "disabled_selected_item_button(%s)" % (dis_hint or _safe_str(getattr(node, "name", ""), 48),)
            m_data = getattr(node, "menuEntryData", None)
            if m_data is not None and not callable(getattr(m_data, "func", None)):
                cmd_name = _safe_str(getattr(node, "cmdName", ""), 48)
                sel_item_id = getattr(node, "itemID", None)
                if not sel_item_id:
                    cur_p = getattr(node, "parent", None)
                    for _ in range(12):
                        if cur_p is None:
                            break
                        sel_item_id = getattr(cur_p, "itemID", None)
                        if sel_item_id:
                            break
                        cur_p = getattr(cur_p, "parent", None)
                if not sel_item_id:
                    try:
                        from eve.client.script.parklife import states as _park_states
                        st_svc = sm.GetService("stateSvc") if hasattr(sm, "GetService") else None
                        if st_svc is not None and hasattr(st_svc, "GetExclState"):
                            sel_item_id = st_svc.GetExclState(_park_states.selected)
                    except Exception:
                        pass
                if not sel_item_id:
                    try:
                        tgt_svc = sm.GetService("target") if hasattr(sm, "GetService") else None
                        if tgt_svc is not None and hasattr(tgt_svc, "GetActiveTargetID"):
                            sel_item_id = tgt_svc.GetActiveTargetID()
                    except Exception:
                        pass
                if sel_item_id:
                    try:
                        try:
                            sm.ScatterEvent("OnSelectedItemButtonClicked", getattr(node, "uniqueUiName", None) or getattr(node, "name", ""))
                        except Exception:
                            pass
                        from eve.client.script.ui.services.menuSvcExtras import movementFunctions as _mv_fn
                        menu_svc = sm.GetService("menu")
                        if cmd_name == "CmdKeepItemAtRange":
                            _mv_fn.KeepAtRange(sel_item_id)
                            return "movementFunctions.KeepAtRange(%s)" % (sel_item_id,)
                        if cmd_name == "CmdOrbitItem":
                            _mv_fn.Orbit(sel_item_id)
                            return "movementFunctions.Orbit(%s)" % (sel_item_id,)
                        if cmd_name == "CmdApproachItem":
                            _mv_fn.Approach(sel_item_id)
                            return "movementFunctions.Approach(%s)" % (sel_item_id,)
                        if cmd_name == "CmdWarpToItem":
                            _mv_fn.WarpToItem(sel_item_id)
                            return "movementFunctions.WarpToItem(%s)" % (sel_item_id,)
                        if cmd_name == "CmdDockOrJumpOrActivateGate":
                            _mv_fn.DockOrJumpOrActivateGate(sel_item_id)
                            return "movementFunctions.DockOrJumpOrActivateGate(%s)" % (sel_item_id,)
                        if cmd_name == "CmdAlignToItem" and hasattr(menu_svc, "AlignTo"):
                            menu_svc.AlignTo(sel_item_id)
                            return "menu.AlignTo(%s)" % (sel_item_id,)
                        if cmd_name == "CmdLockTargetItem":
                            sm.GetService("target").TryLockTarget(sel_item_id)
                            return "target.TryLockTarget(%s)" % (sel_item_id,)
                    except Exception:
                        pass
                return "disabled_selected_item_button"

        slider_res = _set_slider_from_x(node, click_x)
        if slider_res is not None:
            return slider_res

        try:
            from carbonui.control.contextMenu.menuUtil import CloseContextMenus
            CloseContextMenus()
        except Exception:
            pass

        cur_num_btn = node
        for _ in range(3):
            if cur_num_btn is None:
                break
            bname = _safe_str(getattr(cur_num_btn, "name", ""), 32)
            if bname in ("upButton", "downButton"):
                step_dir = 1 if bname == "upButton" else -1
                cur_num_edit = getattr(cur_num_btn, "parent", None)
                for _ in range(4):
                    if cur_num_edit is None:
                        break
                    if hasattr(cur_num_edit, "ChangeNumericValue"):
                        try:
                            cur_num_edit.ChangeNumericValue(step_dir)
                            if hasattr(cur_num_edit, "OnChange") and hasattr(cur_num_edit, "GetText"):
                                cur_num_edit.OnChange(cur_num_edit.GetText())
                            return "ChangeNumericValue(%d)" % (step_dir,)
                        except Exception:
                            pass
                    cur_num_edit = getattr(cur_num_edit, "parent", None)
                break
            cur_num_btn = getattr(cur_num_btn, "parent", None)

        cur_entry = node
        for _ in range(4):
            if cur_entry is None:
                break
            sr_obj = getattr(cur_entry, "sr", None)
            sr_node = getattr(sr_obj, "node", None) if sr_obj is not None else None
            if sr_node is not None:
                if hasattr(cur_entry, "OnMouseDown"):
                    try:
                        cur_entry.OnMouseDown()
                    except Exception:
                        pass
                item_id = getattr(sr_node, "itemID", None)
                if item_id is not None:
                    try:
                        sm_obj = getattr(__builtin__, "sm", None)
                        st_svc = sm_obj.GetService("stateSvc") if sm_obj is not None else None
                        if st_svc is not None and hasattr(st_svc, "SetState"):
                            from eve.client.script.parklife import states as _park_states
                            st_svc.SetState(item_id, _park_states.selected, 1)
                    except Exception:
                        pass
                if double_click:
                    if getattr(cur_entry, "enabled", None) is False:
                        return _disabled_widget_result(cur_entry)
                    try:
                        scroll = getattr(sr_node, "scroll", None)
                        if scroll is not None and not getattr(sr_node, "selected", False):
                            if hasattr(scroll, "SelectNode"):
                                scroll.SelectNode(sr_node)
                        elif hasattr(cur_entry, "Select") and not getattr(cur_entry, "isSelected", False):
                            cur_entry.Select()
                    except Exception:
                        pass
                    resolved_dbl = _resolve_double_click_entry_action(cur_entry)
                    if resolved_dbl is not None:
                        dbl_attr, dbl_fn = resolved_dbl
                        return _run_double_click_action(cur_entry, sr_node, dbl_attr, dbl_fn)
                break
            cur_entry = getattr(cur_entry, "parent", None)

        if double_click:
            cur_dbl = node
            for _ in range(4):
                if cur_dbl is None:
                    break
                if getattr(cur_dbl, "enabled", None) is False:
                    return _disabled_widget_result(cur_dbl)
                resolved_dbl = _resolve_double_click_entry_action(cur_dbl)
                if resolved_dbl is not None:
                    dbl_attr, dbl_fn = resolved_dbl
                    return _run_double_click_action(cur_dbl, None, dbl_attr, dbl_fn)
                cur_dbl = getattr(cur_dbl, "parent", None)

        icon_btn = getattr(node, "iconBtn", None)
        if icon_btn is None:
            for ch in list(getattr(node, "children", []) or []):
                if getattr(ch, "name", "") == "iconBtn":
                    icon_btn = ch
                    break
                for gch in list(getattr(ch, "children", []) or []):
                    if getattr(gch, "name", "") == "iconBtn":
                        icon_btn = gch
                        break
        if icon_btn is not None and icon_btn is not node and hasattr(icon_btn, "OnClick"):
            try:
                icon_btn.OnClick()
                return "iconBtn.OnClick"
            except Exception:
                pass

    raised_wnd_name = None
    if not right_click:
        cur_w = node
        for _ in range(14):
            if cur_w is None:
                break
            wcls = _safe_str(getattr(getattr(cur_w, "__class__", None), "__name__", ""), 64)
            # Fixes #1289: skip child layout containers like FormWnd so SetOrder(0) does not
            # move TOALL containers ahead of TOTOP/TOBOTTOM siblings inside the parent Window.
            if _is_top_level_window_node(cur_w):
                try:
                    if hasattr(cur_w, "SetOrder"):
                        cur_w.SetOrder(0)
                    uic = _get_uicore()
                    reg = getattr(uic, "registry", None) if uic is not None else None
                    if reg is not None and hasattr(reg, "SetFocus"):
                        reg.SetFocus(cur_w)
                    raised_wnd_name = _safe_str(getattr(cur_w, "windowID", None) or getattr(cur_w, "name", "") or wcls, 64)
                except Exception:
                    pass
                break
            cur_w = getattr(cur_w, "parent", None)

    uic_pre = _get_uicore()
    cmd_pre = getattr(uic_pre, "cmd", None) if uic_pre is not None else None
    if cmd_pre is not None and getattr(cmd_pre, "combatFunctionLoaded", None) is not None and hasattr(cmd_pre, "UnloadCombatCommand"):
        try:
            cmd_pre.UnloadCombatCommand()
        except Exception:
            pass
    if hasattr(node, "selecting") and getattr(node, "selecting", 0):
        try:
            node.selecting = 0
        except Exception:
            pass
    if not right_click and not double_click and _is_tooltip_panel_trigger(node):
        tp_res = _trigger_tooltip_panel(node)
        if tp_res:
            return tp_res
    _clicked_pinned_tp = None
    if not right_click and not double_click and node is not None:
        try:
            _node_mro = [c.__name__ for c in getattr(getattr(node, "__class__", None), "__mro__", ())]
            if any("ButtonTooltipRow" in _cn for _cn in _node_mro):
                _u_tp = _get_uicore()
                _ul_tp = getattr(_u_tp, "uilib", None) if _u_tp is not None else None
                _th_tp = getattr(_ul_tp, "tooltipHandler", None) if _ul_tp is not None else None
                _tp_cand = getattr(_th_tp, "tooltipPanel", None) if _th_tp is not None else None
                if _tp_cand is not None and not getattr(_tp_cand, "destroyed", False) and getattr(_tp_cand, "_evomu_pinned", False) and _is_under_widget(node, _tp_cand):
                    _clicked_pinned_tp = _tp_cand
                else:
                    _lyr_tp = getattr(_u_tp, "layer", None) if _u_tp is not None else None
                    _ml_tp = getattr(_lyr_tp, "menu", None) if _lyr_tp is not None else None
                    for _ch_tp in list(getattr(_ml_tp, "children", []) or []):
                        if not getattr(_ch_tp, "destroyed", False) and getattr(_ch_tp, "_evomu_pinned", False) and _is_under_widget(node, _ch_tp):
                            _clicked_pinned_tp = _ch_tp
                            break
        except Exception:
            _clicked_pinned_tp = None
    if not right_click:
        _reset_stale_combo_dropdown(node)
    has_evt_fn = getattr(node, "HasEventHandler", None)
    if right_click:
        dispatch_plan = (
            ("event", "OnMouseDown"),
            ("attr", "OnMouseDown"),
        )
    elif double_click:
        dispatch_plan = (
            ("event", "OnDblClick"),
            ("attr", "OnDblClick"),
            ("attr", "on_double_click"),
            ("attr", "DoubleClick"),
            ("attr", "Click"),
            ("event", "OnClick"),
            ("attr", "OnClick"),
            ("attr", "on_click"),
            ("event", "OnMouseDown"),
            ("attr", "OnMouseDown"),
        )
    else:
        dispatch_plan = (
            ("attr", "Click"),
            ("event", "OnClick"),
            ("attr", "OnClick"),
            ("attr", "on_click"),
            ("event", "OnMouseDown"),
            ("attr", "OnMouseDown"),
        )
    for kind, target_name in dispatch_plan:
        resolved = _resolve_dispatch_callable(
            node, kind, target_name, has_evt_fn=has_evt_fn
        )
        if resolved is None:
            continue
        invoke_fn, invoke_args, invoke_label = resolved
        is_mouse_down = target_name == "OnMouseDown"
        if is_mouse_down:
            invoke_args = _mouse_down_invoke_args(invoke_fn, invoke_args, right_click)
        return _run_widget_click_callable(
            invoke_fn,
            invoke_args,
            invoke_label,
            node,
            cmd_pre,
            _clicked_pinned_tp,
            pair_mouse_up=(is_mouse_down and not right_click),
            has_evt_fn=has_evt_fn,
        )
    if raised_wnd_name:
        return "RaiseWindow(%s)" % (raised_wnd_name,)
    return "noop"


def _sample_ego_warp_state(sm):
    sess = getattr(__builtin__, "session", None)
    sid = int(getattr(sess, "shipid", 0) or 0) if sess is not None else 0
    svcs_w = getattr(sm, "services", {}) if sm is not None else {}
    michelle = svcs_w.get("michelle")
    fx_svc = svcs_w.get("fxSequencer") or svcs_w.get("FxSequencer")
    space_svc = svcs_w.get("space")
    bp = michelle.GetBallpark() if (michelle is not None and hasattr(michelle, "GetBallpark")) else None
    ball = bp.GetBall(sid) if (bp is not None and sid and hasattr(bp, "GetBall")) else None
    mode = int(getattr(ball, "mode", -1)) if ball is not None else -1
    vx = float(getattr(ball, "vx", 0.0) or 0.0) if ball is not None else 0.0
    vy = float(getattr(ball, "vy", 0.0) or 0.0) if ball is not None else 0.0
    vz = float(getattr(ball, "vz", 0.0) or 0.0) if ball is not None else 0.0
    speed = math.sqrt(vx * vx + vy * vy + vz * vz)
    fx_names = []
    if fx_svc is not None and sid:
        try:
            if hasattr(fx_svc, "GetAllBallActivationNames"):
                fx_names = list(fx_svc.GetAllBallActivationNames(sid) or [])
            elif hasattr(fx_svc, "GetActivations"):
                acts = []
                for a in list(fx_svc.GetActivations() or []):
                    a_sid = getattr(a, "shipID", getattr(a, "ballID", None))
                    if a_sid is not None:
                        try:
                            if int(a_sid) != sid:
                                continue
                        except Exception:
                            pass
                    guid = getattr(a, "guid", a)
                    if guid:
                        acts.append(str(guid))
                fx_names = acts
        except Exception:
            fx_names = []
    warp_cache_val = getattr(space_svc, "warpDestinationCache", None) if space_svc is not None else None
    has_warp_cache = (
        any(x is not None for x in warp_cache_val)
        if isinstance(warp_cache_val, (list, tuple))
        else bool(warp_cache_val is not None)
    )
    ego_type_id = 0
    ego_group_id = 0
    ego_dmg = None
    ego_slim = None
    if bp is not None and sid:
        try:
            ego_slim = (getattr(bp, "slimItems", {}) or {}).get(sid)
            if ego_slim is not None:
                ego_type_id = int(getattr(ego_slim, "typeID", 0) or 0)
                ego_group_id = int(getattr(ego_slim, "groupID", 0) or 0)
        except Exception:
            pass
        try:
            if hasattr(bp, "GetDamageState"):
                ds = bp.GetDamageState(sid)
                if isinstance(ds, (tuple, list)) and len(ds) >= 3 and ds[0] is not None:
                    ego_dmg = {
                        "shield": round(float(ds[0]), 3),
                        "armor": round(float(ds[1]), 3),
                        "hull": round(float(ds[2]), 3),
                    }
        except Exception:
            pass
    is_docked_sess = bool(
        sess is not None and (getattr(sess, "stationid", None) or getattr(sess, "structureid", None))
    )
    if is_docked_sess:
        _WARP_TELEMETRY["in_warp"] = False
    fx_lower = [str(x).lower() for x in fx_names]
    res = {
        "mode": mode,
        "speed_mps": round(speed, 2),
        "type_id": ego_type_id,
        "group_id": ego_group_id,
        "fx_activations": [str(x) for x in fx_names],
        "has_warp_dest_cache": has_warp_cache,
        "signal_in_warp": False if is_docked_sess else bool(_WARP_TELEMETRY["in_warp"]),
    }
    if ego_dmg is not None:
        res["damage_state"] = ego_dmg
    if (
        (ball is not None and bool(getattr(ball, "isCloaked", False)))
        or (ego_slim is not None and bool(getattr(ego_slim, "isCloaked", False)))
        or any("cloak" in fn for fn in fx_lower)
    ):
        res["is_cloaked"] = True
    if (
        (ball is not None and bool(getattr(ball, "isTethered", False)))
        or (ego_slim is not None and bool(getattr(ego_slim, "isTethered", False)))
        or any("tether" in fn for fn in fx_lower)
    ):
        res["is_tethered"] = True
    t_svc_w = svcs_w.get("target")
    ecm_jammers = (getattr(t_svc_w, "jammers", None) or getattr(t_svc_w, "jammedBy", None)) if t_svc_w is not None else None
    jammer_ids = []
    if isinstance(ecm_jammers, dict):
        raw_jseq = ecm_jammers.keys()
    elif isinstance(ecm_jammers, (list, tuple, set)):
        raw_jseq = ecm_jammers
    else:
        raw_jseq = ()
    for jid in raw_jseq:
        j_int = _coerce_optional_int(jid)
        if j_int is not None and j_int > 0 and j_int not in jammer_ids:
            jammer_ids.append(j_int)
    if jammer_ids:
        jammer_ids.sort()
        res["is_ecm_jammed"] = True
        res["ecm_jammer_ids"] = jammer_ids
    elif bool(ecm_jammers):
        res["is_ecm_jammed"] = True
    if any("lance" in fn for fn in fx_lower):
        res["lance_caster_lock"] = True
    return res


def _resolve_ball_name(slim, bid):
    raw_bname = getattr(slim, "name", None) or getattr(slim, "itemName", "")
    try:
        cfg_g = getattr(__builtin__, "cfg", None)
        if not raw_bname and cfg_g is not None and hasattr(cfg_g, "evelocations"):
            loc_o = cfg_g.evelocations.GetIfExists(int(bid))
            if loc_o is not None:
                raw_bname = getattr(loc_o, "name", None) or getattr(loc_o, "locationName", "")
        if int(getattr(slim, "groupID", 0) or 0) == 10 and cfg_g is not None and hasattr(cfg_g, "evelocations"):
            jumps_l = getattr(slim, "jumps", None)
            if jumps_l and len(jumps_l) > 0:
                dst_loc = getattr(jumps_l[0], "locationID", None) or getattr(jumps_l[0], "toCelestialID", None)
                if dst_loc:
                    dloc_o = cfg_g.evelocations.GetIfExists(int(dst_loc))
                    dname = (getattr(dloc_o, "name", None) or getattr(dloc_o, "locationName", "")) if dloc_o is not None else ""
                    if dname and _to_utf8(dname).lower() not in _to_utf8(raw_bname or "").lower():
                        raw_bname = "Stargate (%s)" % (_to_utf8(dname),)
    except Exception:
        pass
    return _to_utf8(raw_bname or "")


def _resolve_ball_surface_dist(bp, sid, bid, ball=None, now_sim=None, ego_ball=None):
    b = ball if ball is not None else (bp.GetBall(bid) if hasattr(bp, "GetBall") else None)
    if b is None:
        return 0.0
    if hasattr(bp, "GetSurfaceDist") and sid:
        try:
            sd = bp.GetSurfaceDist(int(sid), int(bid))
            if sd is not None:
                return max(0.0, float(sd))
        except Exception:
            pass
    try:
        if now_sim is not None and hasattr(b, "GetVectorAt"):
            b.GetVectorAt(now_sim)
    except Exception:
        pass
    sd2 = getattr(b, "surfaceDist", None)
    if sd2 is not None and float(sd2) >= 0.0:
        return float(sd2)
    eb = ego_ball if ego_ball is not None else (bp.GetBall(sid) if (sid and hasattr(bp, "GetBall")) else None)
    if eb is not None:
        dx = float(getattr(b, "x", 0.0) or 0.0) - float(getattr(eb, "x", 0.0) or 0.0)
        dy = float(getattr(b, "y", 0.0) or 0.0) - float(getattr(eb, "y", 0.0) or 0.0)
        dz = float(getattr(b, "z", 0.0) or 0.0) - float(getattr(eb, "z", 0.0) or 0.0)
        r_sum = float(getattr(b, "radius", 0.0) or 0.0) + float(getattr(eb, "radius", 0.0) or 0.0)
        return max(0.0, ((dx * dx + dy * dy + dz * dz) ** 0.5) - r_sum)
    return 0.0


_STARGATE_SEC_SUFFIX_RE = re.compile(r"\s+-?[01]\.\d$")
_STARGATE_PAREN_RE = re.compile(r"\(([^()]+)\)")


def _extract_stargate_dest(slim, bname):
    """Extract lowercase destination name(s) and destination solarSystemID string for a stargate."""
    dest_names = []
    dst_sys_id = ""
    bname_s = _to_utf8(bname or "").strip()
    m = _STARGATE_PAREN_RE.search(bname_s)
    if m:
        inner = m.group(1).strip().lower()
        if inner and inner not in dest_names:
            dest_names.append(inner)
    try:
        cfg_g = getattr(__builtin__, "cfg", None)
        jumps_l = getattr(slim, "jumps", None) if slim is not None else None
        if jumps_l and len(jumps_l) > 0:
            dst_loc = getattr(jumps_l[0], "locationID", None) or getattr(jumps_l[0], "toCelestialID", None)
            if dst_loc:
                dst_sys_id = str(int(dst_loc))
                if cfg_g is not None and hasattr(cfg_g, "evelocations"):
                    dloc_o = cfg_g.evelocations.GetIfExists(int(dst_loc))
                    dname = (getattr(dloc_o, "name", None) or getattr(dloc_o, "locationName", "")) if dloc_o is not None else ""
                    dname_lc = _to_utf8(dname or "").strip().lower()
                    if dname_lc and dname_lc not in dest_names:
                        dest_names.append(dname_lc)
    except Exception:
        pass
    return dest_names, dst_sys_id


def _match_stargate_target_tier(slim, gname, q_lc, raw_lc=""):
    """Rank a stargate candidate against query text without matching substrings of the literal 'Stargate' prefix."""
    gname_lc = _to_utf8(gname or "").strip().lower()
    q_lc = _to_utf8(q_lc or "").strip().lower()
    raw_lc = _to_utf8(raw_lc or "").strip().lower()
    if not q_lc:
        return None
    if gname_lc and (gname_lc == q_lc or (raw_lc and gname_lc == raw_lc)):
        return 0

    dest_names, dst_sys_id = _extract_stargate_dest(slim, gname_lc)
    q_cands = [q_lc]
    q_no_sec = _STARGATE_SEC_SUFFIX_RE.sub("", q_lc).strip()
    if q_no_sec and q_no_sec not in q_cands:
        q_cands.append(q_no_sec)
    exact_only_dest = q_lc.startswith("stargate (") and q_lc.endswith(")")
    if q_lc.startswith("stargate ("):
        inner_q = q_lc[len("stargate ("):].rstrip(")").strip()
        if inner_q and inner_q not in q_cands:
            q_cands.append(inner_q)
        # An explicit 'stargate (<dest>...)' query should match <dest>, not the generic prefix or wrong destinations.
        q_cands = [c for c in q_cands if not c.startswith("stargate (")]

    for idx, qc in enumerate(q_cands):
        if dst_sys_id and qc == dst_sys_id:
            return 0 if idx == 0 else 1
        if qc and any(d == qc for d in dest_names):
            return 0 if idx == 0 else 1
    if exact_only_dest:
        return None
    for qc in q_cands:
        if qc and any(d.startswith(qc) for d in dest_names):
            return 2
    for qc in q_cands:
        if qc and any(qc in d for d in dest_names):
            return 3
    if not dest_names and gname_lc and (q_lc in gname_lc or (raw_lc and raw_lc in gname_lc)):
        return 4
    if ("stargate" in q_lc or "gate" in q_lc) and not q_lc.startswith("stargate (") and gname_lc and q_lc in gname_lc:
        return 4
    return None


def _contains_bounded_phrase(haystack, needle):
    if not haystack or not needle:
        return False
    nlen = len(needle)
    start = 0
    while True:
        idx = haystack.find(needle, start)
        if idx < 0:
            return False
        before_ok = (idx == 0) or (not haystack[idx - 1].isalnum())
        end_idx = idx + nlen
        after_ok = (end_idx >= len(haystack)) or (not haystack[end_idx].isalnum())
        if before_ok and after_ok:
            return True
        start = idx + 1


def _resolve_space_command_item_id(bp, sid, sub, query_target):
    q_raw = _to_utf8(query_target or "").strip()
    slims = getattr(bp, "slimItems", {}) or {}
    if not q_raw:
        for bid, slim in list(slims.items()):
            if int(bid) == sid:
                continue
            bdist = _resolve_ball_surface_dist(bp, sid, bid)
            if sub == "warp_to" and bdist > 250000.0:
                return int(bid), None
            elif sub == "dock" and (int(getattr(slim, "categoryID", 0) or 0) in (3, 65) or int(getattr(slim, "groupID", 0) or 0) == 15):
                return int(bid), None
            elif sub not in ("warp_to", "dock", "jump_gate") and bdist < 200000.0:
                return int(bid), None
        return 0, None

    q_name = q_raw
    if "|" in q_raw:
        parts = [p.strip() for p in q_raw.split("|") if p.strip()]
        if len(parts) >= 2:
            q_name = parts[1]
    q_type_str = None
    if q_name.startswith("scrollentry_") and q_name[12:].isdigit():
        q_type_str = q_name[12:]
    elif q_name.isdigit():
        q_type_str = q_name
    q_lc = q_name.lower()
    raw_lc = q_raw.lower()

    best_key = None
    best_bid = 0
    for bid, slim in list(slims.items()):
        if int(bid) == sid:
            continue
        bname = _resolve_ball_name(slim, bid)
        bname_lc = bname.lower()
        btype = str(int(getattr(slim, "typeID", 0) or 0))
        bgroup = int(getattr(slim, "groupID", 0) or 0)
        bcat = int(getattr(slim, "categoryID", 0) or 0)
        tier = None
        is_weak_match = 0
        if bgroup == 10 or bname_lc.startswith("stargate ("):
            st_tier = _match_stargate_target_tier(slim, bname, q_lc, raw_lc)
            if st_tier is not None:
                tier = 0 if st_tier <= 1 else st_tier
                if st_tier >= 2:
                    is_weak_match = 1
            elif q_type_str and btype == q_type_str:
                tier = 1
        elif bname_lc and (bname_lc == q_lc or bname_lc == raw_lc):
            tier = 0
        elif q_type_str and btype == q_type_str:
            tier = 1
        elif bname_lc and q_lc in bname_lc:
            tier = 2
        elif bname_lc and _contains_bounded_phrase(raw_lc, bname_lc):
            if sub == "dock" and bcat not in (3, 65) and bgroup != 15:
                continue
            tier = 3
            is_weak_match = 1
        if tier is None:
            continue
        bdist = _resolve_ball_surface_dist(bp, sid, bid)
        if sub == "warp_to":
            suitability = 0 if bdist > 150000.0 else 1
        elif sub == "dock":
            suitability = 0 if (bcat in (3, 65) or bgroup == 15) else 1
        elif sub in ("lock_target", "approach", "orbit", "keep_at_range"):
            suitability = 0 if bdist < 200000.0 else 1
        else:
            suitability = 0
        # Keep reverse-substring celestial ancestors (bname_lc in raw_lc) and
        # non-exact stargate matches (st_tier >= 2) behind exact/forward/typeID
        # matches, while letting action suitability outrank tier between strong
        # matches (e.g., on-grid "Veldspar II-Grade" over 7.9 AU "Veldspar").
        cand_key = (is_weak_match, suitability, tier, bdist, int(bid))
        if best_key is None or cand_key < best_key:
            best_key = cand_key
            best_bid = int(bid)

    if best_bid:
        return best_bid, None
    return 0, "No ballpark object matched %s target %r" % (sub, q_raw)


_NEGATIVE_WARP_REJECTION_TOKENS = (
    "shipinwarp",
    "shipalreadyinwarp",
    "alreadyinwarp",
    "rejected",
    "gracefully reject",
    "expected error",
    "usererror",
    "while mid-warp",
    "while warping",
)


def _action_expects_in_warp_rejection(action):
    """Return True when the caller explicitly intends to probe a mid-warp rejection."""
    if not isinstance(action, dict):
        return False
    if action.get("expect_in_warp_rejection") or action.get("allow_in_warp_error"):
        return True
    exp = _to_utf8(action.get("expected_ui_and_state_change") or "").lower()
    return any(tok in exp for tok in _NEGATIVE_WARP_REJECTION_TOKENS)


def _is_ship_currently_warping(sm):
    sess = getattr(__builtin__, "session", None)
    if sess is not None and (getattr(sess, "stationid", None) or getattr(sess, "structureid", None)):
        _WARP_TELEMETRY["in_warp"] = False
        return False
    sid = int(getattr(sess, "shipid", 0) or 0) if sess is not None else 0
    if _WARP_TELEMETRY.get("in_warp"):
        return True
    if (getattr(H, "_WARP_SIGNAL_STATE", None) or {}).get("in_warp"):
        return True
    try:
        smp = _sample_ego_warp_state(sm)
        if smp.get("mode") == 3 or smp.get("has_warp_dest_cache") or ("effects.Warping" in (smp.get("fx_activations") or ())):
            return True
    except Exception:
        pass
    if sid and sm is not None:
        try:
            mich = getattr(sm, "services", {}).get("michelle")
            bp = mich.GetBallpark() if (mich is not None and hasattr(mich, "GetBallpark")) else None
            ball = bp.GetBall(sid) if (bp is not None and hasattr(bp, "GetBall")) else None
            if ball is not None and int(getattr(ball, "mode", 0) or 0) == 3:
                return True
        except Exception:
            pass
    return False


def _wait_active_warp_before_command(sm, allow_time_control=True, timeout_sec=None, cancel_check=None):
    """Wait for an in-progress warp to complete before issuing follow-up navigation commands."""
    if callable(cancel_check) and cancel_check():
        return False
    if not _is_ship_currently_warping(sm):
        return False
    eff_timeout = (
        float(timeout_sec)
        if timeout_sec is not None
        else (8.0 if allow_time_control else 18.0)
    )
    if allow_time_control and hasattr(H, "_advance_clock"):
        try:
            H._advance_clock(sm, None, 2, raise_on_error=False)
        except Exception:
            pass
    if callable(cancel_check) and cancel_check():
        return False
    try:
        try:
            H._wait_warp_fx_settled(
                sm,
                timeout_sec=eff_timeout,
                allow_time_control=bool(allow_time_control),
                post_settle_sec=1.5,
                cancel_check=cancel_check,
            )
        except TypeError:
            H._wait_warp_fx_settled(
                sm,
                timeout_sec=eff_timeout,
                allow_time_control=bool(allow_time_control),
            )
    except Exception:
        pass
    if callable(cancel_check) and cancel_check():
        return False
    try:
        smp = _sample_ego_warp_state(sm)
        if (
            smp.get("mode") != 3
            and not smp.get("has_warp_dest_cache")
            and "effects.Warping" not in (smp.get("fx_activations") or ())
        ):
            _WARP_TELEMETRY["in_warp"] = False
            if isinstance(getattr(H, "_WARP_SIGNAL_STATE", None), dict):
                H._WARP_SIGNAL_STATE["in_warp"] = False
    except Exception:
        pass
    return True


def _extract_inv_container_payload(iv):
    """Extract cached inventory items via own dict/slots first (`cachedItems`/`listed`), falling back to `.items`."""
    _missing = object()
    own_d = _safe_own_dict(iv)
    if own_d is not None:
        has_v24_fields = ("cachedItems" in own_d) or ("listed" in own_d)
        cached_attr = own_d.get("cachedItems")
        listed_val = own_d.get("listed")
    else:
        cached_attr = _safe_own_slot_attr(iv, "cachedItems", _missing)
        listed_val = _safe_own_slot_attr(iv, "listed", _missing)
        has_v24_fields = (cached_attr is not _missing) or (listed_val is not _missing)
        if cached_attr is _missing:
            cached_attr = None
        if listed_val is _missing:
            listed_val = None
    if has_v24_fields:
        if not isinstance(cached_attr, dict):
            return False, [], None
        if isinstance(listed_val, (set, frozenset, list, tuple)):
            listed_flags = set(listed_val)
            if not listed_flags and not cached_attr:
                return False, [], None
        elif listed_val is True:
            listed_flags = None
        else:
            if not cached_attr:
                return False, [], None
            listed_flags = set()
        return True, list(cached_attr.values()), listed_flags
    items_attr = (
        own_d.get("items")
        if (own_d is not None and "items" in own_d)
        else _safe_own_slot_attr(iv, "items")
    )
    if items_attr is None:
        items_attr = getattr(iv, "items", None)
    if isinstance(items_attr, (dict, list, tuple, set)):
        vals = list(items_attr.values()) if isinstance(items_attr, dict) else list(items_attr)
        return True, vals, None
    return False, [], None


def _coerce_finite_float(val):
    if val is None or isinstance(val, bool):
        return None
    try:
        num = float(val)
    except Exception:
        return None
    if math.isnan(num) or math.isinf(num):
        return None
    return num


def _read_godma_attr(obj, state_mgr, dogma_loc, item_id, attr_name, attr_id=None):
    """Safely read a dogma attribute from a godma item, stateManager, or clientDogmaLocation."""
    if attr_name:
        if obj is not None:
            try:
                val = _coerce_finite_float(getattr(obj, attr_name, None))
            except Exception:
                val = None
            if val is not None:
                return val
        if state_mgr is not None and item_id is not None and hasattr(state_mgr, "GetAttribute"):
            try:
                val = _coerce_finite_float(state_mgr.GetAttribute(item_id, attr_name))
                if val is not None:
                    return val
            except Exception:
                pass
    if dogma_loc is not None and item_id is not None and attr_id is not None:
        for meth_n in ("GetAccurateAttributeValue", "GetAttributeValue"):
            fn = getattr(dogma_loc, meth_n, None)
            if callable(fn):
                try:
                    val = _coerce_finite_float(fn(item_id, attr_id))
                    if val is not None:
                        return val
                except Exception:
                    pass
    return None


_REQUIRED_SKILL_ATTR_PAIRS = (
    ("requiredSkill1", 182, "requiredSkill1Level", 277),
    ("requiredSkill2", 183, "requiredSkill2Level", 278),
    ("requiredSkill3", 184, "requiredSkill3Level", 279),
    ("requiredSkill4", 1285, "requiredSkill4Level", 1286),
    ("requiredSkill5", 1289, "requiredSkill5Level", 1287),
    ("requiredSkill6", 1290, "requiredSkill6Level", 1288),
)


def _coerce_godma_int(val):
    num = _coerce_finite_float(val)
    if num is None:
        return None
    return int(round(num))


def _read_required_skills_for_source(obj, state_mgr, dogma_loc, item_id, type_id=None):
    """Extract {str(skill_type_id): int(level)} locally from godma item or cached type object."""
    src_obj = obj
    if src_obj is None and type_id is not None and state_mgr is not None and hasattr(state_mgr, "GetType"):
        sup_tid = _push_hygiene_flight_suppress()
        try:
            src_obj = state_mgr.GetType(int(type_id))
        except Exception:
            src_obj = None
        finally:
            _pop_hygiene_flight_suppress(sup_tid)
    if src_obj is None and dogma_loc is None:
        return {}
    reqs = {}
    for sk_name, sk_id, lv_name, lv_id in _REQUIRED_SKILL_ATTR_PAIRS:
        raw_sid = _read_godma_attr(src_obj, state_mgr, dogma_loc, item_id, sk_name, sk_id)
        sid_int = _coerce_godma_int(raw_sid)
        if sid_int is None or sid_int <= 0:
            continue
        raw_lvl = _read_godma_attr(src_obj, state_mgr, dogma_loc, item_id, lv_name, lv_id)
        lvl_int = _coerce_godma_int(raw_lvl)
        if lvl_int is not None and (lvl_int < 1 or lvl_int > 5):
            continue
        reqs[str(sid_int)] = lvl_int if lvl_int is not None else 1
    return reqs


def _get_static_bound_method(obj, attr_name):
    """Resolve a callable method from own dict or concrete class MRO without triggering __getattr__."""
    if obj is None:
        return None
    own_d = _safe_own_dict(obj)
    if own_d is not None and attr_name in own_d:
        cand = own_d[attr_name]
        return cand if callable(cand) else None

    if _PY2_INSTANCE_TYPE is not None and type(obj) is _PY2_INSTANCE_TYPE:
        owner_cls = getattr(obj, "__class__", None)
    else:
        try:
            owner_cls = object.__getattribute__(obj, "__class__")
        except Exception:
            owner_cls = type(obj)
    if owner_cls is None:
        return None

    mro = getattr(owner_cls, "__mro__", None)
    if mro is None:
        seen_cls = set()
        queue = [owner_cls]
        mro = []
        while queue:
            cur = queue.pop(0)
            if cur is None or cur in seen_cls:
                continue
            seen_cls.add(cur)
            mro.append(cur)
            for base in getattr(cur, "__bases__", ()) or ():
                if base not in seen_cls:
                    queue.append(base)

    for cls_item in mro:
        try:
            cls_dict = object.__getattribute__(cls_item, "__dict__")
        except Exception:
            cls_dict = getattr(cls_item, "__dict__", None)
        if cls_dict is not None and attr_name in cls_dict:
            raw_member = cls_dict[attr_name]
            try:
                getter = object.__getattribute__(raw_member, "__get__")
            except Exception:
                getter = getattr(raw_member, "__get__", None)
            if callable(getter):
                try:
                    bound = getter(obj, owner_cls)
                    return bound if callable(bound) else None
                except Exception:
                    return None
            return raw_member if callable(raw_member) else None
    return None


def _collect_ship_dogma_state(sm, sess_dict, has_world_session):
    """Collect active ship capacitor, targeting range, and fitted module/charge telemetry (Py2.7 compatible)."""
    ship_id = None
    try:
        raw_sid = sess_dict.get("shipid") if isinstance(sess_dict, dict) else None
        if raw_sid is not None and not isinstance(raw_sid, bool):
            ship_id = int(raw_sid)
    except Exception:
        ship_id = None

    ship_state = {
        "ship_id": ship_id,
        "ship_type_id": None,
        "capacitor_gj": None,
        "max_capacitor_gj": None,
        "capacitor_pct": None,
        "max_target_range_m": None,
        "cpu_output": None,
        "cpu_load": None,
        "power_output": None,
        "power_load": None,
        "warp_scramble_status": None,
        "modules": [],
    }
    if not has_world_session or not ship_id or sm is None:
        return ship_state

    services = getattr(sm, "services", None) or {}
    godma = services.get("godma")
    state_mgr = getattr(godma, "stateManager", None) if godma is not None else None
    inv_items = getattr(state_mgr, "invItems", None) if state_mgr is not None else None

    dogma_loc = None
    cdi = services.get("clientDogmaIM")
    if cdi is not None and hasattr(cdi, "GetDogmaLocation"):
        try:
            dogma_loc = cdi.GetDogmaLocation()
        except Exception:
            dogma_loc = None

    ship_item = inv_items.get(ship_id) if isinstance(inv_items, dict) else None
    ship_type_id = _coerce_optional_int(getattr(ship_item, "typeID", None)) if ship_item is not None else None
    if (ship_type_id is None or ship_type_id <= 0) and dogma_loc is not None:
        try:
            d_items = getattr(dogma_loc, "dogmaItems", None)
            d_ship = d_items.get(ship_id) if isinstance(d_items, dict) else None
            if d_ship is None and hasattr(dogma_loc, "GetDogmaItem"):
                d_ship = dogma_loc.GetDogmaItem(ship_id)
            if d_ship is not None:
                ship_type_id = _coerce_optional_int(getattr(d_ship, "typeID", None))
                if ship_item is None:
                    ship_item = d_ship
        except Exception:
            pass
    if (ship_type_id is None or ship_type_id <= 0) and sm is not None:
        try:
            _mic_s = getattr(sm, "services", {}).get("michelle")
            _bp_s = _mic_s.GetBallpark() if (_mic_s is not None and hasattr(_mic_s, "GetBallpark")) else None
            _sb = _bp_s.GetBall(ship_id) if (_bp_s is not None and hasattr(_bp_s, "GetBall")) else None
            if _sb is not None:
                ship_type_id = _coerce_optional_int(getattr(_sb, "typeID", None))
            if ship_type_id is None or ship_type_id <= 0:
                _bp_slims = getattr(_bp_s, "slimItems", None) if _bp_s is not None else None
                _slim_s = _bp_slims.get(ship_id) if hasattr(_bp_slims, "get") else None
                if _slim_s is not None:
                    ship_type_id = _coerce_optional_int(getattr(_slim_s, "typeID", None))
                    if ship_item is None:
                        ship_item = _slim_s
        except Exception:
            pass
    if ship_type_id is not None and ship_type_id > 0:
        ship_state["ship_type_id"] = ship_type_id
    ship_group_id = _coerce_optional_int(getattr(ship_item, "groupID", None)) if ship_item is not None else None
    if (ship_group_id is None or ship_group_id <= 0) and ship_type_id is not None:
        try:
            import evetypes as _ship_evetypes
            if hasattr(_ship_evetypes, "GetGroupID"):
                ship_group_id = _coerce_optional_int(_ship_evetypes.GetGroupID(int(ship_type_id)))
        except Exception:
            ship_group_id = None
    if ship_group_id is not None and ship_group_id > 0:
        ship_state["ship_group_id"] = ship_group_id

    char_id = _coerce_optional_int(sess_dict.get("charid")) if isinstance(sess_dict, dict) else None
    char_item = inv_items.get(char_id) if (isinstance(inv_items, dict) and char_id) else None

    cap_gj = _read_godma_attr(ship_item, state_mgr, dogma_loc, ship_id, "charge", 18)
    max_cap_gj = _read_godma_attr(ship_item, state_mgr, dogma_loc, ship_id, "capacitorCapacity", 482)
    max_tgt_range = _read_godma_attr(ship_item, state_mgr, dogma_loc, ship_id, "maxTargetRange", 76)
    cpu_out = _read_godma_attr(ship_item, state_mgr, dogma_loc, ship_id, "cpuOutput", 48)
    cpu_load = _read_godma_attr(ship_item, state_mgr, dogma_loc, ship_id, "cpuLoad", 49)
    pg_out = _read_godma_attr(ship_item, state_mgr, dogma_loc, ship_id, "powerOutput", 11)
    pg_load = _read_godma_attr(ship_item, state_mgr, dogma_loc, ship_id, "powerLoad", 15)
    warp_scram = _read_godma_attr(ship_item, state_mgr, dogma_loc, ship_id, "warpScrambleStatus", 104)

    ship_max_locked = _read_godma_attr(ship_item, state_mgr, dogma_loc, ship_id, "maxLockedTargets", 192)
    char_max_locked = _read_godma_attr(char_item, state_mgr, dogma_loc, char_id, "maxLockedTargets", 192) if char_id else None
    locked_caps = [v for v in (ship_max_locked, char_max_locked) if v is not None and v >= 0.0]
    if locked_caps:
        ship_state["max_locked_targets"] = int(min(locked_caps))
    max_act_drones = _read_godma_attr(char_item, state_mgr, dogma_loc, char_id, "maxActiveDrones", 352) if char_id else None
    if max_act_drones is not None and max_act_drones >= 0.0:
        ship_state["max_active_drones"] = int(max_act_drones)
    drone_cap_m3 = _read_godma_attr(ship_item, state_mgr, dogma_loc, ship_id, "droneCapacity", 283)
    if drone_cap_m3 is not None and drone_cap_m3 >= 0.0:
        ship_state["drone_capacity_m3"] = round(drone_cap_m3, 3)
    drone_bw_mb = _read_godma_attr(ship_item, state_mgr, dogma_loc, ship_id, "droneBandwidth", 1271)
    if drone_bw_mb is not None and drone_bw_mb >= 0.0:
        ship_state["drone_bandwidth_mb"] = round(drone_bw_mb, 3)
    drone_bw_used = _read_godma_attr(ship_item, state_mgr, dogma_loc, ship_id, "droneBandwidthUsed", 1272)
    if drone_bw_used is not None and drone_bw_used >= 0.0:
        ship_state["drone_bandwidth_used_mb"] = round(drone_bw_used, 3)
    for sk_key, g_name, g_id in (
        ("hi_slots", "hiSlots", 14),
        ("med_slots", "medSlots", 13),
        ("low_slots", "lowSlots", 12),
        ("rig_slots", "rigSlots", 1137),
        ("subsystem_slots", "maxSubSystems", 1367),
        ("turret_slots_left", "turretSlotsLeft", 102),
        ("launcher_slots_left", "launcherSlotsLeft", 101),
    ):
        s_val = _read_godma_attr(ship_item, state_mgr, dogma_loc, ship_id, g_name, g_id)
        if s_val is not None and s_val >= 0.0:
            ship_state[sk_key] = int(s_val)
    upg_cap = _read_godma_attr(ship_item, state_mgr, dogma_loc, ship_id, "upgradeCapacity", 1132)
    if upg_cap is not None and upg_cap >= 0.0:
        ship_state["upgrade_capacity"] = round(upg_cap, 3)
    upg_load = _read_godma_attr(ship_item, state_mgr, dogma_loc, ship_id, "upgradeLoad", 1152)
    if upg_load is not None and upg_load >= 0.0:
        ship_state["upgrade_load"] = round(upg_load, 3)
    st_obj = None
    if ship_type_id is not None and state_mgr is not None and hasattr(state_mgr, "GetType"):
        sup_jtype = _push_hygiene_flight_suppress()
        try:
            st_obj = state_mgr.GetType(int(ship_type_id))
        except Exception:
            st_obj = None
        finally:
            _pop_hygiene_flight_suppress(sup_jtype)
    fuel_bay_cap = _read_godma_attr(ship_item, state_mgr, dogma_loc, ship_id, "specialFuelBayCapacity", 1549)
    if fuel_bay_cap is not None and fuel_bay_cap >= 0.0:
        ship_state["special_fuel_bay_capacity_m3"] = round(fuel_bay_cap, 3)
    elif st_obj is not None:
        static_fb_cap = _read_godma_attr(st_obj, state_mgr, None, None, "specialFuelBayCapacity", 1549)
        if static_fb_cap is not None and static_fb_cap >= 0.0:
            ship_state["special_fuel_bay_capacity_m3"] = round(static_fb_cap, 3)
    can_jump_v = _read_godma_attr(ship_item, state_mgr, dogma_loc, ship_id, "canJump", 861)
    if can_jump_v is not None:
        ship_state["can_jump"] = bool(can_jump_v > 0.0)
    j_fuel_tid = _coerce_godma_int(_read_godma_attr(ship_item, state_mgr, dogma_loc, ship_id, "jumpDriveConsumptionType", 866))
    if j_fuel_tid is not None and j_fuel_tid > 0:
        ship_state["jump_fuel_type_id"] = j_fuel_tid
    j_fuel_amt = _read_godma_attr(ship_item, state_mgr, dogma_loc, ship_id, "jumpDriveConsumptionAmount", 868)
    if j_fuel_amt is not None and j_fuel_amt > 0.0:
        ship_state["jump_fuel_per_ly"] = round(j_fuel_amt, 3)
    if st_obj is not None:
        j_range = _read_godma_attr(st_obj, state_mgr, None, None, "jumpDriveRange", 867)
        if j_range is not None and j_range > 0.0:
            ship_state["jump_drive_range_ly"] = round(j_range, 4)
        j_base = _read_godma_attr(st_obj, state_mgr, None, None, "jumpDriveConsumptionAmount", 868)
        if j_base is not None and j_base > 0.0:
            ship_state["jump_fuel_per_ly_base"] = round(j_base, 3)

    cap_pct = None
    if cap_gj is not None and max_cap_gj is not None and max_cap_gj > 0.0:
        cap_pct = round(max(0.0, min(100.0, (cap_gj / max_cap_gj) * 100.0)), 2)
    else:
        try:
            uc = _get_uicore()
            layer_obj = getattr(uc, "layer", None) if uc is not None else None
            shipui = getattr(layer_obj, "shipui", None) if layer_obj is not None else None
            cap_cont = getattr(shipui, "capacitorContainer", None) if shipui is not None else None
            ratio = _coerce_finite_float(getattr(cap_cont, "lastSetCapacitor", None)) if cap_cont is not None else None
            if ratio is not None and 0.0 <= ratio <= 1.0:
                cap_pct = round(ratio * 100.0, 2)
                if cap_gj is None and max_cap_gj is not None and max_cap_gj > 0.0:
                    cap_gj = max_cap_gj * ratio
        except Exception:
            pass

    if cap_gj is not None:
        ship_state["capacitor_gj"] = round(max(0.0, cap_gj), 3)
    if max_cap_gj is not None and max_cap_gj > 0.0:
        ship_state["max_capacitor_gj"] = round(max_cap_gj, 3)
    if cap_pct is not None:
        ship_state["capacitor_pct"] = cap_pct
    if max_tgt_range is not None and max_tgt_range >= 0.0:
        ship_state["max_target_range_m"] = round(max_tgt_range, 1)
    if cpu_out is not None and cpu_out >= 0.0:
        ship_state["cpu_output"] = round(cpu_out, 3)
    if cpu_load is not None and cpu_load >= 0.0:
        ship_state["cpu_load"] = round(cpu_load, 3)
    if pg_out is not None and pg_out >= 0.0:
        ship_state["power_output"] = round(pg_out, 3)
    if pg_load is not None and pg_load >= 0.0:
        ship_state["power_load"] = round(pg_load, 3)
    if warp_scram is not None:
        ship_state["warp_scramble_status"] = round(warp_scram, 3)

    hud_buttons_by_id = {}
    hud_slot_by_id = {}
    try:
        uc = _get_uicore()
        layers = getattr(uc, "layer", None) if uc is not None else None
        if layers is not None:
            for slot_idx in range(1, 9):
                for prefix in ("inFlightHighSlot", "inFlightMediumSlot", "inFlightLowSlot"):
                    s_key = "%s%d" % (prefix, slot_idx)
                    slot_w = _find_widget(s_key, layers)
                    if slot_w is None:
                        continue
                    for ch in list(getattr(slot_w, "children", []) or []):
                        minfo = getattr(ch, "moduleinfo", None)
                        mid = _coerce_optional_int(getattr(minfo, "itemID", None)) if minfo is not None else None
                        if mid is not None:
                            hud_buttons_by_id[mid] = ch
                            hud_slot_by_id[mid] = s_key
    except Exception:
        pass

    mod_records_by_id = {}
    slot_charges_by_flag = {}
    if isinstance(inv_items, dict):
        for raw_id, item in list(inv_items.items()):
            try:
                iid = _coerce_optional_int(getattr(item, "itemID", raw_id))
                if iid is None or iid == ship_id:
                    continue
                loc_id = _coerce_optional_int(getattr(item, "locationID", None))
                flag_id = _coerce_optional_int(getattr(item, "flagID", None))
                if flag_id is None:
                    flag_id = _coerce_optional_int(getattr(item, "flag", None))
                if loc_id == ship_id and (flag_id is None or (11 <= flag_id <= 34) or (92 <= flag_id <= 99) or (125 <= flag_id <= 132)):
                    # Index singleton charges (categoryID == 8) stored in module slots before skipping (#1539 T3).
                    cat_id = _coerce_optional_int(getattr(item, "categoryID", None))
                    if cat_id is None:
                        item_tid = _coerce_optional_int(getattr(item, "typeID", None))
                        if item_tid is not None:
                            try:
                                import evetypes as _mod_evetypes
                                if hasattr(_mod_evetypes, "GetCategoryID"):
                                    cat_id = _coerce_optional_int(_mod_evetypes.GetCategoryID(int(item_tid)))
                            except Exception:
                                cat_id = None
                    if cat_id == 8:
                        if flag_id is not None and flag_id not in slot_charges_by_flag:
                            slot_charges_by_flag[flag_id] = item
                        continue
                    mod_records_by_id[iid] = item
            except Exception:
                continue

    for mid, btn in list(hud_buttons_by_id.items()):
        if mid not in mod_records_by_id:
            minfo = getattr(btn, "moduleinfo", None)
            if minfo is not None:
                mod_records_by_id[mid] = minfo

    modules_out = []
    for iid in sorted(mod_records_by_id.keys()):
        mod = mod_records_by_id[iid]
        btn = hud_buttons_by_id.get(iid)
        type_id = _coerce_optional_int(getattr(mod, "typeID", None))
        flag_id = _coerce_optional_int(getattr(mod, "flagID", None))
        if flag_id is None:
            flag_id = _coerce_optional_int(getattr(mod, "flag", None))

        online_val = None
        ctrl = getattr(btn, "controller", None) if btn is not None else None
        if btn is not None:
            try:
                online_val = getattr(btn, "online", None)
            except Exception:
                online_val = None
        if online_val is None and ctrl is not None and hasattr(ctrl, "IsOnline"):
            try:
                online_val = bool(ctrl.IsOnline())
            except Exception:
                online_val = None
        if online_val is None:
            try:
                online_val = getattr(mod, "isOnline", None)
            except Exception:
                online_val = None
        if online_val is None and hasattr(mod, "IsOnline"):
            try:
                online_val = mod.IsOnline()
            except Exception:
                online_val = None
        if online_val is None and dogma_loc is not None and hasattr(dogma_loc, "IsOnline"):
            try:
                online_val = bool(dogma_loc.IsOnline(iid))
            except Exception:
                online_val = None
        active_effects = None
        try:
            active_effects = getattr(mod, "activeEffects", None)
        except Exception:
            active_effects = None
        if online_val is None and isinstance(active_effects, dict):
            online_val = bool(16 in active_effects or "online" in active_effects)

        is_active_val = None
        for act_src in (ctrl, btn, mod):
            if act_src is None or is_active_val is not None:
                continue
            fn_act = getattr(act_src, "IsActive", None)
            if callable(fn_act):
                try:
                    is_active_val = bool(fn_act())
                except Exception:
                    is_active_val = None
        if is_active_val is None and btn is not None:
            try:
                if getattr(btn, "ramp_active", None) is not None:
                    is_active_val = bool(getattr(btn, "ramp_active", False))
            except Exception:
                pass
        _now_react = None
        try:
            import blue as _react_blue
            _now_react = int(_react_blue.os.GetSimTime())
        except Exception:
            _now_react = None
        if is_active_val is None and isinstance(active_effects, dict):
            _passive_fx = set([11, 12, 13, 16, 40, 42, "online", "lopower", "hipower", "medpower", "launcherfitted", "turretfitted"])
            non_online_active = False
            for ek, ev in list(active_effects.items()):
                try:
                    ek_norm = str(ek).strip().lower()
                except Exception:
                    ek_norm = None
                if ek in _passive_fx or ek_norm in _passive_fx:
                    continue
                try:
                    if isinstance(ev, bool):
                        if ev is True:
                            non_online_active = True
                            break
                    elif isinstance(ev, (list, tuple)):
                        if not ev:
                            continue
                        if len(ev) >= 7:
                            ev_eid = ev[6]
                            try:
                                ev_eid_norm = str(ev_eid).strip().lower()
                            except Exception:
                                ev_eid_norm = None
                            if ev_eid in _passive_fx or ev_eid_norm in _passive_fx:
                                continue
                        if len(ev) >= 9 and _now_react is not None:
                            try:
                                start_ft = int(ev[7])
                                dur_ms = float(ev[8] or 0.0)
                                rep_v = ev[9] if len(ev) >= 10 else 1
                                if (not rep_v) and start_ft >= 1e15 and dur_ms > 0.0 and (start_ft + int(dur_ms * 10000.0)) <= _now_react:
                                    continue
                            except Exception:
                                pass
                        non_online_active = True
                        break
                    elif isinstance(ev, dict):
                        if ev.get("isActive") is True or ev.get("active") is True:
                            non_online_active = True
                            break
                    else:
                        if getattr(ev, "isActive", None) is True or getattr(ev, "active", None) is True:
                            non_online_active = True
                            break
                except Exception:
                    continue
            is_active_val = bool(non_online_active)
        if online_val is False and is_active_val is None:
            is_active_val = False

        is_reloading_val = None
        for rel_src in (ctrl, btn, mod):
            if rel_src is None or is_reloading_val is not None:
                continue
            for rel_meth in ("IsModuleReloading", "IsReloading"):
                fn_rel = getattr(rel_src, rel_meth, None)
                if callable(fn_rel):
                    try:
                        is_reloading_val = bool(fn_rel())
                        break
                    except Exception:
                        is_reloading_val = None
        if is_reloading_val is None and dogma_loc is not None and hasattr(dogma_loc, "IsModuleReloading"):
            try:
                is_reloading_val = bool(dogma_loc.IsModuleReloading(iid))
            except Exception:
                is_reloading_val = None
        if is_reloading_val is None:
            for rel_src, rel_attr in ((btn, "reloading"), (mod, "isReloading")):
                if rel_src is not None:
                    try:
                        rv = getattr(rel_src, rel_attr, None)
                        if rv is not None:
                            is_reloading_val = bool(rv)
                            break
                    except Exception:
                        pass

        in_react_val = None
        for r_src in (btn, ctrl, mod):
            if r_src is None or in_react_val is not None:
                continue
            try:
                rv = getattr(r_src, "inReactivationDelay", None)
                if isinstance(rv, bool):
                    in_react_val = rv
                    break
                rt = getattr(r_src, "reactivationTimer", None)
                if rt is None:
                    rt = getattr(r_src, "reactivation_timer", None)
                if rt is not None:
                    if isinstance(rt, _PY_INT_TYPES + (float,)) and not isinstance(rt, bool):
                        if rt >= 1e15:
                            if _now_react is not None:
                                in_react_val = bool(int(rt) > _now_react)
                        elif rt <= 0:
                            in_react_val = False
                        break
                    elif isinstance(rt, (tuple, list)) and len(rt) >= 2 and _now_react is not None:
                        try:
                            end_ft = int(rt[0]) + int(float(rt[1]) * 10000.0)
                            in_react_val = bool(end_ft > _now_react)
                            break
                        except Exception:
                            pass
            except Exception:
                pass

        subloc = None
        if state_mgr is not None and flag_id is not None and hasattr(state_mgr, "GetSublocation"):
            try:
                subloc = state_mgr.GetSublocation(ship_id, flag_id)
            except Exception:
                subloc = None
        charge_obj = (
            subloc
            or (slot_charges_by_flag.get(flag_id) if flag_id is not None else None)
            or getattr(mod, "charge", None)
            or (getattr(btn, "charge", None) if btn is not None else None)
        )
        charge_item_key = getattr(charge_obj, "itemID", None) if charge_obj is not None else None
        charge_item_id = _coerce_optional_int(charge_item_key)
        charge_type_id = _coerce_optional_int(getattr(charge_obj, "typeID", None)) if charge_obj is not None else None
        charge_qty = 0
        if charge_obj is not None:
            # Read stacksize before quantity; singleton charges (crystals/scripts) encode quantity=-1, stacksize=1.
            raw_cq = getattr(charge_obj, "stacksize", None)
            if raw_cq is not None:
                cq_int = _coerce_optional_int(raw_cq)
                charge_qty = max(0, cq_int) if cq_int is not None else 1
            else:
                raw_q = getattr(charge_obj, "quantity", None)
                cq_int = _coerce_optional_int(raw_q)
                if cq_int is not None:
                    charge_qty = 1 if cq_int < 0 else cq_int
                else:
                    charge_qty = 1

        cap_need = _read_godma_attr(mod, state_mgr, dogma_loc, iid, "capacitorNeed", 6)
        mod_cpu = _read_godma_attr(mod, state_mgr, dogma_loc, iid, "cpu", 50)
        mod_power = _read_godma_attr(mod, state_mgr, dogma_loc, iid, "power", 30)
        opt_range = _read_godma_attr(mod, state_mgr, dogma_loc, iid, "maxRange", 54)
        falloff_eff = _read_godma_attr(mod, state_mgr, dogma_loc, iid, "falloffEffectiveness", 2044)
        falloff_base = _read_godma_attr(mod, state_mgr, dogma_loc, iid, "falloff", 158)
        falloff_m = falloff_eff if (falloff_eff is not None and falloff_eff > 0.0) else falloff_base
        charge_cap = _read_godma_attr(mod, state_mgr, dogma_loc, iid, "capacity", 38)
        charge_grp1 = _read_godma_attr(mod, state_mgr, dogma_loc, iid, "chargeGroup1", 604)
        if (charge_cap is None or charge_cap <= 0.0) and type_id is not None:
            try:
                import evetypes as _evetypes
                if hasattr(_evetypes, "GetCapacity"):
                    et_cap = _coerce_finite_float(_evetypes.GetCapacity(int(type_id)))
                    if et_cap is not None and et_cap > 0.0:
                        charge_cap = et_cap
            except Exception:
                pass
        if (charge_obj is not None) or (charge_cap is not None and charge_cap > 0.0) or (charge_grp1 is not None and charge_grp1 > 0.0):
            takes_charge = True
        elif (charge_cap is not None and charge_cap == 0.0) and (charge_grp1 is None or charge_grp1 <= 0.0):
            takes_charge = False
        else:
            takes_charge = None
        max_range_m = None
        if opt_range is not None and opt_range > 0.0:
            max_range_m = round(opt_range + (3.0 * max(0.0, falloff_m or 0.0)), 1)
        elif charge_obj is not None or charge_type_id is not None:
            # Missile flight range is maxVelocity (attr 37) * explosionDelay (attr 281, ms) / 1000.0.
            c_type_obj = None
            if charge_type_id is not None and state_mgr is not None and hasattr(state_mgr, "GetType"):
                try:
                    c_type_obj = state_mgr.GetType(int(charge_type_id))
                except Exception:
                    c_type_obj = None
            m_vel = _read_godma_attr(charge_obj, state_mgr, dogma_loc, charge_item_key, "maxVelocity", 37)
            if (m_vel is None or m_vel <= 0.0) and c_type_obj is not None:
                m_vel = _coerce_finite_float(getattr(c_type_obj, "maxVelocity", None))
            m_delay = _read_godma_attr(charge_obj, state_mgr, dogma_loc, charge_item_key, "explosionDelay", 281)
            if (m_delay is None or m_delay <= 0.0) and c_type_obj is not None:
                m_delay = _coerce_finite_float(getattr(c_type_obj, "explosionDelay", None))
            if m_vel is not None and m_vel > 0.0 and m_delay is not None and m_delay > 0.0:
                max_range_m = round(m_vel * (m_delay / 1000.0), 1)

        mod_name = _module_button_display_name(btn) if btn is not None else _safe_str(getattr(mod, "typeName", "") or "", 128)
        if (not mod_name) and type_id is not None:
            try:
                import evetypes as _evetypes
                if hasattr(_evetypes, "GetName"):
                    mod_name = _safe_str(_evetypes.GetName(int(type_id)) or "", 128)
            except Exception:
                pass
        mod_group_id = _coerce_optional_int(getattr(mod, "groupID", None))
        if (mod_group_id is None or mod_group_id <= 0) and type_id is not None:
            try:
                import evetypes as _evetypes
                if hasattr(_evetypes, "GetGroupID"):
                    mod_group_id = _coerce_optional_int(_evetypes.GetGroupID(int(type_id)))
            except Exception:
                mod_group_id = None
        max_grp_fit = _read_godma_attr(mod, state_mgr, dogma_loc, iid, "maxGroupFitted", 1544)
        if max_grp_fit is None:
            max_grp_fit = _read_godma_attr(mod, state_mgr, dogma_loc, iid, "maxGroupFitted", 1548)
        max_type_fit = _read_godma_attr(mod, state_mgr, dogma_loc, iid, "maxTypeFitted", 2431)
        mod_charge_size = _read_godma_attr(mod, state_mgr, dogma_loc, iid, "chargeSize", 128)
        charge_group_ids = []
        for cg_idx, cg_attr_id in ((1, 604), (2, 605), (3, 606), (4, 609), (5, 610)):
            cg_v = charge_grp1 if cg_idx == 1 else _read_godma_attr(mod, state_mgr, dogma_loc, iid, "chargeGroup%d" % cg_idx, cg_attr_id)
            cg_i = _coerce_godma_int(cg_v)
            if cg_i is not None and cg_i > 0 and cg_i not in charge_group_ids:
                charge_group_ids.append(cg_i)
        mod_req_skills = _read_required_skills_for_source(mod, state_mgr, dogma_loc, iid, type_id=type_id)
        disallow_dock_val = _read_godma_attr(mod, state_mgr, dogma_loc, iid, "disallowDocking", 2354)
        siege_warp_val = _read_godma_attr(mod, state_mgr, dogma_loc, iid, "siegeModeWarpStatus", 852)
        fuel_tid_v = _coerce_godma_int(_read_godma_attr(mod, state_mgr, dogma_loc, iid, "consumptionType", 713))
        fuel_qty_v = _coerce_godma_int(_read_godma_attr(mod, state_mgr, dogma_loc, iid, "consumptionQuantity", 714))
        if fuel_tid_v is None and type_id in (34593, 34595):
            fuel_tid_v = 16275
            if fuel_qty_v is None:
                fuel_qty_v = 1
        mod_entry = {
            "item_id": iid,
            "type_id": type_id,
            "name": mod_name,
            "flag_id": flag_id,
            "slot_name": hud_slot_by_id.get(iid),
            "online": bool(online_val) if online_val is not None else None,
            "takes_charge": takes_charge,
            "has_charge": bool(charge_qty > 0),
            "charge_item_id": charge_item_id,
            "charge_type_id": charge_type_id,
            "charge_quantity": charge_qty,
        }
        if mod_group_id is not None and mod_group_id > 0:
            mod_entry["group_id"] = mod_group_id
        if max_grp_fit is not None and max_grp_fit >= 0.0:
            mod_entry["max_group_fitted"] = int(max_grp_fit)
        if max_type_fit is not None and max_type_fit >= 0.0:
            mod_entry["max_type_fitted"] = int(max_type_fit)
        if mod_charge_size is not None and mod_charge_size >= 0.0:
            mod_entry["charge_size"] = int(mod_charge_size)
        if charge_group_ids:
            mod_entry["charge_group_ids"] = charge_group_ids
        if mod_req_skills:
            mod_entry["required_skills"] = mod_req_skills
        if siege_warp_val is not None:
            mod_entry["blocks_move"] = bool(siege_warp_val != 0.0)
        if disallow_dock_val is not None or (siege_warp_val is not None and siege_warp_val != 0.0):
            mod_entry["blocks_dock"] = bool(
                (disallow_dock_val is not None and disallow_dock_val != 0.0)
                or (siege_warp_val is not None and siege_warp_val != 0.0)
            )
        if cap_need is not None:
            mod_entry["capacitor_need_gj"] = round(max(0.0, cap_need), 3)
        if mod_cpu is not None and mod_cpu >= 0.0:
            mod_entry["cpu"] = round(mod_cpu, 3)
        if mod_power is not None and mod_power >= 0.0:
            mod_entry["power"] = round(mod_power, 3)
        if charge_cap is not None and charge_cap > 0.0:
            mod_entry["charge_capacity"] = round(charge_cap, 3)
            if charge_type_id is not None:
                c_vol = _read_godma_attr(charge_obj, state_mgr, dogma_loc, charge_item_key, "volume", 161)
                if (c_vol is None or c_vol <= 0.0):
                    try:
                        import evetypes as _evetypes
                        if hasattr(_evetypes, "GetVolume"):
                            c_vol = _coerce_finite_float(_evetypes.GetVolume(int(charge_type_id)))
                    except Exception:
                        pass
                if c_vol is not None and c_vol > 0.0:
                    mod_entry["charge_capacity_rounds"] = int((charge_cap / c_vol) + 1e-9)
        if is_active_val is not None:
            mod_entry["is_active"] = bool(is_active_val)
        if is_reloading_val is not None:
            mod_entry["is_reloading"] = bool(is_reloading_val)
        if in_react_val is not None:
            mod_entry["in_reactivation_delay"] = bool(in_react_val)
        if opt_range is not None and opt_range > 0.0:
            mod_entry["optimal_range_m"] = round(opt_range, 1)
        if falloff_m is not None and falloff_m > 0.0:
            mod_entry["falloff_m"] = round(falloff_m, 1)
        if max_range_m is not None:
            mod_entry["max_range_m"] = max_range_m
        if fuel_tid_v is not None and fuel_tid_v > 0:
            mod_entry["fuel_type_id"] = fuel_tid_v
        if fuel_qty_v is not None and fuel_qty_v > 0:
            mod_entry["fuel_quantity"] = fuel_qty_v
        modules_out.append(mod_entry)

    ship_state["modules"] = modules_out
    return ship_state


_V24_STRUCTURE_STATES = {
    0: "Destroyed",
    1: "Unanchored",
    2: "Anchoring",
    100: "OnlineDeprecated",
    101: "NoCore",
    102: "Onlining",
    110: "ShieldVulnerable",
    111: "ArmorReinforced",
    112: "ArmorVulnerable",
    113: "HullReinforced",
    114: "HullVulnerable",
    115: "AnchorVulnerable",
    116: "DeployVulnerable",
    118: "FobInvulnerable",
}
_V24_STRUCTURE_STATE_CODES = dict((v.lower(), k) for (k, v) in _V24_STRUCTURE_STATES.items())
_V24_STRUCTURE_SERVICE_NAMES = {
    1: "docking",
    2: "fitting",
    3: "offices",
    4: "reprocessing",
    5: "market",
    6: "medical",
    8: "repair",
    10: "cloning",
    14: "moonmining",
    15: "jump_bridge",
    16: "cyno_beacon",
    18: "automoonmining",
    20: "industry",
    21: "industry",
    22: "industry",
    23: "industry",
    24: "industry",
    30: "industry",
    31: "industry",
    32: "industry",
    33: "industry",
    34: "industry",
    40: "industry",
    41: "industry",
    42: "industry",
    43: "industry",
}
_V24_SERVICE_MODULE_TYPE_NAMES = {
    35892: "market",
    35894: "cloning",
    35899: "reprocessing",
    35878: "industry",
    35891: "industry",
    35886: "industry",
    45537: "industry",
    45538: "industry",
    45539: "industry",
    45009: "moonmining",
    35913: "jump_bridge",
}
_XLARGE_CITADEL_TYPES = frozenset((35834, 40340))
_DOCKABLE_STRUCTURE_GROUPS = frozenset((1657, 1404, 1406, 4644))
_DOCKABLE_STRUCTURE_TYPES = frozenset(
    (35825, 35826, 35827, 35832, 35833, 35834, 35835, 35836, 40340, 47512, 47513, 47514, 47515, 47516, 78260, 79172)
)
_NON_DOCKABLE_STRUCTURE_TYPES = frozenset((35840, 35841, 37534, 81826, 2233, 3962, 4318, 46363, 46364, 32226, 32458, 81080, 85230))


def _is_player_corp_id(corp_id):
    return corp_id is not None and (
        (2000000 <= corp_id <= 2999999) or (98000000 <= corp_id <= 98999999)
    )


def _is_dockable_structure_kind(srec):
    stid = _coerce_optional_int(srec.get("type_id"))
    sgrp = _coerce_optional_int(srec.get("group_id"))
    scat = _coerce_optional_int(srec.get("category_id"))
    if stid in _NON_DOCKABLE_STRUCTURE_TYPES or sgrp in _FLEX_STRUCTURE_GROUPS:
        return False
    if scat is not None and scat != 65:
        return False
    if sgrp is not None:
        return sgrp in _DOCKABLE_STRUCTURE_GROUPS
    return stid in _DOCKABLE_STRUCTURE_TYPES


def _normalize_v24_service_token(tok):
    if isinstance(tok, _PY_INT_TYPES) and not isinstance(tok, bool):
        mapped = _V24_STRUCTURE_SERVICE_NAMES.get(int(tok))
        return mapped if mapped is not None else str(int(tok))
    raw_s = _safe_str(tok, 48).strip().lower()
    if not raw_s:
        return ""
    if raw_s.isdigit():
        mapped = _V24_STRUCTURE_SERVICE_NAMES.get(int(raw_s))
        return mapped if mapped is not None else raw_s
    if raw_s in ("jump_clone", "jumpclone", "cloningbay"):
        return "cloning"
    if raw_s.startswith("manufacturing") or raw_s.startswith("research") or raw_s in ("invention", "copying", "reactions", "laboratory"):
        return "industry"
    return raw_s
_FLEX_STRUCTURE_TYPES = frozenset((35840, 35841, 37534, 81826))
_FLEX_STRUCTURE_GROUPS = frozenset((1408, 2016, 2017, 4744))
_REFINERY_STRUCTURE_TYPES = frozenset((35835, 35836, 81826))
_DEPLOYABLE_DIST_GROUPS = frozenset((1246, 1247, 1249, 1250, 1274, 1275, 1276, 4093, 4107, 4137))


def _sample_static_system_context(sm, sys_id):
    """Read static solar-system (security_status, region_id) from client map cache without RPC."""
    sys_int = _coerce_optional_int(sys_id)
    if sys_int is None or sys_int <= 0:
        return None, None
    sec_out = None
    reg_out = None
    try:
        cfg_obj = getattr(__builtin__, "cfg", None)
        if cfg_obj is not None:
            for tbl_name in ("mapSystemCache", "solarsystems"):
                tbl = getattr(cfg_obj, tbl_name, None)
                if tbl is None:
                    continue
                rec = None
                try:
                    if hasattr(tbl, "GetIfExists"):
                        rec = tbl.GetIfExists(sys_int)
                    elif hasattr(tbl, "get"):
                        rec = tbl.get(sys_int)
                    elif sys_int in tbl:
                        rec = tbl[sys_int]
                except Exception:
                    rec = None
                if rec is not None:
                    raw_s = rec.get("securityStatus") if isinstance(rec, dict) else getattr(rec, "securityStatus", None)
                    val_s = _coerce_finite_float(raw_s)
                    if val_s is not None and -1.5 <= val_s <= 1.5 and sec_out is None:
                        sec_out = round(val_s, 4)
                    raw_r = rec.get("regionID") if isinstance(rec, dict) else getattr(rec, "regionID", None)
                    val_r = _coerce_optional_int(raw_r)
                    if val_r is not None and val_r > 0 and reg_out is None:
                        reg_out = val_r
                    if sec_out is not None and reg_out is not None:
                        break
    except Exception:
        pass
    if sec_out is None:
        try:
            map_svc = getattr(sm, "services", {}).get("map") if sm is not None else None
            if map_svc is not None and hasattr(map_svc, "GetSecurityStatus"):
                val_m = _coerce_finite_float(map_svc.GetSecurityStatus(sys_int))
                if val_m is not None and -1.5 <= val_m <= 1.5:
                    sec_out = round(val_m, 4)
        except Exception:
            pass
    return sec_out, reg_out


def _sample_static_system_security(sm, sys_id):
    """Read static local solar-system security status (no RPC) from client map cache."""
    return _sample_static_system_context(sm, sys_id)[0]


def _extract_ball_xyz_radius(ball):
    if ball is None:
        return None
    bx = _coerce_finite_float(getattr(ball, "x", None))
    by = _coerce_finite_float(getattr(ball, "y", None))
    bz = _coerce_finite_float(getattr(ball, "z", None))
    if bx is None or by is None or bz is None:
        return None
    brad = _coerce_finite_float(getattr(ball, "radius", 0.0))
    if brad is None or brad < 0.0:
        brad = 0.0
    return (bx, by, bz, brad)


def _record_deploy_min_dist(dist_map, key, dist_val):
    cur = dist_map.get(key)
    dv = round(float(dist_val), 1)
    if cur is None or dv < cur:
        dist_map[key] = dv


def _accumulate_deploy_distances(dist_map, origin_xyz, b_xyz_r, b_type, b_grp, b_cat):
    if origin_xyz is None or b_xyz_r is None:
        return
    dx = b_xyz_r[0] - origin_xyz[0]
    dy = b_xyz_r[1] - origin_xyz[1]
    dz = b_xyz_r[2] - origin_xyz[2]
    center_d = math.sqrt(dx * dx + dy * dy + dz * dz)
    surf_d = max(0.0, center_d - b_xyz_r[3])
    if b_grp == 10:
        _record_deploy_min_dist(dist_map, "gate_center_m", center_d)
        _record_deploy_min_dist(dist_map, "gate_surface_m", surf_d)
    if b_cat == 3 or b_grp == 15:
        _record_deploy_min_dist(dist_map, "station_center_m", center_d)
    if b_cat == 65:
        _record_deploy_min_dist(dist_map, "structure_center_m", center_d)
        if b_type in _FLEX_STRUCTURE_TYPES or b_grp in _FLEX_STRUCTURE_GROUPS:
            _record_deploy_min_dist(dist_map, "flex_structure_center_m", center_d)
        if b_type in _REFINERY_STRUCTURE_TYPES:
            _record_deploy_min_dist(dist_map, "refinery_center_m", center_d)
    if b_grp in (6, 7, 8, 9):
        _record_deploy_min_dist(dist_map, "celestial_center_m", center_d)
        if b_grp in (7, 8, 9):
            _record_deploy_min_dist(dist_map, "celestial_surface_m", surf_d)
    if b_cat == 22:
        _record_deploy_min_dist(dist_map, "deployable_center_m", center_d)
        if b_grp != 1246:
            _record_deploy_min_dist(dist_map, "non_depot_deployable_center_m", center_d)
    if b_grp > 0 and (b_cat == 22 or b_grp in _DEPLOYABLE_DIST_GROUPS):
        gmap = dist_map.get("group_min_center_m")
        if gmap is None:
            gmap = {}
            dist_map["group_min_center_m"] = gmap
        _record_deploy_min_dist(gmap, str(b_grp), center_d)


def _extract_structure_field(rec, *names):
    own = _safe_own_dict(rec) if not isinstance(rec, dict) else rec
    if isinstance(own, dict):
        for n in names:
            if n in own:
                return own[n]
    for n in names:
        val = _safe_own_slot_attr(rec, n, None)
        if val is not None:
            return val
    return None


def _normalize_structure_record(raw_rec, fallback_sid=None):
    if raw_rec is None:
        return None
    sid = _coerce_optional_int(_extract_structure_field(raw_rec, "structureID", "structure_id", "itemID", "item_id"))
    if sid is None:
        sid = _coerce_optional_int(fallback_sid)
    if sid is None or sid <= 0:
        return None
    out = {"structure_id": sid}
    tid = _coerce_optional_int(_extract_structure_field(raw_rec, "typeID", "type_id"))
    if tid is not None and tid > 0:
        out["type_id"] = tid
    gid = _coerce_optional_int(_extract_structure_field(raw_rec, "groupID", "group_id"))
    cat_id = _coerce_optional_int(_extract_structure_field(raw_rec, "categoryID", "category_id"))
    if tid is not None and tid > 0 and (gid is None or gid <= 0 or cat_id is None or cat_id <= 0):
        try:
            import evetypes as _st_evetypes
            if (gid is None or gid <= 0) and hasattr(_st_evetypes, "GetGroupID"):
                gid = _coerce_optional_int(_st_evetypes.GetGroupID(tid))
            if (cat_id is None or cat_id <= 0) and hasattr(_st_evetypes, "GetCategoryID"):
                cat_id = _coerce_optional_int(_st_evetypes.GetCategoryID(tid))
        except Exception:
            _clear_py2_exc()
    if gid is not None and gid > 0:
        out["group_id"] = gid
    if cat_id is not None and cat_id > 0:
        out["category_id"] = cat_id
    oid = _coerce_optional_int(_extract_structure_field(raw_rec, "ownerID", "owner_id", "corpID", "corp_id"))
    if oid is not None and oid > 0:
        out["owner_id"] = oid
    sys_id = _coerce_optional_int(_extract_structure_field(raw_rec, "solarSystemID", "solar_system_id"))
    if sys_id is not None and sys_id > 0:
        out["solar_system_id"] = sys_id
    st_raw = _extract_structure_field(raw_rec, "state", "upwellState", "structureState")
    if isinstance(st_raw, _PY_INT_TYPES) and not isinstance(st_raw, bool):
        st_code = int(st_raw)
        out["state_id"] = st_code
        if st_code in _V24_STRUCTURE_STATES:
            out["state"] = _V24_STRUCTURE_STATES[st_code]
    elif isinstance(st_raw, _TEXT_TYPES):
        st_str = _safe_str(st_raw, 48).strip()
        if st_str:
            out["state"] = st_str
            st_code = _V24_STRUCTURE_STATE_CODES.get(st_str.lower())
            if st_code is not None:
                out["state_id"] = st_code
    upkeep_raw = _coerce_optional_int(_extract_structure_field(raw_rec, "upkeepState", "upkeep_state"))
    if upkeep_raw is not None:
        out["upkeep_state"] = upkeep_raw
    pwr_raw = _extract_structure_field(raw_rec, "powerState", "power_state")
    if isinstance(pwr_raw, _TEXT_TYPES):
        pwr_str = _safe_str(pwr_raw, 32).strip()
        if pwr_str:
            out["power_state"] = pwr_str
    qc_raw = _extract_structure_field(raw_rec, "quantumCoreInstalled", "quantum_core_installed")
    if isinstance(qc_raw, bool):
        out["quantum_core_installed"] = qc_raw
    svcs_raw = _extract_structure_field(raw_rec, "services", "onlineServices", "online_services")
    online_svc_set = None
    if isinstance(svcs_raw, dict):
        online_svc_set = set()
        for sk, sv in svcs_raw.items():
            if (isinstance(sv, bool) and sv is True) or (isinstance(sv, _PY_INT_TYPES) and not isinstance(sv, bool) and int(sv) == 1):
                norm_s = _normalize_v24_service_token(sk)
                if norm_s:
                    online_svc_set.add(norm_s)
    elif isinstance(svcs_raw, (list, tuple, set, frozenset)):
        online_svc_set = set()
        for s in svcs_raw:
            norm_s = _normalize_v24_service_token(s)
            if norm_s:
                online_svc_set.add(norm_s)
    ost_raw = _extract_structure_field(raw_rec, "onlineServiceTypeIDs", "online_service_type_ids")
    if isinstance(ost_raw, (list, tuple, set, frozenset)):
        ost_ids = sorted(int(x) for x in ost_raw if _coerce_optional_int(x) is not None)
        out["online_service_type_ids"] = ost_ids
        if online_svc_set is None:
            online_svc_set = set()
        for mtid_s in ost_ids:
            mname = _V24_SERVICE_MODULE_TYPE_NAMES.get(mtid_s)
            if mname:
                online_svc_set.add(mname)
    if online_svc_set is not None:
        if "cloning" in online_svc_set or "medical" in online_svc_set:
            online_svc_set.add("cloning")
            online_svc_set.add("medical")
        out["online_services"] = sorted(online_svc_set)
    rig_raw = _coerce_optional_int(_extract_structure_field(raw_rec, "rigSize", "rig_size"))
    if rig_raw is not None and rig_raw > 0:
        out["rig_size"] = rig_raw
    in_sp_raw = _extract_structure_field(raw_rec, "inSpace", "in_space")
    if isinstance(in_sp_raw, bool):
        out["in_space"] = in_sp_raw
    dock_raw = _extract_structure_field(raw_rec, "dockable", "dockingAllowed", "docking_allowed")
    if isinstance(dock_raw, bool):
        out["docking_allowed"] = dock_raw
    acl_raw = _extract_structure_field(raw_rec, "aclDenied", "acl_denied")
    if isinstance(acl_raw, bool):
        out["acl_denied"] = acl_raw
    den_raw = _extract_structure_field(raw_rec, "deniedServices", "denied_services")
    if isinstance(den_raw, dict):
        out["denied_services"] = sorted(
            ns for ns in (_normalize_v24_service_token(sk) for sk, sv in den_raw.items() if sv) if ns
        )
    elif isinstance(den_raw, (list, tuple, set, frozenset)):
        out["denied_services"] = sorted(
            ns for ns in (_normalize_v24_service_token(s) for s in den_raw) if ns
        )
    return out


def _collect_cached_structures_and_corp_state(sm, sess_dict, bp_structs):
    structures_by_id = {}
    for k, rec in (bp_structs or {}).items():
        structures_by_id[k] = dict(rec)
    svcs = getattr(sm, "services", {}) if sm is not None else {}
    if not isinstance(svcs, dict):
        svcs = {}

    cur_sid = _coerce_optional_int(sess_dict.get("structureid"))

    def _merge_st_rec(rec, force_include=False):
        if not isinstance(rec, dict) or "structure_id" not in rec:
            return
        key = str(rec["structure_id"])
        cur = structures_by_id.get(key)
        if cur is None:
            if (not force_include) and len(structures_by_id) >= 64:
                return
            structures_by_id[key] = dict(rec)
        else:
            for rk, rv in rec.items():
                if rv is not None:
                    cur[rk] = rv

    sd_svc = svcs.get("structureDirectory")
    dockable_set = None
    cur_sys_i = _coerce_optional_int(sess_dict.get("solarsystemid") or sess_dict.get("solarsystemid2"))
    if sd_svc is not None:
        sd_dict = _safe_own_dict(sd_svc) or {}
        for attr_name in ("structures", "_structures", "structuresByID", "_structuresByID", "myStructures", "corpStructures", "characterStructures"):
            try:
                cand = sd_dict.get(attr_name)
                if cand is None:
                    cand = _safe_own_slot_attr(sd_svc, attr_name, None)
                if isinstance(cand, dict):
                    for sk, srec in list(cand.items())[:64]:
                        norm = _normalize_structure_record(srec, fallback_sid=sk)
                        if norm is not None:
                            _merge_st_rec(norm)
            except Exception:
                _clear_py2_exc()
        for d_attr in ("dockableStructures", "_dockableStructures", "myDockableStructures"):
            try:
                dcand = sd_dict.get(d_attr)
                if dcand is None:
                    dcand = _safe_own_slot_attr(sd_svc, d_attr, None)
                if isinstance(dcand, dict):
                    if not dcand:
                        dcand = None
                    elif cur_sys_i is not None and cur_sys_i in dcand:
                        dcand = dcand.get(cur_sys_i)
                    elif cur_sys_i is not None and str(cur_sys_i) in dcand:
                        dcand = dcand.get(str(cur_sys_i))
                    else:
                        has_seq_vals = any(isinstance(v, (list, tuple, set, frozenset)) for v in dcand.values())
                        key_ints = [_coerce_optional_int(k) for k in dcand.keys()]
                        looks_like_sys_keys = any(ki is not None and 30000000 <= ki < 40000000 for ki in key_ints)
                        looks_like_struct_keys = bool(key_ints) and all(ki is not None and ki >= 1000000000000 for ki in key_ints)
                        if has_seq_vals or looks_like_sys_keys or (not looks_like_struct_keys):
                            dcand = None
                if dcand is not None and isinstance(dcand, (list, tuple, set, frozenset, dict)):
                    dockable_set = set()
                    if isinstance(dcand, dict):
                        for dk, dv in dcand.items():
                            d_i = _coerce_optional_int(dk)
                            if d_i is not None and d_i > 0 and dv is not None and dv is not False and dv != 0:
                                dockable_set.add(d_i)
                    else:
                        for did in dcand:
                            d_i = _coerce_optional_int(did)
                            if d_i is not None and d_i > 0:
                                dockable_set.add(d_i)
                    break
            except Exception:
                _clear_py2_exc()

    if cur_sid is not None and cur_sid > 0:
        for svc_name in ("structureServices", "structureControl", "structureDocking", "station"):
            try:
                st_svc = svcs.get(svc_name)
                if st_svc is None:
                    continue
                st_d = _safe_own_dict(st_svc) or {}
                cand_raw = st_d.get("currentStructure") or st_d.get("structureInfo") or st_d.get("_currentStructure")
                if isinstance(cand_raw, dict) and cur_sid in cand_raw:
                    sub_rec = cand_raw.get(cur_sid)
                    if sub_rec is not None and not isinstance(sub_rec, (bool,) + _PY_INT_TYPES):
                        cand_raw = sub_rec
                if cand_raw is not None:
                    norm_c = _normalize_structure_record(cand_raw, fallback_sid=cur_sid)
                    if norm_c is not None:
                        _merge_st_rec(norm_c, force_include=True)
                qc_s = st_d.get("quantumCoreInstalled") if "quantumCoreInstalled" in st_d else st_d.get("quantum_core_installed")
                if isinstance(qc_s, bool):
                    _merge_st_rec({"structure_id": cur_sid, "quantum_core_installed": qc_s}, force_include=True)
            except Exception:
                _clear_py2_exc()

    if dockable_set is not None and cur_sys_i is not None:
        for sid_s, srec in structures_by_id.items():
            if "docking_allowed" not in srec and srec.get("structure_id") is not None:
                st_sys = _coerce_optional_int(srec.get("solar_system_id"))
                same_sys_ok = (st_sys == cur_sys_i) or (
                    st_sys is None and (srec.get("structure_id") == cur_sid or srec.get("on_grid_ball") is True)
                )
                if same_sys_ok and _is_dockable_structure_kind(srec):
                    srec["docking_allowed"] = bool(srec["structure_id"] in dockable_set)

    xlarge_ids = []
    for srec in structures_by_id.values():
        stid = _coerce_optional_int(srec.get("type_id"))
        sgrp = _coerce_optional_int(srec.get("group_id"))
        srig = _coerce_optional_int(srec.get("rig_size"))
        st_sys = _coerce_optional_int(srec.get("solar_system_id"))
        st_state = _safe_str(srec.get("state") or "", 48).strip().lower()
        st_sid = _coerce_optional_int(srec.get("state_id"))
        is_xl = (stid in _XLARGE_CITADEL_TYPES) or (sgrp == 1657 and srig == 4)
        same_sys_xl = cur_sys_i is not None and (
            st_sys == cur_sys_i
            or (st_sys is None and (srec.get("structure_id") == cur_sid or srec.get("on_grid_ball") is True))
        )
        if (
            is_xl
            and st_state != "destroyed"
            and st_sid != 0
            and same_sys_xl
        ):
            xlarge_ids.append(int(srec["structure_id"]))
    xlarge_ids.sort()

    structures_state = {
        "current_structure_id": cur_sid,
        "solar_system_id": cur_sys_i,
        "dockable_structures_loaded": bool(dockable_set is not None),
        "dockable_structure_ids": sorted(dockable_set) if dockable_set is not None else [],
        "structures_by_id": structures_by_id,
        "xlarge_citadel_ids_in_system": xlarge_ids,
    }

    corp_id_i = _coerce_optional_int(sess_dict.get("corpid"))
    corp_state = {
        "corp_id": corp_id_i,
        "is_player_corp": _is_player_corp_id(corp_id_i),
    }
    try:
        corp_svc = svcs.get("corp") or svcs.get("corpRegistry")
        if corp_svc is not None and corp_id_i is not None:
            c_dict = _safe_own_dict(corp_svc) or {}
            c_row = c_dict.get("corporation") or c_dict.get("_corporation") or c_dict.get("corpInfo")
            if c_row is not None:
                row_cid = _coerce_optional_int(_extract_structure_field(c_row, "corporationID", "corpID", "corp_id"))
                if row_cid is not None and row_cid != corp_id_i:
                    c_row = None
            if c_row is None and isinstance(c_dict.get("corporationsByID"), dict):
                cand_row = c_dict["corporationsByID"].get(corp_id_i)
                if cand_row is not None:
                    cand_cid = _coerce_optional_int(_extract_structure_field(cand_row, "corporationID", "corpID", "corp_id"))
                    if cand_cid is None or cand_cid == corp_id_i:
                        c_row = cand_row
            if c_row is not None:
                raw_cdate = _extract_structure_field(c_row, "createDate", "createDateTime", "createdUnix", "created_unix")
                cdate_i = _coerce_optional_int(raw_cdate)
                if cdate_i is not None and cdate_i > 0:
                    if cdate_i >= 10000000000:
                        cdate_unix = (cdate_i // 10000000) - 11644473600
                    else:
                        cdate_unix = cdate_i
                    if cdate_unix > 0:
                        corp_state["created_unix"] = int(cdate_unix)
                        corp_state["corp_age_s"] = round(max(0.0, time.time() - float(cdate_unix)), 1)
    except Exception:
        _clear_py2_exc()
    return structures_state, corp_state


def _safe_cfg_lookup_value(cfg_obj, attr_name, key_id):
    try:
        sub = _safe_own_attr(cfg_obj, attr_name)
        if sub is None:
            return None
        if isinstance(sub, dict):
            return sub.get(key_id) if key_id in sub else sub.get(str(key_id))
        for inner_attr in ("data", "_data", "byID", "_byID", "cache", "_cache"):
            inner = _safe_own_attr(sub, inner_attr)
            if isinstance(inner, dict):
                if key_id in inner:
                    return inner[key_id]
                if str(key_id) in inner:
                    return inner[str(key_id)]
        if "Mock" not in type(sub).__name__:
            fn_get = _get_static_bound_method(sub, "GetIfExists")
            if callable(fn_get):
                return fn_get(key_id)
    except Exception:
        _clear_py2_exc()
    return None


def _extract_cached_records_from_obj(src, attr_names):
    out = []
    if src is None:
        return out
    for attr_name in attr_names:
        cand = _safe_own_attr(src, attr_name)
        if cand is None:
            continue
        if isinstance(cand, dict):
            for k, v in list(cand.items())[:200]:
                out.append((k, v))
        elif isinstance(cand, (list, tuple, set, frozenset)):
            for v in list(cand)[:200]:
                out.append((None, v))
    return out


def _collect_cached_industry_state(sm, sess_dict, has_world_session, skills_state):
    skills_map = (skills_state or {}).get("trained_skill_levels") if isinstance(skills_state, dict) else None
    has_skills = isinstance(skills_map, dict) and len(skills_map) > 0
    def _sk(sid):
        if not has_skills:
            return None
        try:
            return int(skills_map.get(str(sid), 0) or 0)
        except Exception:
            return 0
    mfg_max = (1 + _sk(3387) + _sk(24625)) if has_skills else None
    sci_max = (1 + _sk(3406) + _sk(24624)) if has_skills else None
    react_max = (1 + _sk(45748) + _sk(45749)) if has_skills else None
    ind_state = {
        "jobs_loaded": False,
        "manufacturing_used": None,
        "manufacturing_max": mfg_max,
        "research_used": None,
        "research_max": sci_max,
        "reactions_used": None,
        "reactions_max": react_max,
    }
    if not has_world_session or sm is None:
        return ind_state
    svcs = getattr(sm, "services", {}) if sm is not None else {}
    if not isinstance(svcs, dict):
        return ind_state
    char_id = _coerce_optional_int(sess_dict.get("charid")) if isinstance(sess_dict, dict) else None
    for svc_name in ("industrySvc", "industry", "industryManager", "facilitySvc"):
        svc = svcs.get(svc_name)
        if svc is None:
            continue
        try:
            jc_raw = _safe_own_attr(svc, "jobCounts") or _safe_own_attr(svc, "_jobCounts")
            if isinstance(jc_raw, dict) or jc_raw is not None:
                m_u = _coerce_optional_int(_extract_structure_field(jc_raw, "manufacturingUsed", "manufacturing_used"))
                m_m = _coerce_optional_int(_extract_structure_field(jc_raw, "manufacturingMax", "manufacturing_max"))
                r_u = _coerce_optional_int(_extract_structure_field(jc_raw, "researchUsed", "research_used"))
                r_m = _coerce_optional_int(_extract_structure_field(jc_raw, "researchMax", "research_max"))
                x_u = _coerce_optional_int(_extract_structure_field(jc_raw, "reactionsUsed", "reactions_used"))
                x_m = _coerce_optional_int(_extract_structure_field(jc_raw, "reactionsMax", "reactions_max"))
                if m_u is not None and r_u is not None and x_u is not None:
                    ind_state["jobs_loaded"] = True
                    ind_state["manufacturing_used"] = max(0, m_u)
                    ind_state["research_used"] = max(0, r_u)
                    ind_state["reactions_used"] = max(0, x_u)
                    if m_m is not None and m_m > 0:
                        ind_state["manufacturing_max"] = m_m
                    if r_m is not None and r_m > 0:
                        ind_state["research_max"] = r_m
                    if x_m is not None and x_m > 0:
                        ind_state["reactions_max"] = x_m
                    return ind_state
            raw_jobs = _extract_cached_records_from_obj(
                svc, ("jobs", "_jobs", "cachedJobs", "_cachedJobs", "myJobs", "_myJobs", "characterJobs", "_characterJobs", "jobCache", "_jobCache")
            )
            has_job_attr = False
            for attr_chk in ("jobs", "_jobs", "cachedJobs", "_cachedJobs", "myJobs", "_myJobs", "characterJobs", "_characterJobs", "jobCache", "_jobCache"):
                v_chk = _safe_own_attr(svc, attr_chk)
                if isinstance(v_chk, (dict, list, tuple, set, frozenset)):
                    has_job_attr = True
                    break
            if raw_jobs or has_job_attr:
                mfg_u = 0
                sci_u = 0
                react_u = 0
                seen_jids = set()
                for jkey, jrec in raw_jobs:
                    if jrec is None or isinstance(jrec, (bool,) + _PY_INT_TYPES + _TEXT_TYPES):
                        continue
                    jid = _coerce_optional_int(_extract_structure_field(jrec, "jobID", "job_id")) or _coerce_optional_int(jkey)
                    if jid is not None:
                        if jid in seen_jids:
                            continue
                        seen_jids.add(jid)
                    inst_id = _coerce_optional_int(_extract_structure_field(jrec, "installerID", "installer_id"))
                    if char_id is None or inst_id != char_id:
                        continue
                    st_raw = _extract_structure_field(jrec, "status", "statusID")
                    is_active_job = False
                    if isinstance(st_raw, _PY_INT_TYPES) and not isinstance(st_raw, bool):
                        is_active_job = int(st_raw) in (1, 2, 3)
                    elif isinstance(st_raw, _TEXT_TYPES):
                        is_active_job = _safe_str(st_raw, 32).strip().lower() in ("active", "paused", "ready")
                    if not is_active_job:
                        continue
                    act_id = _coerce_optional_int(_extract_structure_field(jrec, "activityID", "activity_id"))
                    if act_id == 1:
                        mfg_u += 1
                    elif act_id == 9:
                        react_u += 1
                    elif act_id in (3, 4, 5, 8):
                        sci_u += 1
                ind_state["jobs_loaded"] = True
                ind_state["manufacturing_used"] = mfg_u
                ind_state["research_used"] = sci_u
                ind_state["reactions_used"] = react_u
                return ind_state
        except Exception:
            _clear_py2_exc()
    return ind_state


def _normalize_contract_record(raw_rec, fallback_cid=None):
    if raw_rec is None or isinstance(raw_rec, (bool,) + _PY_INT_TYPES + _TEXT_TYPES):
        return None
    cid = _coerce_optional_int(_extract_structure_field(raw_rec, "contractID", "contract_id")) or _coerce_optional_int(fallback_cid)
    if cid is None or cid <= 0:
        return None
    out = {"contract_id": cid}
    ctype_raw = _extract_structure_field(raw_rec, "type", "contractType", "contract_type")
    if isinstance(ctype_raw, _PY_INT_TYPES) and not isinstance(ctype_raw, bool):
        ctype_map = {1: "ItemExchange", 2: "Auction", 3: "Courier", 4: "Loan"}
        if int(ctype_raw) in ctype_map:
            out["contract_type"] = ctype_map[int(ctype_raw)]
    elif isinstance(ctype_raw, _TEXT_TYPES):
        ct_s = _safe_str(ctype_raw, 32).strip()
        if ct_s:
            out["contract_type"] = ct_s
    st_raw = _extract_structure_field(raw_rec, "status", "statusID")
    if isinstance(st_raw, _PY_INT_TYPES) and not isinstance(st_raw, bool):
        st_map = {0: "Outstanding", 1: "InProgress", 2: "FinishedIssuer", 3: "FinishedContractor", 4: "Completed", 5: "Cancelled", 6: "Rejected", 7: "Failed", 8: "Deleted"}
        if int(st_raw) in st_map:
            out["status"] = st_map[int(st_raw)]
    elif isinstance(st_raw, _TEXT_TYPES):
        st_s = _safe_str(st_raw, 32).strip()
        if st_s:
            out["status"] = st_s
    s_st = _coerce_optional_int(_extract_structure_field(raw_rec, "startStationID", "start_station_id"))
    if s_st is not None and s_st > 0:
        out["start_station_id"] = s_st
    e_st = _coerce_optional_int(_extract_structure_field(raw_rec, "endStationID", "end_station_id", "destinationID"))
    if e_st is not None and e_st > 0:
        out["end_station_id"] = e_st
    acc_id = _coerce_optional_int(_extract_structure_field(raw_rec, "acceptorID", "acceptor_id"))
    if acc_id is not None and acc_id > 0:
        out["acceptor_id"] = acc_id
    for_corp_raw = _extract_structure_field(raw_rec, "forCorp", "for_corp")
    if isinstance(for_corp_raw, (bool,) + _PY_INT_TYPES):
        out["for_corp"] = bool(int(for_corp_raw))
    return out


def _collect_cached_contracts_state(sm, sess_dict, has_world_session):
    contracts_by_id = {}
    if not has_world_session or sm is None:
        return {"contracts_by_id": contracts_by_id}
    svcs = getattr(sm, "services", {}) if sm is not None else {}
    if not isinstance(svcs, dict):
        svcs = {}

    def _add_contract(raw_c, fallback_cid=None):
        norm = _normalize_contract_record(raw_c, fallback_cid=fallback_cid)
        if norm is not None and len(contracts_by_id) < 120:
            k = str(norm["contract_id"])
            cur = contracts_by_id.get(k)
            if cur is None:
                contracts_by_id[k] = norm
            else:
                for rk, rv in norm.items():
                    if rv is not None:
                        cur[rk] = rv

    for svc_name in ("contracts", "contractProxy"):
        svc = svcs.get(svc_name)
        if svc is None:
            continue
        try:
            for ckey, crec in _extract_cached_records_from_obj(
                svc, ("contracts", "_contracts", "contractsByID", "_contractsByID", "contractInfo", "myContracts", "_myContracts", "cachedContracts", "_cachedContracts")
            ):
                _add_contract(crec, fallback_cid=ckey)
        except Exception:
            _clear_py2_exc()
    try:
        uc = _get_uicore()
        reg = getattr(uc, "registry", None) if uc is not None else None
        wins = list(reg.GetWindows() or []) if (reg is not None and hasattr(reg, "GetWindows")) else []
        for w in wins:
            if getattr(w, "destroyed", False):
                continue
            for c_attr in ("contract", "contractInfo"):
                c_obj = _safe_own_attr(w, c_attr)
                if c_obj is not None:
                    inner_c = _safe_own_attr(c_obj, "contract") or c_obj
                    _add_contract(inner_c, fallback_cid=_safe_own_attr(w, "contractID"))
    except Exception:
        _clear_py2_exc()
    return {"contracts_by_id": contracts_by_id}


def _collect_cached_agents_state(sm, sess_dict, has_world_session):
    agents_by_id = {}
    missions_by_id = {}
    if not has_world_session or sm is None:
        return {"agents_by_id": agents_by_id, "missions_by_id": missions_by_id}
    svcs = getattr(sm, "services", {}) if sm is not None else {}
    if not isinstance(svcs, dict):
        svcs = {}

    def _add_agent(raw_a, fallback_aid=None):
        if raw_a is None or isinstance(raw_a, (bool,) + _PY_INT_TYPES + _TEXT_TYPES):
            return
        aid = _coerce_optional_int(_extract_structure_field(raw_a, "agentID", "agent_id")) or _coerce_optional_int(fallback_aid)
        if aid is None or aid <= 0:
            return
        sys_v = _coerce_optional_int(_extract_structure_field(raw_a, "solarSystemID", "solar_system_id", "solarsystemID"))
        ag_own = raw_a if isinstance(raw_a, dict) else (_safe_own_dict(raw_a) or {})
        _st_missing = object()
        raw_st_v = _st_missing
        for _st_k in ("stationID", "station_id"):
            if _st_k in ag_own:
                raw_st_v = ag_own[_st_k]
                break
        if raw_st_v is _st_missing and not isinstance(raw_a, dict):
            for _st_k in ("stationID", "station_id"):
                _slot_st = _safe_own_slot_attr(raw_a, _st_k, _st_missing)
                if _slot_st is not _st_missing:
                    raw_st_v = _slot_st
                    break
        has_explicit_null_st = (raw_st_v is None)
        has_bad_st = (raw_st_v is not _st_missing and raw_st_v is not None)
        st_v = None if (raw_st_v is _st_missing or raw_st_v is None) else _coerce_optional_int(raw_st_v)
        ag_type_v = _coerce_optional_int(_extract_structure_field(raw_a, "agentTypeID", "agent_type_id"))
        raw_loc_v = _extract_structure_field(raw_a, "isLocator", "is_locator")
        rec = {"agent_id": aid}
        if sys_v is not None and sys_v > 0:
            rec["solar_system_id"] = sys_v
        if st_v is not None and st_v > 0:
            rec["station_id"] = st_v
            has_bad_st = False
        elif has_explicit_null_st:
            rec["station_id"] = None
            has_bad_st = False
        if ag_type_v is not None and ag_type_v > 0:
            rec["agent_type_id"] = ag_type_v
        if isinstance(raw_loc_v, bool):
            rec["is_locator"] = raw_loc_v
        elif isinstance(raw_loc_v, _PY_INT_TYPES):
            rec["is_locator"] = bool(int(raw_loc_v))
        elif isinstance(raw_loc_v, _TEXT_TYPES):
            loc_s = _safe_str(raw_loc_v, 16).strip().lower()
            if loc_s in ("1", "true", "yes"):
                rec["is_locator"] = True
            elif loc_s in ("0", "false", "no"):
                rec["is_locator"] = False
        if len(agents_by_id) < 200 or str(aid) in agents_by_id:
            cur = agents_by_id.get(str(aid))
            if cur is None:
                agents_by_id[str(aid)] = rec
            else:
                for rk, rv in rec.items():
                    if rk == "station_id":
                        if rv is not None:
                            cur[rk] = rv
                        elif "station_id" not in cur:
                            cur[rk] = None
                    elif rv is not None:
                        cur[rk] = rv
                if has_bad_st and "station_id" in cur and cur.get("station_id") is None:
                    cur.pop("station_id", None)

    def _add_mission(raw_m, fallback_mid=None, fallback_aid=None):
        if raw_m is None or isinstance(raw_m, (bool,) + _PY_INT_TYPES + _TEXT_TYPES):
            return
        mid = _coerce_optional_int(_extract_structure_field(raw_m, "missionID", "mission_id", "contentID", "templateID")) or _coerce_optional_int(fallback_mid)
        aid = _coerce_optional_int(_extract_structure_field(raw_m, "agentID", "agent_id")) or _coerce_optional_int(fallback_aid)
        dest_st = _coerce_optional_int(_extract_structure_field(raw_m, "destStationID", "dest_station_id", "destinationStationID", "destination_station_id", "dropoffStationID", "endStationID"))
        mtype_raw = _extract_structure_field(raw_m, "missionType", "mission_type", "kind")
        is_cour = _safe_own_attr(raw_m, "is_courier") if not isinstance(raw_m, dict) else raw_m.get("is_courier")
        if is_cour is None and mtype_raw is not None:
            is_cour = ("courier" in _safe_str(mtype_raw, 48).lower())
        if mid is None and aid is None:
            return
        key = str(mid if mid is not None else ("agent:%d" % aid))
        rec = {}
        if mid is not None:
            rec["mission_id"] = mid
        if aid is not None:
            rec["agent_id"] = aid
        if dest_st is not None and dest_st > 0:
            rec["dest_station_id"] = dest_st
        if is_cour is not None:
            rec["is_courier"] = bool(is_cour)
        if len(missions_by_id) < 80 or key in missions_by_id:
            cur = missions_by_id.get(key)
            if cur is None:
                missions_by_id[key] = rec
            else:
                cur.update(rec)

    for svc_name in ("agents", "agentMgr", "journal"):
        svc = svcs.get(svc_name)
        if svc is None:
            continue
        try:
            for ak, av in _extract_cached_records_from_obj(
                svc, ("agents", "_agents", "agentsByID", "_agentsByID", "agentCache", "_agentCache", "allAgents", "_allAgents", "agentDict")
            ):
                _add_agent(av, fallback_aid=ak)
            for mk, mv in _extract_cached_records_from_obj(
                svc, ("missions", "_missions", "agentMissions", "_agentMissions", "journalMissions", "cachedMissions")
            ):
                _add_mission(mv, fallback_mid=mk)
        except Exception:
            _clear_py2_exc()
    try:
        cfg_obj = getattr(__builtin__, "cfg", None)
        ag_table = _safe_own_attr(cfg_obj, "agents") if cfg_obj is not None else None
        if isinstance(ag_table, dict):
            for ak, av in list(ag_table.items())[:200]:
                _add_agent(av, fallback_aid=ak)
        elif ag_table is not None:
            for inner_attr in ("data", "_data", "byID", "_byID", "cache", "_cache"):
                inner = _safe_own_attr(ag_table, inner_attr)
                if isinstance(inner, dict):
                    for ak, av in list(inner.items())[:200]:
                        _add_agent(av, fallback_aid=ak)
    except Exception:
        _clear_py2_exc()
    try:
        uc = _get_uicore()
        reg = getattr(uc, "registry", None) if uc is not None else None
        wins = list(reg.GetWindows() or []) if (reg is not None and hasattr(reg, "GetWindows")) else []
        for w in wins:
            if getattr(w, "destroyed", False):
                continue
            w_aid = _coerce_optional_int(_safe_own_attr(w, "agentID"))
            w_ag = _safe_own_attr(w, "agent") or _safe_own_attr(w, "agentInfo")
            if w_ag is not None:
                _add_agent(w_ag, fallback_aid=w_aid)
            w_mid = _coerce_optional_int(_safe_own_attr(w, "missionID") or _safe_own_attr(w, "contentID"))
            w_m = _safe_own_attr(w, "mission") or _safe_own_attr(w, "missionInfo")
            if w_m is not None:
                _add_mission(w_m, fallback_mid=w_mid, fallback_aid=w_aid)
            elif w_mid is not None or _safe_own_attr(w, "destStationID") is not None:
                _add_mission(w, fallback_mid=w_mid, fallback_aid=w_aid)
    except Exception:
        _clear_py2_exc()
    return {"agents_by_id": agents_by_id, "missions_by_id": missions_by_id}


def _collect_cached_slash_state(sm):
    if sm is None:
        return {"commands_loaded": False, "remote_commands": []}
    svcs = getattr(sm, "services", {})
    if not isinstance(svcs, dict):
        return {"commands_loaded": False, "remote_commands": []}
    slash_svc = svcs.get("slash")
    if slash_svc is None:
        return {"commands_loaded": False, "remote_commands": []}
    try:
        cmds = _safe_own_attr(slash_svc, "remoteCommandList")
        if isinstance(cmds, (list, tuple, set, frozenset)):
            cleaned = sorted(
                set(_safe_str(c, 64).strip().lstrip("/").lower() for c in cmds if c is not None and _safe_str(c, 64).strip())
            )[:200]
            return {"commands_loaded": True, "remote_commands": cleaned}
    except Exception:
        _clear_py2_exc()
    return {"commands_loaded": False, "remote_commands": []}


def _get_state_snapshot(sm):
    global _LAST_OBSERVED_SEQ
    _ensure_windowed_mode(sm)
    _install_flight_recorder_hooks(sm)
    _install_warp_telemetry(sm)
    sess = getattr(__builtin__, "session", None)
    sess_dict = {}
    if sess is not None:
        for k in ("userid", "charid", "corpid", "allianceid", "solarsystemid", "solarsystemid2", "constellationid", "regionid", "stationid", "structureid", "shipid", "mutating", "role"):
            v = getattr(sess, k, None)
            if v is not None:
                try:
                    sess_dict[k] = int(v)
                except Exception:
                    sess_dict[k] = str(v)

    vs = getattr(sm, "services", {}).get("viewState")
    cur_view = None
    if vs is not None and hasattr(vs, "GetCurrentViewInfo"):
        try:
            vi = vs.GetCurrentViewInfo()
            cur_view = getattr(vi, "name", None)
        except Exception:
            cur_view = None

    loading_svc = getattr(sm, "services", {}).get("loading")
    is_loading = bool(loading_svc.IsLoading()) if (loading_svc is not None and hasattr(loading_svc, "IsLoading")) else False

    quasar_state = "UNKNOWN"
    try:
        pgw = getattr(sm, "services", {}).get("publicGatewaySvc")
        gw = getattr(pgw, "publicGateway", None) if pgw is not None else None
        if gw is not None and hasattr(gw, "get_request_broker_details"):
            bd = gw.get_request_broker_details()
            quasar_state = str(bd.get("channel_state", "") if isinstance(bd, dict) else getattr(bd, "channel_state", ""))
    except Exception:
        pass

    _raw_charid = getattr(sess, "charid", None) if sess is not None else None
    _charid_i = _coerce_optional_int(_raw_charid)
    has_char = bool(
        _charid_i is not None
        and _charid_i > 0
        and not (hasattr(sess, "userid") and not getattr(sess, "userid", None))
    )

    locked_targets = []
    if has_char:
        try:
            t_svc = getattr(sm, "services", {}).get("target")
            if t_svc is not None and hasattr(t_svc, "GetTargets"):
                locked_targets = [int(x) for x in list(t_svc.GetTargets() or [])[:20]]
        except Exception:
            pass

    space_info = {"in_space": False}
    bp_structures = {}
    if sess_dict.get("solarsystemid") and not sess_dict.get("stationid") and not sess_dict.get("structureid"):
        space_info["in_space"] = True
        space_info["solar_system_id"] = int(sess_dict["solarsystemid"])
        sys_sec, sys_reg = _sample_static_system_context(sm, sess_dict.get("solarsystemid"))
        if sys_sec is not None:
            space_info["security_status"] = sys_sec
        if sys_reg is not None:
            space_info["region_id"] = sys_reg
        elif sess_dict.get("regionid"):
            reg_s = _coerce_optional_int(sess_dict.get("regionid"))
            if reg_s is not None and reg_s > 0:
                space_info["region_id"] = reg_s
        space_info["ego"] = _sample_ego_warp_state(sm)
        nearby = []
        slims_by_id = {}
        nearby_by_id = {}
        ballpark_ready = False
        all_ball_ids = []
        dep_dists = {}
        anchor_offset = None
        anchor_origin = None
        anchor_dists = {}
        dep_entity_info = None
        try:
            sd_svc = (getattr(sm, "services", {}) or {}).get("structureDeployment") if sm is not None else None
            ent_sd = getattr(sd_svc, "entity", None) if sd_svc is not None else None
            if ent_sd is not None:
                dep_entity_info = {"is_deploying": True}
                try:
                    if hasattr(ent_sd, "FindDeploymentConflict"):
                        dep_entity_info["has_conflict"] = bool(ent_sd.FindDeploymentConflict() is not None)
                except Exception:
                    pass
                etid = _coerce_optional_int(getattr(ent_sd, "typeID", None))
                if etid is not None and etid > 0:
                    dep_entity_info["type_id"] = etid
                for m_attr in ("model_valid", "model_invalid", "model_refinary_invalid", "model"):
                    m_obj = getattr(ent_sd, m_attr, None)
                    tc = getattr(m_obj, "translationCurve", None) if m_obj is not None else None
                    pos_v = getattr(tc, "value", None) if tc is not None else None
                    if isinstance(pos_v, (tuple, list)) and len(pos_v) >= 3:
                        ax = _coerce_finite_float(pos_v[0])
                        ay = _coerce_finite_float(pos_v[1])
                        az = _coerce_finite_float(pos_v[2])
                        if ax is not None and ay is not None and az is not None:
                            anchor_offset = (ax, ay, az)
                            break
        except Exception:
            dep_entity_info = None
            anchor_offset = None
        try:
            michelle = getattr(sm, "services", {}).get("michelle")
            bp = michelle.GetBallpark() if michelle is not None else None
            sid = sess_dict.get("shipid", 0)
            sid_int = None
            try:
                if sid is not None and not isinstance(sid, bool):
                    sid_int = int(sid)
            except (TypeError, ValueError):
                sid_int = None
            if bp is not None:
                now_sim = None
                try:
                    now_sim = blue.os.GetSimTime()
                except Exception:
                    now_sim = None
                ego_ball = bp.GetBall(sid) if sid else None
                if ego_ball is not None and now_sim is not None and hasattr(ego_ball, "GetVectorAt"):
                    try:
                        ego_ball.GetVectorAt(now_sim)
                    except Exception:
                        pass
                ego_xyz_r = _extract_ball_xyz_radius(ego_ball)
                ego_xyz = ego_xyz_r[:3] if ego_xyz_r is not None else None
                if ego_xyz_r is not None and isinstance(space_info.get("ego"), dict):
                    space_info["ego"]["radius_m"] = round(ego_xyz_r[3], 1)
                if anchor_offset is not None and ego_xyz is not None:
                    anchor_origin = (
                        ego_xyz[0] + anchor_offset[0],
                        ego_xyz[1] + anchor_offset[1],
                        ego_xyz[2] + anchor_offset[2],
                    )
                slims = getattr(bp, "slimItems", {}) or {}
                char_id_i = _coerce_optional_int(sess_dict.get("charid"))
                active_drones_count = 0
                active_drones_bw_mb = 0.0
                active_bw_known = False
                g_svc_sp = getattr(sm, "services", {}).get("godma")
                g_mgr_sp = getattr(g_svc_sp, "stateManager", None) if g_svc_sp is not None else None
                cdi_sp = getattr(sm, "services", {}).get("clientDogmaIM")
                d_loc_sp = None
                if cdi_sp is not None and hasattr(cdi_sp, "GetDogmaLocation"):
                    try:
                        d_loc_sp = cdi_sp.GetDogmaLocation()
                    except Exception:
                        d_loc_sp = None
                locked_set = set(locked_targets)
                for bid, slim in list(slims.items()):
                    try:
                        if isinstance(bid, bool):
                            continue
                        bid_int = int(bid)
                    except (TypeError, ValueError):
                        continue
                    slims_by_id[bid_int] = slim
                    if sid_int is not None and bid_int == sid_int:
                        continue
                    all_ball_ids.append(bid_int)
                    b_cat = int(getattr(slim, "categoryID", 0) or 0)
                    if b_cat == 18:
                        d_owner = _coerce_optional_int(getattr(slim, "ownerID", None))
                        d_ctrl = _coerce_optional_int(getattr(slim, "controllerID", None))
                        d_abandoned = bool(getattr(slim, "abandoned", False))
                        if (not d_abandoned) and (
                            (char_id_i is not None and d_owner == char_id_i)
                            or (sid_int is not None and (d_ctrl == sid_int or d_owner == sid_int))
                        ):
                            active_drones_count += 1
                            dbw = _read_godma_attr(
                                None,
                                g_mgr_sp,
                                d_loc_sp,
                                bid_int,
                                "droneBandwidthUsed",
                                1272,
                            )
                            if dbw is None and g_mgr_sp is not None and hasattr(g_mgr_sp, "GetType"):
                                sup_tid_d = _push_hygiene_flight_suppress()
                                try:
                                    dt_obj = g_mgr_sp.GetType(int(getattr(slim, "typeID", 0) or 0))
                                    dbw = _read_godma_attr(dt_obj, g_mgr_sp, None, None, "droneBandwidthUsed", 1272)
                                except Exception:
                                    dbw = None
                                finally:
                                    _pop_hygiene_flight_suppress(sup_tid_d)
                            if dbw is not None and dbw >= 0.0:
                                active_bw_known = True
                                active_drones_bw_mb += dbw
                    b = bp.GetBall(bid)
                    b_tid = int(getattr(slim, "typeID", 0) or 0)
                    b_grp = int(getattr(slim, "groupID", 0) or 0)
                    b_xyz_r = _extract_ball_xyz_radius(b)
                    _accumulate_deploy_distances(dep_dists, ego_xyz, b_xyz_r, b_tid, b_grp, b_cat)
                    if anchor_origin is not None:
                        _accumulate_deploy_distances(anchor_dists, anchor_origin, b_xyz_r, b_tid, b_grp, b_cat)
                    dist = _resolve_ball_surface_dist(bp, sid, bid, ball=b, now_sim=now_sim, ego_ball=ego_ball)
                    raw_bname = _resolve_ball_name(slim, bid)
                    ball_entry = {
                        "item_id": bid_int,
                        "type_id": b_tid,
                        "group_id": b_grp,
                        "category_id": b_cat,
                        "name": _safe_str(raw_bname, 128),
                        "distance_m": round(dist, 1),
                        "mode": int(getattr(b, "mode", -1)) if b is not None else -1,
                    }
                    if b_xyz_r is not None and ego_xyz is not None:
                        dx_c = b_xyz_r[0] - ego_xyz[0]
                        dy_c = b_xyz_r[1] - ego_xyz[1]
                        dz_c = b_xyz_r[2] - ego_xyz[2]
                        ball_entry["center_distance_m"] = round(math.sqrt(dx_c * dx_c + dy_c * dy_c + dz_c * dz_c), 1)
                        ball_entry["radius_m"] = round(b_xyz_r[3], 1)
                    if b_cat == 65 or b_tid in (2233, 3962):
                        s_norm = _normalize_structure_record(slim, fallback_sid=bid_int)
                        if s_norm is not None:
                            s_norm["solar_system_id"] = int(sess_dict["solarsystemid"])
                            s_norm["in_space"] = True
                            s_norm["on_grid_ball"] = True
                            if "state" in s_norm:
                                ball_entry["state"] = s_norm["state"]
                            if "state_id" in s_norm:
                                ball_entry["state_id"] = s_norm["state_id"]
                            if "quantum_core_installed" in s_norm:
                                ball_entry["quantum_core_installed"] = s_norm["quantum_core_installed"]
                            if "docking_allowed" in s_norm:
                                ball_entry["dockable"] = s_norm["docking_allowed"]
                            if "acl_denied" in s_norm:
                                ball_entry["acl_denied"] = s_norm["acl_denied"]
                            bp_structures[str(bid_int)] = s_norm
                    if (b is not None and bool(getattr(b, "isCloaked", False))) or bool(getattr(slim, "isCloaked", False)):
                        ball_entry["is_cloaked"] = True
                    if (b is not None and bool(getattr(b, "isTethered", False))) or bool(getattr(slim, "isTethered", False)):
                        ball_entry["is_tethered"] = True
                    if (b is not None and bool(getattr(b, "isInvulnerable", False))) or bool(getattr(slim, "isInvulnerable", False)):
                        ball_entry["is_invulnerable"] = True
                    try:
                        if hasattr(bp, "GetDamageState"):
                            b_ds = bp.GetDamageState(bid_int)
                            if isinstance(b_ds, (tuple, list)) and len(b_ds) >= 3 and b_ds[0] is not None:
                                sh, ar, hu = round(float(b_ds[0]), 3), round(float(b_ds[1]), 3), round(float(b_ds[2]), 3)
                                if sh < 1.0 or ar < 1.0 or hu < 1.0 or bid_int in locked_targets:
                                    ball_entry["damage_state"] = {"shield": sh, "armor": ar, "hull": hu}
                    except Exception:
                        pass
                    nearby.append(ball_entry)
                    nearby_by_id[bid_int] = ball_entry
                ballpark_ready = True
                space_info["active_drones_count"] = active_drones_count
                if active_bw_known:
                    space_info["active_drones_bandwidth_mb"] = round(active_drones_bw_mb, 3)
                nearby.sort(key=lambda x: x["distance_m"])
                stargates = [b for b in nearby if int(b.get("group_id") or 0) == 10][:10]
                stations = [b for b in nearby if int(b.get("category_id") or 0) in (3, 65)][:8]
                depots = [b for b in nearby if int(b.get("group_id") or 0) == 1246][:4]
                locked_balls = [b for b in nearby if int(b.get("item_id") or 0) in locked_set][:12]
                priority = []
                keep_ids = set()
                for b_pri in stargates + stations + depots + locked_balls:
                    bid_pri = b_pri["item_id"]
                    if bid_pri in keep_ids:
                        continue
                    keep_ids.add(bid_pri)
                    priority.append(b_pri)
                priority.sort(key=lambda x: x["distance_m"])
                rem_slots = max(0, 38 - len(priority))
                others = [b for b in nearby if b["item_id"] not in keep_ids][:rem_slots]
                preserved = priority + others
                preserved.sort(key=lambda x: x["distance_m"])
                nearby = preserved
        except Exception:
            ballpark_ready = False
            nearby = []
        space_info["nearby_balls"] = nearby
        space_info["ballpark_ready"] = bool(ballpark_ready)
        if ballpark_ready:
            space_info["ballpark_total_count"] = len(all_ball_ids)
            space_info["ballpark_item_ids"] = all_ball_ids[:500]
            space_info["ballpark_ids_truncated"] = bool(len(all_ball_ids) > 500)
            space_info["nearby_balls_truncated"] = bool(len(all_ball_ids) > len(nearby))
            if dep_dists:
                space_info["deployment_min_distances"] = dep_dists
        if dep_entity_info is not None:
            if anchor_dists:
                dep_entity_info["anchor_min_distances"] = anchor_dists
            space_info["deployment_entity"] = dep_entity_info
        selected_id = None
        active_target_id = None
        try:
            st_svc = getattr(sm, "services", {}).get("stateSvc")
            if st_svc is not None and hasattr(st_svc, "GetExclState"):
                from eve.client.script.parklife import states as _park_states
                selected_id = st_svc.GetExclState(_park_states.selected)
                active_target_id = _coerce_optional_int(st_svc.GetExclState(_park_states.activeTarget))
        except Exception:
            selected_id = None
            active_target_id = None
        if active_target_id is not None and active_target_id > 0:
            space_info["active_target_id"] = active_target_id
        if selected_id is not None:
            try:
                sel_id_i = int(selected_id)
                sel_ball = nearby_by_id.get(sel_id_i)
                space_info["selected_item"] = dict(sel_ball) if sel_ball is not None else {"item_id": sel_id_i}
            except Exception:
                pass
        overview_entries = []
        try:
            uc_ov = _get_uicore()
            reg_ov = getattr(uc_ov, "registry", None) if uc_ov is not None else None
            wins_ov = list(reg_ov.GetWindows() or []) if (reg_ov is not None and hasattr(reg_ov, "GetWindows")) else []
            for ov_w in wins_ov:
                if getattr(ov_w, "destroyed", False) or not _is_visible(ov_w):
                    continue
                if "Overview" not in ov_w.__class__.__name__ and "overview" not in str(getattr(ov_w, "windowID", "") or "").lower():
                    continue
                scroll_ov = getattr(ov_w, "scroll", None)
                if scroll_ov is not None and hasattr(scroll_ov, "GetNodes"):
                    for nd in list(scroll_ov.GetNodes() or [])[:40]:
                        try:
                            bid_ov = getattr(nd, "itemID", None)
                            slim_ov = getattr(nd, "slimItem", None) or getattr(nd, "ball", None)
                            if bid_ov is None and slim_ov is not None:
                                bid_ov = getattr(slim_ov, "itemID", None)
                            bid_int = None
                            if bid_ov is not None:
                                if isinstance(bid_ov, bool):
                                    continue
                                try:
                                    bid_int = int(bid_ov)
                                except (TypeError, ValueError):
                                    continue
                            if slim_ov is None and bid_int is not None:
                                slim_ov = slims_by_id.get(bid_int)
                            nb_ov = nearby_by_id.get(bid_int) if bid_int is not None else None
                            try:
                                gid_ov = int(
                                    (getattr(slim_ov, "groupID", 0) if slim_ov is not None else 0)
                                    or getattr(nd, "groupID", 0)
                                    or (nb_ov.get("group_id") if nb_ov else 0)
                                    or 0
                                )
                            except (TypeError, ValueError):
                                gid_ov = 0
                            try:
                                cid_ov = int(
                                    (getattr(slim_ov, "categoryID", 0) if slim_ov is not None else 0)
                                    or getattr(nd, "categoryID", 0)
                                    or (nb_ov.get("category_id") if nb_ov else 0)
                                    or 0
                                )
                            except (TypeError, ValueError):
                                cid_ov = 0
                            name_ov = _strip_tags(
                                _safe_str(
                                    getattr(nd, "label", "")
                                    or getattr(nd, "name", "")
                                    or (nb_ov.get("name") if nb_ov else "")
                                    or _resolve_ball_name(slim_ov, bid_int if bid_int is not None else bid_ov),
                                    64,
                                )
                            )
                            num_types = _PY_INT_TYPES + (float,)
                            dist_ov = getattr(nd, "distance", None)
                            if not isinstance(dist_ov, num_types) or isinstance(dist_ov, bool):
                                dist_ov = getattr(nd, "rawDistance", None)
                            if not isinstance(dist_ov, num_types) or isinstance(dist_ov, bool):
                                dist_ov = getattr(nd, "surfaceDist", None)
                            if (not isinstance(dist_ov, num_types) or isinstance(dist_ov, bool)) and nb_ov is not None:
                                dist_ov = nb_ov.get("distance_m")
                            dist_val = None
                            if isinstance(dist_ov, num_types) and not isinstance(dist_ov, bool):
                                fdist = float(dist_ov)
                                if not (math.isnan(fdist) or math.isinf(fdist)):
                                    dist_val = round(fdist, 1)
                            if bid_int is not None or name_ov:
                                overview_entries.append({
                                    "item_id": bid_int,
                                    "name": name_ov,
                                    "group_id": gid_ov,
                                    "category_id": cid_ov,
                                    "distance_m": dist_val,
                                })
                        except Exception:
                            _clear_py2_exc()
                            continue
        except Exception:
            pass
        space_info["overview_entries"] = overview_entries[:30]
        space_info["overview_count"] = len(overview_entries)
        resolved_overview = [b for b in overview_entries if int(b.get("group_id") or 0) > 0]
        space_info["celestials_in_overview"] = any(
            int(b.get("group_id") or 0) in (6, 7, 8, 9, 10, 15)
            for b in (resolved_overview or nearby)
        )

    new_flights = [e for e in _FLIGHT_RECORDER if e["seq"] > _LAST_OBSERVED_SEQ]
    _LAST_OBSERVED_SEQ = _FLIGHT_SEQ

    # Snapshot skills & queue state for UI-state expectation verification
    skills_state = {
        "queue_loaded": False,
        "queue_len": None,
        "queue_items": None,
        "total_trained_skills": 0,
        "total_sp": 0.0,
    }
    if has_char:
        try:
            sq_svc = (
                getattr(sm, "services", {}).get("skillqueue")
                or getattr(sm, "services", {}).get("skillQueue")
                or (sm.GetService("skillqueue") if hasattr(sm, "GetService") else None)
            )
            if sq_svc is not None and hasattr(sq_svc, "GetQueue"):
                q = list(sq_svc.GetQueue() or [])
                q_entries = []
                for qitem in q[:50]:
                    tid = getattr(qitem, "trainingTypeID", None)
                    lvl = getattr(qitem, "trainingToLevel", None)
                    if tid is not None:
                        q_entries.append({"type_id": int(tid), "level": int(lvl or 0)})
                skills_state["queue_len"] = len(q)
                skills_state["queue_items"] = q_entries
                skills_state["queue_loaded"] = True
        except Exception:
            pass
        try:
            sk_svc = getattr(sm, "services", {}).get("skills") or (sm.GetService("skills") if hasattr(sm, "GetService") else None)
            if sk_svc is not None and hasattr(sk_svc, "GetSkills"):
                smap = sk_svc.GetSkills() or {}
                skills_state["total_trained_skills"] = len(smap)
                tot_sp = 0.0
                trained_levels = {}
                for stid, srec in smap.items():
                    sp = getattr(srec, "trainedSkillPoints", None) or getattr(srec, "skillPoints", 0.0) or 0.0
                    tot_sp += float(sp)
                    lvl = getattr(srec, "trainedSkillLevel", None)
                    if lvl is None:
                        lvl = getattr(srec, "skillLevel", None)
                    if lvl is None:
                        lvl = getattr(srec, "effectiveSkillLevel", 0)
                    try:
                        trained_levels[str(int(stid))] = int(lvl or 0)
                    except Exception:
                        pass
                skills_state["total_sp"] = round(tot_sp, 1)
                skills_state["trained_skill_levels"] = trained_levels
                skills_state["injected_skill_types"] = sorted(int(k) for k in trained_levels.keys())
                try:
                    g_svc_sk = getattr(sm, "services", {}).get("godma")
                    g_mgr_sk = getattr(g_svc_sk, "stateManager", None) if g_svc_sk is not None else None
                    if g_mgr_sk is not None and hasattr(g_mgr_sk, "GetType"):
                        sk_reqs_map = {}
                        cand_sk_ids = set(skills_state["injected_skill_types"][:40])
                        for qi in (skills_state.get("queue_items") or ()):
                            if qi.get("type_id"):
                                cand_sk_ids.add(int(qi["type_id"]))
                        for stid_r in sorted(cand_sk_ids)[:60]:
                            reqs_r = _read_required_skills_for_source(None, g_mgr_sk, None, None, type_id=stid_r)
                            if reqs_r:
                                sk_reqs_map[str(stid_r)] = reqs_r
                        if sk_reqs_map:
                            skills_state["skill_required_skills"] = sk_reqs_map
                except Exception:
                    pass
        except Exception:
            pass

    wallet_state = {"isk_balance": None}
    if has_char:
        try:
            w_svc = sm.GetService("wallet") if hasattr(sm, "GetService") else getattr(sm, "services", {}).get("wallet")
            if w_svc is not None and hasattr(w_svc, "GetWealth"):
                wallet_state["isk_balance"] = round(float(w_svc.GetWealth() or 0.0), 2)
        except Exception:
            pass

    inventory_state = {
        "hangar_item_count": None,
        "hangar_total_quantity": None,
        "hangar_non_ship_count": None,
        "hangar_non_ship_total_quantity": None,
        "cargo_item_count": None,
        "cargo_total_quantity": None,
        "cargo_capacity_m3": None,
        "cargo_used_m3": None,
        "cargo_free_m3": None,
        "ship_hangar_count": None,
        "ship_hangar_total_quantity": None,
        "hangar_containers_seen": None,
        "quick_filter": None,
        "active_filters": None,
    }
    sess_live = getattr(__builtin__, "session", None)
    has_world_session = _has_live_world_session(sess_live)
    try:
        ic_svc = getattr(sm, "services", {}).get("invCache") if has_world_session else None
        invs = getattr(ic_svc, "inventories", None) if ic_svc is not None else None
        if has_world_session and isinstance(invs, dict):
            invs = _filter_session_safe_inventories(invs, sess_live)
        if has_world_session and isinstance(invs, dict):
            ship_id_i = getattr(sess_live, "shipid", None)
            st_locs = {x for x in (getattr(sess_live, "stationid", None), getattr(sess_live, "structureid", None)) if x}

            def _item_category_id(rec):
                val = rec.get("categoryID") if isinstance(rec, dict) else getattr(rec, "categoryID", None)
                if val is None:
                    tid = rec.get("typeID") if isinstance(rec, dict) else getattr(rec, "typeID", None)
                    if tid is not None:
                        try:
                            import evetypes
                            val = evetypes.GetCategoryID(int(tid))
                        except Exception:
                            val = None
                try:
                    return int(val) if val is not None else None
                except Exception:
                    return None

            def _item_flag_id(rec):
                val = rec.get("flagID") if isinstance(rec, dict) else getattr(rec, "flagID", None)
                if val is None:
                    val = rec.get("flag") if isinstance(rec, dict) else getattr(rec, "flag", None)
                try:
                    return int(val) if val is not None else None
                except Exception:
                    return None

            def _item_id(rec):
                val = rec.get("itemID") if isinstance(rec, dict) else getattr(rec, "itemID", None)
                try:
                    return int(val) if val is not None else None
                except Exception:
                    return None

            def _item_qty(rec):
                raw_st = rec.get("stacksize") if isinstance(rec, dict) else getattr(rec, "stacksize", None)
                if raw_st is not None:
                    try:
                        return max(0, int(raw_st))
                    except Exception:
                        return 1
                raw_q = rec.get("quantity") if isinstance(rec, dict) else getattr(rec, "quantity", None)
                if raw_q is not None:
                    try:
                        qv = int(raw_q)
                        return 1 if qv < 0 else qv
                    except Exception:
                        return 1
                return 1

            explicit_cargo_seen = False
            explicit_cargo_items = []
            unified_cargo_seen = False
            unified_cargo_items = []
            active_ship_full_scanned = False
            hangar_seen = False
            hangar_items = []
            hangar_containers = set()
            station_hangar_seen = False
            station_items_seen = False
            station_deliveries_seen = False
            upwell_deliveries_173_seen = False
            upwell_deliveries_187_seen = False
            deliveries_items = []
            docked_extra_by_loc = {}
            full_scanned_locs = set()
            payload_by_key = {}
            ship_bay_explicit_items = {}
            ship_bay_unified_items = {}
            _SPECIAL_BAY_FLAGS_SET = set([87, 90, 155, 158, 177, 179, 181, 182, 185] + list(range(133, 152)))

            def _item_group_id(rec):
                val = rec.get("groupID") if isinstance(rec, dict) else getattr(rec, "groupID", None)
                if val is None:
                    tid = rec.get("typeID") if isinstance(rec, dict) else getattr(rec, "typeID", None)
                    if tid is not None:
                        try:
                            import evetypes as _inv_evetypes
                            val = _inv_evetypes.GetGroupID(int(tid))
                        except Exception:
                            val = None
                try:
                    return int(val) if val is not None else None
                except Exception:
                    return None

            def _resolve_cached_item_unit_vol(c_item):
                raw_vol = c_item.get("volume") if isinstance(c_item, dict) else getattr(c_item, "volume", None)
                u_vol = _coerce_finite_float(raw_vol)
                if u_vol is None:
                    try:
                        import inventorycommon.util as _inv_util
                        if hasattr(_inv_util, "GetItemVolume"):
                            iv_tot = _coerce_finite_float(_inv_util.GetItemVolume(c_item, 1))
                            if iv_tot is not None and iv_tot >= 0.0:
                                return iv_tot
                    except Exception:
                        pass
                if u_vol is None:
                    c_tid = _coerce_optional_int(
                        c_item.get("typeID") if isinstance(c_item, dict) else getattr(c_item, "typeID", None)
                    )
                    if c_tid is not None:
                        raw_sing = c_item.get("singleton") if isinstance(c_item, dict) else getattr(c_item, "singleton", None)
                        raw_q = c_item.get("quantity") if isinstance(c_item, dict) else getattr(c_item, "quantity", None)
                        raw_st = c_item.get("stacksize") if isinstance(c_item, dict) else getattr(c_item, "stacksize", None)
                        is_sing = bool(raw_sing) or (raw_st is None and (_coerce_optional_int(raw_q) or 0) < 0)
                        try:
                            import evetypes as _cargo_evetypes
                            if not is_sing and hasattr(_cargo_evetypes, "GetPackagedVolume"):
                                u_vol = _coerce_finite_float(_cargo_evetypes.GetPackagedVolume(int(c_tid)))
                            if (u_vol is None or u_vol < 0.0) and hasattr(_cargo_evetypes, "GetVolume"):
                                u_vol = _coerce_finite_float(_cargo_evetypes.GetVolume(int(c_tid)))
                        except Exception:
                            u_vol = None
                return u_vol if (u_vol is not None and u_vol >= 0.0) else None

            for ik, iv in invs.items():
                has_payload, item_vals, listed_flags = _extract_inv_container_payload(iv)
                payload_by_key[ik] = (has_payload, listed_flags)
                if not has_payload:
                    continue
                if isinstance(ik, tuple) and len(ik) >= 1:
                    loc_k = ik[0]
                    flag_k = ik[1] if len(ik) > 1 else None
                elif hasattr(iv, "itemID"):
                    loc_k = getattr(iv, "itemID", None)
                    flag_k = getattr(iv, "flag", None)
                    if flag_k is None:
                        flag_k = getattr(iv, "locationFlag", None)
                else:
                    continue
                if ship_id_i is not None and loc_k == ship_id_i:
                    if flag_k == 5:
                        if listed_flags is not None and None not in listed_flags and 5 not in listed_flags:
                            continue
                        explicit_cargo_seen = True
                        for it in item_vals:
                            if _item_flag_id(it) in (None, 5):
                                explicit_cargo_items.append(it)
                    elif flag_k in _SPECIAL_BAY_FLAGS_SET:
                        if listed_flags is not None and None not in listed_flags and flag_k not in listed_flags:
                            continue
                        ship_bay_explicit_items.setdefault(int(flag_k), []).extend(
                            [it for it in item_vals if _item_flag_id(it) in (None, flag_k)]
                        )
                    elif flag_k is None:
                        if listed_flags is None or None in listed_flags:
                            active_ship_full_scanned = True
                        if listed_flags is None or None in listed_flags or 5 in listed_flags:
                            unified_cargo_seen = True
                            for it in item_vals:
                                if _item_flag_id(it) == 5:
                                    unified_cargo_items.append(it)
                        for b_flag in _SPECIAL_BAY_FLAGS_SET:
                            if listed_flags is not None and None not in listed_flags and b_flag not in listed_flags:
                                continue
                            b_matches = [it for it in item_vals if _item_flag_id(it) == b_flag]
                            if b_matches or (listed_flags is not None and b_flag in listed_flags):
                                ship_bay_unified_items.setdefault(b_flag, []).extend(b_matches)
                elif (loc_k in st_locs or loc_k == 10004) and flag_k in (4, None):
                    if listed_flags is not None and None not in listed_flags and 4 not in listed_flags:
                        continue
                    hangar_seen = True
                    if loc_k == 10004:
                        hangar_containers.add("StationItems")
                        station_items_seen = True
                    if loc_k in st_locs:
                        hangar_containers.add("StationHangar")
                        station_hangar_seen = True
                    for it in item_vals:
                        if flag_k == 4 and _item_flag_id(it) in (None, 4):
                            hangar_items.append(it)
                        elif flag_k is None and _item_flag_id(it) == 4:
                            hangar_items.append(it)
                elif loc_k in st_locs and flag_k in (62, 173, 187):
                    if listed_flags is not None and None not in listed_flags and flag_k not in listed_flags:
                        continue
                    station_id_now = _coerce_optional_int(getattr(sess_live, "stationid", None))
                    structure_id_now = _coerce_optional_int(getattr(sess_live, "structureid", None))
                    if station_id_now and flag_k == 62:
                        station_deliveries_seen = True
                    elif structure_id_now and flag_k == 173:
                        upwell_deliveries_173_seen = True
                    elif structure_id_now and flag_k == 187:
                        upwell_deliveries_187_seen = True
                    for it in item_vals:
                        if _item_flag_id(it) in (None, flag_k):
                            deliveries_items.append(it)
                elif loc_k is not None and loc_k != ship_id_i:
                    docked_extra_by_loc.setdefault(loc_k, []).extend(list(item_vals))
                    if flag_k is None and (listed_flags is None or None in listed_flags):
                        full_scanned_locs.add(loc_k)

            def _dedup_inv_items(raw_list):
                deduped = []
                seen_ids = set()
                for it in raw_list:
                    iid = _item_id(it)
                    if iid is not None:
                        if iid in seen_ids:
                            continue
                        seen_ids.add(iid)
                    deduped.append(it)
                return deduped

            def _aggregate_item_quantities(raw_list):
                qty_map = {}
                for it in raw_list:
                    try:
                        tid = it.get("typeID") if isinstance(it, dict) else getattr(it, "typeID", None)
                        if tid is None or isinstance(tid, bool):
                            continue
                        tk = str(int(tid))
                        qty_map[tk] = qty_map.get(tk, 0) + _item_qty(it)
                    except Exception:
                        continue
                return qty_map

            cargo_list = []
            inventory_state["cargo_seen"] = bool(explicit_cargo_seen or unified_cargo_seen)
            if explicit_cargo_seen:
                cargo_list = _dedup_inv_items(explicit_cargo_items)
                inventory_state["cargo_item_count"] = len(cargo_list)
                inventory_state["cargo_total_quantity"] = sum(_item_qty(it) for it in cargo_list)
                inventory_state["cargo_item_quantities"] = _aggregate_item_quantities(cargo_list)
            elif unified_cargo_seen:
                cargo_list = _dedup_inv_items(unified_cargo_items)
                inventory_state["cargo_item_count"] = len(cargo_list)
                inventory_state["cargo_total_quantity"] = sum(_item_qty(it) for it in cargo_list)
                inventory_state["cargo_item_quantities"] = _aggregate_item_quantities(cargo_list)

            # Collect ship cargo m3 strictly from locally cached, session-safe state (never trigger live invbroker RPCs).
            if ship_id_i is not None and not isinstance(ship_id_i, bool) and not bool(getattr(sess_live, "mutating", False)):
                try:
                    ship_int = int(ship_id_i)
                    cap_m3 = None
                    used_m3 = None
                    for ckey in ((ship_int, 5), (ship_int, None), ship_int):
                        cargo_cont = invs.get(ckey)
                        if cargo_cont is None:
                            continue
                        if ckey in payload_by_key:
                            has_c_payload, c_listed_flags = payload_by_key[ckey]
                        else:
                            has_c_payload, _, c_listed_flags = _extract_inv_container_payload(cargo_cont)
                        if not has_c_payload:
                            continue
                        if c_listed_flags is not None and (None not in c_listed_flags) and (5 not in c_listed_flags):
                            continue
                        get_cap_fn = _get_static_bound_method(cargo_cont, "GetCapacity")
                        if callable(get_cap_fn):
                            sup_tid = _push_hygiene_flight_suppress()
                            cap_info = None
                            try:
                                try:
                                    cap_info = get_cap_fn(5)
                                except TypeError:
                                    cap_info = get_cap_fn()
                                except Exception:
                                    cap_info = None
                            except Exception:
                                cap_info = None
                            finally:
                                _pop_hygiene_flight_suppress(sup_tid)
                            if cap_info is not None:
                                cand_cap = _coerce_finite_float(
                                    cap_info.get("capacity") if isinstance(cap_info, dict) else getattr(cap_info, "capacity", None)
                                )
                                cand_used = _coerce_finite_float(
                                    cap_info.get("used") if isinstance(cap_info, dict) else getattr(cap_info, "used", None)
                                )
                                if cand_cap is not None and cand_used is not None and cand_cap >= 0.0 and cand_used >= 0.0:
                                    cap_m3 = cand_cap
                                    used_m3 = cand_used
                                    break
                    if (cap_m3 is None or used_m3 is None) and (explicit_cargo_seen or unified_cargo_seen):
                        # Pure cached-items fallback: compute capacity via godma attr 38 and used m3 from cached items.
                        if cap_m3 is None:
                            try:
                                g_svc = getattr(sm, "services", {}).get("godma")
                                g_mgr = getattr(g_svc, "stateManager", None) if g_svc is not None else None
                                g_items = getattr(g_mgr, "invItems", None) if g_mgr is not None else None
                                g_ship = g_items.get(ship_int) if isinstance(g_items, dict) else None
                                cdi_svc = getattr(sm, "services", {}).get("clientDogmaIM")
                                d_loc = cdi_svc.GetDogmaLocation() if (cdi_svc is not None and hasattr(cdi_svc, "GetDogmaLocation")) else None
                                ship_cap = _read_godma_attr(g_ship, g_mgr, d_loc, ship_int, "capacity", 38)
                                if ship_cap is not None and ship_cap >= 0.0:
                                    cap_m3 = ship_cap
                            except Exception:
                                pass
                        if used_m3 is None and cap_m3 is not None:
                            calc_used = 0.0
                            vol_ok = True
                            for c_item in cargo_list:
                                qty_f = float(_item_qty(c_item))
                                raw_vol = c_item.get("volume") if isinstance(c_item, dict) else getattr(c_item, "volume", None)
                                u_vol = _coerce_finite_float(raw_vol)
                                if u_vol is None:
                                    try:
                                        import inventorycommon.util as _inv_util
                                        if hasattr(_inv_util, "GetItemVolume"):
                                            iv_tot = _coerce_finite_float(_inv_util.GetItemVolume(c_item, int(qty_f)))
                                            if iv_tot is not None and iv_tot >= 0.0:
                                                calc_used += iv_tot
                                                continue
                                    except Exception:
                                        pass
                                if u_vol is None:
                                    c_tid = _coerce_optional_int(
                                        c_item.get("typeID") if isinstance(c_item, dict) else getattr(c_item, "typeID", None)
                                    )
                                    if c_tid is not None:
                                        raw_sing = c_item.get("singleton") if isinstance(c_item, dict) else getattr(c_item, "singleton", None)
                                        raw_q = c_item.get("quantity") if isinstance(c_item, dict) else getattr(c_item, "quantity", None)
                                        raw_st = c_item.get("stacksize") if isinstance(c_item, dict) else getattr(c_item, "stacksize", None)
                                        is_sing = bool(raw_sing) or (raw_st is None and (_coerce_optional_int(raw_q) or 0) < 0)
                                        try:
                                            import evetypes as _cargo_evetypes
                                            if not is_sing and hasattr(_cargo_evetypes, "GetPackagedVolume"):
                                                u_vol = _coerce_finite_float(_cargo_evetypes.GetPackagedVolume(int(c_tid)))
                                            if (u_vol is None or u_vol < 0.0) and hasattr(_cargo_evetypes, "GetVolume"):
                                                u_vol = _coerce_finite_float(_cargo_evetypes.GetVolume(int(c_tid)))
                                        except Exception:
                                            u_vol = None
                                if u_vol is None or u_vol < 0.0:
                                    vol_ok = False
                                    break
                                calc_used += qty_f * u_vol
                            if vol_ok:
                                used_m3 = calc_used
                    if cap_m3 is not None and used_m3 is not None and cap_m3 >= 0.0 and used_m3 >= 0.0:
                        inventory_state["cargo_capacity_m3"] = round(cap_m3, 3)
                        inventory_state["cargo_used_m3"] = round(used_m3, 3)
                        inventory_state["cargo_free_m3"] = round(max(0.0, cap_m3 - used_m3), 3)

                    def _collect_cached_bay_capacity(bay_flag_i, raw_bay_items, fb_attr_name, fb_attr_id):
                        b_cap = None
                        b_used = None
                        for bkey in ((ship_int, bay_flag_i), (ship_int, None), ship_int):
                            b_cont = invs.get(bkey)
                            if b_cont is None:
                                continue
                            if bkey in payload_by_key:
                                has_bp, b_lflags = payload_by_key[bkey]
                            else:
                                has_bp, _, b_lflags = _extract_inv_container_payload(b_cont)
                            if not has_bp:
                                continue
                            if b_lflags is not None and (None not in b_lflags) and (bay_flag_i not in b_lflags):
                                continue
                            if (
                                bay_flag_i != 5
                                and b_lflags is None
                                and not (isinstance(bkey, tuple) and len(bkey) > 1 and bkey[1] == bay_flag_i)
                                and not any(_item_flag_id(it) == bay_flag_i for it in (raw_bay_items or ()))
                            ):
                                continue
                            b_get_cap = _get_static_bound_method(b_cont, "GetCapacity")
                            if callable(b_get_cap):
                                sup_tb = _push_hygiene_flight_suppress()
                                b_info = None
                                try:
                                    try:
                                        b_info = b_get_cap(bay_flag_i)
                                    except TypeError:
                                        if bay_flag_i == 5 or (isinstance(bkey, tuple) and len(bkey) > 1 and bkey[1] == bay_flag_i):
                                            b_info = b_get_cap()
                                        else:
                                            b_info = None
                                    except Exception:
                                        b_info = None
                                except Exception:
                                    b_info = None
                                finally:
                                    _pop_hygiene_flight_suppress(sup_tb)
                                if b_info is not None:
                                    cc = _coerce_finite_float(
                                        b_info.get("capacity") if isinstance(b_info, dict) else getattr(b_info, "capacity", None)
                                    )
                                    cu = _coerce_finite_float(
                                        b_info.get("used") if isinstance(b_info, dict) else getattr(b_info, "used", None)
                                    )
                                    if cc is not None and cu is not None and cc >= 0.0 and cu >= 0.0:
                                        b_cap = cc
                                        b_used = cu
                                        break
                        if (b_cap is None or b_used is None) and raw_bay_items is not None:
                            if b_cap is None and fb_attr_name and fb_attr_id is not None:
                                try:
                                    g_svc_b = getattr(sm, "services", {}).get("godma")
                                    g_mgr_b = getattr(g_svc_b, "stateManager", None) if g_svc_b is not None else None
                                    g_items_b = getattr(g_mgr_b, "invItems", None) if g_mgr_b is not None else None
                                    g_ship_b = g_items_b.get(ship_int) if isinstance(g_items_b, dict) else None
                                    cdi_b = getattr(sm, "services", {}).get("clientDogmaIM")
                                    d_loc_b = cdi_b.GetDogmaLocation() if (cdi_b is not None and hasattr(cdi_b, "GetDogmaLocation")) else None
                                    sc_b = _read_godma_attr(g_ship_b, g_mgr_b, d_loc_b, ship_int, fb_attr_name, fb_attr_id)
                                    if sc_b is not None and sc_b >= 0.0:
                                        b_cap = sc_b
                                except Exception:
                                    pass
                            if b_used is None and b_cap is not None:
                                cu_sum = 0.0
                                cu_ok = True
                                for b_it in raw_bay_items:
                                    uv = _resolve_cached_item_unit_vol(b_it)
                                    if uv is None:
                                        cu_ok = False
                                        break
                                    cu_sum += float(_item_qty(b_it)) * uv
                                if cu_ok:
                                    b_used = cu_sum
                        return b_cap, b_used

                    drone_seen = (87 in ship_bay_explicit_items) or (87 in ship_bay_unified_items)
                    drone_raw = ship_bay_explicit_items.get(87) if (87 in ship_bay_explicit_items) else ship_bay_unified_items.get(87)
                    drone_list = _dedup_inv_items(drone_raw or [])
                    d_cap, d_used = (
                        _collect_cached_bay_capacity(87, drone_list, "droneCapacity", 283)
                        if drone_seen
                        else (None, None)
                    )
                    if drone_seen or (d_cap is not None and d_used is not None):
                        inventory_state["drone_bay_item_count"] = len(drone_list)
                        inventory_state["drone_bay_item_quantities"] = _aggregate_item_quantities(drone_list)
                    if d_cap is not None and d_used is not None and d_cap >= 0.0 and d_used >= 0.0:
                        inventory_state["drone_bay_capacity_m3"] = round(d_cap, 3)
                        inventory_state["drone_bay_used_m3"] = round(d_used, 3)
                        inventory_state["drone_bay_free_m3"] = round(max(0.0, d_cap - d_used), 3)

                    fuel_bay_seen = (133 in ship_bay_explicit_items) or (133 in ship_bay_unified_items)
                    inventory_state["fuel_bay_seen"] = bool(fuel_bay_seen)
                    if fuel_bay_seen:
                        fb_raw = ship_bay_explicit_items.get(133) if (133 in ship_bay_explicit_items) else ship_bay_unified_items.get(133)
                        fb_list = _dedup_inv_items(fb_raw or [])
                        inventory_state["fuel_bay_item_quantities"] = _aggregate_item_quantities(fb_list)

                    special_bays_out = {}
                    seen_sb_flags = sorted((set(ship_bay_explicit_items.keys()) | set(ship_bay_unified_items.keys())) - set([87]))
                    for sb_flag in seen_sb_flags:
                        sb_raw = ship_bay_explicit_items.get(sb_flag) if sb_flag in ship_bay_explicit_items else ship_bay_unified_items.get(sb_flag)
                        sb_list = _dedup_inv_items(sb_raw or [])
                        if sb_flag == 90:
                            sb_attr = ("shipMaintenanceBayCapacity", 908)
                        elif sb_flag == 155:
                            sb_attr = ("fleetHangarCapacity", 912)
                        elif sb_flag == 133:
                            sb_attr = ("specialFuelBayCapacity", 1549)
                        else:
                            sb_attr = (None, None)
                        sb_cap, sb_used = _collect_cached_bay_capacity(sb_flag, sb_list, sb_attr[0], sb_attr[1])
                        sb_ent = {
                            "flag_id": int(sb_flag),
                            "item_count": len(sb_list),
                            "item_quantities": _aggregate_item_quantities(sb_list),
                        }
                        if sb_cap is not None and sb_used is not None and sb_cap >= 0.0 and sb_used >= 0.0:
                            sb_ent["capacity_m3"] = round(sb_cap, 3)
                            sb_ent["used_m3"] = round(sb_used, 3)
                            sb_ent["free_m3"] = round(max(0.0, sb_cap - sb_used), 3)
                        special_bays_out[str(sb_flag)] = sb_ent
                    if special_bays_out:
                        inventory_state["special_bays"] = special_bays_out
                except Exception:
                    pass

            if hangar_seen:
                hangar_list = _dedup_inv_items(hangar_items)
                non_ship_list = [it for it in hangar_list if _item_category_id(it) != 6]
                ship_list = [it for it in hangar_list if _item_category_id(it) == 6]
                inventory_state["hangar_item_count"] = len(hangar_list)
                inventory_state["hangar_total_quantity"] = sum(_item_qty(it) for it in hangar_list)
                inventory_state["hangar_non_ship_count"] = len(non_ship_list)
                inventory_state["hangar_non_ship_total_quantity"] = sum(_item_qty(it) for it in non_ship_list)
                inventory_state["ship_hangar_count"] = len(ship_list)
                inventory_state["ship_hangar_total_quantity"] = sum(_item_qty(it) for it in ship_list)
                inventory_state["hangar_containers_seen"] = sorted(hangar_containers)
                inventory_state["hangar_item_quantities"] = _aggregate_item_quantities(non_ship_list)
                h_ship_tids = []
                h_ship_gids = []
                for s_it in ship_list:
                    stid_h = _coerce_optional_int(s_it.get("typeID") if isinstance(s_it, dict) else getattr(s_it, "typeID", None))
                    if stid_h is not None and stid_h > 0:
                        h_ship_tids.append(stid_h)
                    sgid_h = _item_group_id(s_it)
                    if sgid_h is not None and sgid_h > 0:
                        h_ship_gids.append(sgid_h)
                inventory_state["hangar_ship_type_ids"] = sorted(set(h_ship_tids))
                inventory_state["hangar_ship_group_ids"] = sorted(set(h_ship_gids))
                inventory_state["hangar_has_corvette"] = bool(237 in h_ship_gids)

            # Bounded item metadata index + nested-container completeness for active ship & docked hangars.
            def _scan_nested_containers(seed_items, include_non_active_ships=False):
                sub_items = []
                has_unscanned = False
                bfs_q = list(seed_items)
                visited = set()
                while bfs_q:
                    chk_it = bfs_q.pop(0)
                    chk_iid = _item_id(chk_it)
                    chk_cat = _item_category_id(chk_it)
                    chk_tid = _coerce_optional_int(
                        chk_it.get("typeID") if isinstance(chk_it, dict) else getattr(chk_it, "typeID", None)
                    )
                    chk_sing = bool(
                        chk_it.get("singleton") if isinstance(chk_it, dict) else getattr(chk_it, "singleton", None)
                    ) or ((_coerce_optional_int(chk_it.get("quantity") if isinstance(chk_it, dict) else getattr(chk_it, "quantity", None)) or 0) < 0)
                    needs_sub = bool(
                        chk_cat == 2
                        or chk_tid in (27, 60)
                        or (include_non_active_ships and chk_cat == 6 and chk_iid != ship_id_i and chk_sing)
                    )
                    if not needs_sub or chk_iid is None:
                        continue
                    if chk_iid in docked_extra_by_loc and chk_iid in full_scanned_locs:
                        if chk_iid not in visited:
                            visited.add(chk_iid)
                            sub_vals = _dedup_inv_items(docked_extra_by_loc[chk_iid])
                            sub_items.extend(sub_vals)
                            bfs_q.extend(sub_vals)
                    else:
                        has_unscanned = True
                return sub_items, has_unscanned

            ship_bay_all_items = []
            for b_fl in sorted(set(ship_bay_explicit_items.keys()) | set(ship_bay_unified_items.keys())):
                ship_bay_all_items.extend(
                    _dedup_inv_items((ship_bay_explicit_items.get(b_fl) or ship_bay_unified_items.get(b_fl) or []))
                )
            active_cargo_seen = bool(explicit_cargo_seen or unified_cargo_seen)
            ship_sub_items, ship_has_unscanned = _scan_nested_containers(
                list(cargo_list) + ship_bay_all_items, include_non_active_ships=True
            )

            docked_sub_items = []
            docked_has_unscanned = False
            if hangar_seen:
                deliv_list = _dedup_inv_items(deliveries_items)
                station_id_chk = _coerce_optional_int(getattr(sess_live, "stationid", None))
                structure_id_chk = _coerce_optional_int(getattr(sess_live, "structureid", None))
                if not station_hangar_seen:
                    docked_has_unscanned = True
                if station_id_chk:
                    if not station_items_seen or not station_deliveries_seen:
                        docked_has_unscanned = True
                elif structure_id_chk:
                    if not (upwell_deliveries_173_seen and upwell_deliveries_187_seen):
                        docked_has_unscanned = True
                else:
                    docked_has_unscanned = True
                corpid_i = _coerce_optional_int(getattr(sess_live, "corpid", None))
                if corpid_i is None or corpid_i >= 2000000:
                    docked_has_unscanned = True
                docked_sub_items, bfs_unscanned = _scan_nested_containers(
                    list(hangar_list) + list(deliv_list), include_non_active_ships=True
                )
                if bfs_unscanned:
                    docked_has_unscanned = True
            else:
                deliv_list = []

            raw_meta_items = list(cargo_list) + ship_bay_all_items + ship_sub_items
            if hangar_seen:
                raw_meta_items.extend(hangar_list)
                raw_meta_items.extend(deliv_list)
                raw_meta_items.extend(docked_sub_items)
            all_meta_items = _dedup_inv_items(raw_meta_items)
            item_meta = {}
            cfg_obj_im = getattr(__builtin__, "cfg", None)
            g_svc_im = getattr(sm, "services", {}).get("godma")
            g_mgr_im = getattr(g_svc_im, "stateManager", None) if g_svc_im is not None else None
            cdi_im = getattr(sm, "services", {}).get("clientDogmaIM")
            d_loc_im = None
            if cdi_im is not None and hasattr(cdi_im, "GetDogmaLocation"):
                try:
                    d_loc_im = cdi_im.GetDogmaLocation()
                except Exception:
                    d_loc_im = None
            for m_it in all_meta_items[:120]:
                miid = _item_id(m_it)
                if miid is None or str(miid) in item_meta:
                    continue
                mtid = _coerce_optional_int(m_it.get("typeID") if isinstance(m_it, dict) else getattr(m_it, "typeID", None))
                mgrp = _item_group_id(m_it)
                mcat = _item_category_id(m_it)
                ment = {
                    "type_id": mtid,
                    "group_id": mgrp,
                    "category_id": mcat,
                    "flag_id": _item_flag_id(m_it),
                    "quantity": _item_qty(m_it),
                }
                mloc = _coerce_optional_int(m_it.get("locationID") if isinstance(m_it, dict) else getattr(m_it, "locationID", None))
                if mloc is not None and mloc > 0:
                    ment["location_id"] = mloc
                cname_val = _extract_structure_field(m_it, "customName", "itemName", "name")
                if not cname_val:
                    evl_rec = _safe_cfg_lookup_value(cfg_obj_im, "evelocations", miid)
                    if evl_rec is not None:
                        cname_val = _extract_structure_field(evl_rec, "locationName", "name")
                if isinstance(cname_val, _TEXT_TYPES) and _safe_str(cname_val, 128).strip():
                    ment["custom_name"] = _safe_str(cname_val, 128).strip()
                if mtid == 60:
                    ment["is_asset_safety_wrap"] = True
                muv = _resolve_cached_item_unit_vol(m_it)
                if muv is not None:
                    ment["unit_volume_m3"] = round(muv, 4)
                mcsize = _read_godma_attr(None, g_mgr_im, d_loc_im, miid, "chargeSize", 128)
                t_obj_im = None
                if mtid is not None and g_mgr_im is not None and hasattr(g_mgr_im, "GetType"):
                    sup_tid_cs = _push_hygiene_flight_suppress()
                    try:
                        t_obj_im = g_mgr_im.GetType(int(mtid))
                        if mcsize is None and t_obj_im is not None:
                            mcsize = _read_godma_attr(t_obj_im, g_mgr_im, None, None, "chargeSize", 128)
                    except Exception:
                        t_obj_im = None
                    finally:
                        _pop_hygiene_flight_suppress(sup_tid_cs)
                if mcsize is not None and mcsize >= 0.0:
                    ment["charge_size"] = int(mcsize)
                _SLOT_EFFECT_TO_RACK = {12: "hi", 13: "med", 11: "low", 2663: "rig", 3772: "sub"}
                _SLOT_NAME_TO_RACK = {"hipower": "hi", "medpower": "med", "lopower": "low", "rigslot": "rig", "subsystem": "sub"}
                slot_rack_val = None
                eff_sources = []
                if t_obj_im is not None:
                    for e_attr in ("effects", "effectIDs", "typeEffects"):
                        raw_es = getattr(t_obj_im, e_attr, None)
                        if isinstance(raw_es, dict):
                            eff_sources.extend(list(raw_es.keys()))
                            eff_sources.extend(list(raw_es.values()))
                        elif isinstance(raw_es, (list, tuple, set, frozenset)):
                            eff_sources.extend(list(raw_es))
                cfg_obj_im = getattr(__builtin__, "cfg", None)
                dgm_te = getattr(cfg_obj_im, "dgmtypeeffects", None) if cfg_obj_im is not None else None
                if mtid is not None and isinstance(dgm_te, dict):
                    raw_te = dgm_te.get(int(mtid)) or dgm_te.get(str(mtid))
                    if isinstance(raw_te, (list, tuple, set, frozenset)):
                        eff_sources.extend(list(raw_te))
                    elif isinstance(raw_te, dict):
                        eff_sources.extend(list(raw_te.keys()))
                        eff_sources.extend(list(raw_te.values()))
                for e_entry in eff_sources:
                    eid_cand = _coerce_optional_int(
                        e_entry if (isinstance(e_entry, _PY_INT_TYPES + (float,)) and not isinstance(e_entry, bool)) else (
                            e_entry.get("effectID") if isinstance(e_entry, dict) else getattr(e_entry, "effectID", None)
                        )
                    )
                    if eid_cand in _SLOT_EFFECT_TO_RACK:
                        slot_rack_val = _SLOT_EFFECT_TO_RACK[eid_cand]
                        break
                    ename_raw = (
                        e_entry
                        if (isinstance(e_entry, str) or type(e_entry).__name__ == "unicode")
                        else (e_entry.get("effectName") if isinstance(e_entry, dict) else getattr(e_entry, "effectName", ""))
                    )
                    ename_cand = _safe_str(ename_raw or "", 64).strip().lower()
                    if ename_cand in _SLOT_NAME_TO_RACK:
                        slot_rack_val = _SLOT_NAME_TO_RACK[ename_cand]
                        break
                if slot_rack_val:
                    ment["slot_rack"] = slot_rack_val
                mreqs = _read_required_skills_for_source(t_obj_im, g_mgr_im, d_loc_im, miid, type_id=mtid)
                if mreqs:
                    ment["required_skills"] = mreqs
                if (mcat in (22, 65)) or (mtid in (2233, 3962)):
                    dih_v = _read_godma_attr(None, g_mgr_im, d_loc_im, miid, "disallowInHighSec", 1970)
                    if dih_v is None and t_obj_im is not None:
                        dih_v = _read_godma_attr(t_obj_im, g_mgr_im, None, None, "disallowInHighSec", 1970)
                    if dih_v is not None:
                        ment["disallow_in_highsec"] = bool(dih_v > 0.0)
                    core_v = _read_godma_attr(None, g_mgr_im, d_loc_im, miid, "requiresDeedTypeID", 3101)
                    if core_v is None and t_obj_im is not None:
                        core_v = _read_godma_attr(t_obj_im, g_mgr_im, None, None, "requiresDeedTypeID", 3101)
                    if core_v is None:
                        core_v = _read_godma_attr(t_obj_im, g_mgr_im, d_loc_im, miid, None, 5701)
                    if core_v is not None:
                        ment["requires_quantum_core"] = bool(core_v > 0.0)
                    elif mtid == 81826 or mgrp == 4744:
                        ment["requires_quantum_core"] = True
                    rsz_v = _read_godma_attr(None, g_mgr_im, d_loc_im, miid, "rigSize", 1547)
                    if rsz_v is None and t_obj_im is not None:
                        rsz_v = _read_godma_attr(t_obj_im, g_mgr_im, None, None, "rigSize", 1547)
                    if rsz_v is not None and rsz_v > 0.0:
                        ment["rig_size"] = int(rsz_v)
                item_meta[str(miid)] = ment
            wrap_ids = set(
                int(k)
                for k, v in item_meta.items()
                if v.get("is_asset_safety_wrap") is True or v.get("type_id") == 60
            )
            if wrap_ids:
                for mk, mv in item_meta.items():
                    cur_pid = _coerce_optional_int(mv.get("location_id"))
                    seen_p = set()
                    while cur_pid is not None and cur_pid not in seen_p:
                        if cur_pid in wrap_ids:
                            mv["in_asset_safety_wrap"] = True
                            break
                        seen_p.add(cur_pid)
                        p_ent = item_meta.get(str(cur_pid))
                        cur_pid = _coerce_optional_int(p_ent.get("location_id")) if isinstance(p_ent, dict) else None
            if item_meta or hangar_seen or active_cargo_seen or active_ship_full_scanned:
                inventory_state["item_metadata_truncated"] = bool(len(all_meta_items) > 120)
                inventory_state["item_metadata_by_id"] = item_meta
                inventory_state["active_ship_inventory_complete"] = bool(
                    active_ship_full_scanned and (not ship_has_unscanned) and (len(all_meta_items) <= 120)
                )
            if hangar_seen:
                inventory_state["station_inventory_complete"] = bool(
                    active_ship_full_scanned
                    and (not ship_has_unscanned)
                    and (not docked_has_unscanned)
                    and (len(all_meta_items) <= 120)
                )
    except Exception:
        pass

    clone_state = {"home_station_id": None, "jump_clone_count": None}
    if has_char:
        try:
            svcs_map = getattr(sm, "services", {}) if sm is not None else {}
            jc_svc = svcs_map.get("jumpCloneSvc") or svcs_map.get("clonejump")
            if jc_svc is not None:
                for attr in ("homeStationID", "_homeStationID", "home_station_id"):
                    hv = getattr(jc_svc, attr, None)
                    if hv:
                        clone_state["home_station_id"] = int(hv)
                        break
                c_state = getattr(jc_svc, "cloneState", None) or getattr(jc_svc, "_cloneState", None)
                if c_state is not None:
                    if clone_state["home_station_id"] is None:
                        hv = (
                            c_state.get("homeStationID")
                            if isinstance(c_state, dict)
                            else getattr(c_state, "homeStationID", None)
                        )
                        if hv:
                            clone_state["home_station_id"] = int(hv)
                    jc_list = (
                        c_state.get("clones")
                        if isinstance(c_state, dict)
                        else getattr(c_state, "clones", None)
                    )
                    if isinstance(jc_list, (list, tuple, dict, set)):
                        clone_state["jump_clone_count"] = len(jc_list)
                if clone_state["jump_clone_count"] is None:
                    for cattr in ("jumpClones", "_jumpClones", "clones", "_clones"):
                        jc_val = getattr(jc_svc, cattr, None)
                        if isinstance(jc_val, (list, tuple, dict, set)):
                            clone_state["jump_clone_count"] = len(jc_val)
                            break
        except Exception:
            pass

    market_state = {"char_orders_count": None}
    if has_char:
        try:
            mq_svc = getattr(sm, "services", {}).get("marketQuote")
            if mq_svc is not None:
                for attr in ("myOrders", "_myOrders", "orders"):
                    val = getattr(mq_svc, attr, None)
                    if isinstance(val, (list, tuple, dict, set)):
                        market_state["char_orders_count"] = len(val)
                        break
        except Exception:
            pass

    bookmarks_state = {"count": None, "names": [], "items": []}
    if has_char:
        try:
            bm_svc = getattr(sm, "services", {}).get("bookmarkSvc")
            if bm_svc is not None:
                bmap = getattr(bm_svc, "bookmarkMap", None)
                if not isinstance(bmap, dict) and hasattr(bm_svc, "GetBookmarks"):
                    bmap = bm_svc.GetBookmarks()
                if isinstance(bmap, dict):
                    bm_items = []
                    for bmid, bm in list(bmap.items())[:200]:
                        bm_memo = _safe_str(getattr(bm, "memo", None) or getattr(bm, "name", "") or "", 128)
                        bm_items.append({"bookmark_id": int(bmid) if str(bmid).isdigit() else str(bmid), "name": bm_memo})
                    bookmarks_state["count"] = len(bmap)
                    bookmarks_state["items"] = bm_items
                    bookmarks_state["names"] = [b["name"] for b in bm_items if b.get("name")]
                    bookmarks_state["truncated"] = bool(len(bmap) > len(bm_items))
        except Exception:
            pass

    autopilot_state = {"active": False, "waypoints": [], "route": [], "route_len": 0}
    if has_char:
        try:
            ap_svc = getattr(sm, "services", {}).get("autoPilot")
            if ap_svc is not None:
                if hasattr(ap_svc, "GetState"):
                    autopilot_state["active"] = bool(ap_svc.GetState())
                elif hasattr(ap_svc, "InAutoPilot"):
                    autopilot_state["active"] = bool(ap_svc.InAutoPilot())
            starmap_svc = getattr(sm, "services", {}).get("starmap")
            if starmap_svc is not None:
                if hasattr(starmap_svc, "GetWaypoints"):
                    wps = list(starmap_svc.GetWaypoints() or [])
                    autopilot_state["waypoints"] = [int(w) for w in wps if str(w).isdigit()]
                if hasattr(starmap_svc, "GetDestinationPath"):
                    path_ids = list(starmap_svc.GetDestinationPath() or [])
                    autopilot_state["route"] = [int(x) for x in path_ids if str(x).isdigit()]
                    autopilot_state["route_len"] = len(autopilot_state["route"])
        except Exception:
            pass

    charsel_state = _inspect_charsel_state(sm)

    client_build = None
    client_version = None
    try:
        boot_obj = getattr(__builtin__, "boot", None)
        if boot_obj is not None:
            b_val = getattr(boot_obj, "build", None)
            v_val = getattr(boot_obj, "version", None)
            client_build = str(b_val) if b_val else None
            client_version = str(v_val) if v_val else None
    except Exception:
        pass

    ui_tree = _inspect_uicore_tree()
    for _win in list(ui_tree.get("open_windows") or []):
        if not isinstance(_win, dict):
            continue
        _w_tok = (
            _to_utf8(_win.get("window_id") or "")
            + " "
            + _to_utf8(_win.get("name") or "")
            + " "
            + _to_utf8(_win.get("cls") or "")
            + " "
            + _to_utf8(_win.get("caption") or "")
        ).lower()
        if "inv" in _w_tok or "cargo" in _w_tok or "hangar" in _w_tok:
            if _win.get("quick_filter") and not inventory_state.get("quick_filter"):
                inventory_state["quick_filter"] = _win["quick_filter"]
            if _win.get("active_filters") and not inventory_state.get("active_filters"):
                inventory_state["active_filters"] = list(_win["active_filters"])
    _uicore_obj = _get_uicore()
    try:
        _hangar_ui = _inspect_hangar_ui_view(_uicore_obj)
        inventory_state.update(_hangar_ui)
    except Exception:
        inventory_state.setdefault("hangar_view_open", False)
        inventory_state.setdefault("hangar_view_window_id", None)
        inventory_state.setdefault("hangar_view_item_count", 0)
        inventory_state.setdefault("hangar_view_quantities", {})
        inventory_state.setdefault("hangar_view_type_ids", [])

    try:
        _mkt_ui = _inspect_market_ui_state(_uicore_obj, sm)
        if isinstance(_mkt_ui, dict):
            market_state.update(_mkt_ui)
            if market_state.get("char_orders_count") is None:
                _mo_ui = _mkt_ui.get("my_orders_ui")
                if isinstance(_mo_ui, dict) and _mo_ui.get("open"):
                    market_state["char_orders_count"] = int(_mo_ui.get("total_count", 0) or 0)
    except Exception:
        pass

    try:
        _wal_ui = _inspect_wallet_ui_state(_uicore_obj)
        if isinstance(_wal_ui, dict):
            wallet_state.update(_wal_ui)
    except Exception:
        pass

    desktop = getattr(_uicore_obj, "desktop", None)
    desktop_info = {
        "width": int(getattr(desktop, "width", 1280) or 1280),
        "height": int(getattr(desktop, "height", 800) or 800),
    }

    try:
        ship_state = _collect_ship_dogma_state(sm, sess_dict, has_world_session)
    except Exception:
        ship_state = {
            "ship_id": _coerce_optional_int(sess_dict.get("shipid")) if isinstance(sess_dict, dict) else None,
            "ship_type_id": None,
            "capacitor_gj": None,
            "max_capacitor_gj": None,
            "capacitor_pct": None,
            "max_target_range_m": None,
            "cpu_output": None,
            "cpu_load": None,
            "power_output": None,
            "power_load": None,
            "warp_scramble_status": None,
            "modules": [],
        }

    timers_state = {
        "session_change_timer_active": None,
        "session_change_remaining_s": None,
        "weapons_timer_active": None,
        "weapons_timer_state": None,
    }
    try:
        now_sim_t = None
        try:
            import blue as _timer_blue
            if hasattr(_timer_blue, "os") and hasattr(_timer_blue.os, "GetSimTime"):
                now_sim_t = int(_timer_blue.os.GetSimTime())
        except Exception:
            now_sim_t = None
        if sess is not None:
            mut_v = bool(getattr(sess, "mutating", 0))
            chg_v = bool(getattr(sess, "changing", None))
            nsc_v = getattr(sess, "nextSessionChange", None)
            nsc_rem = None
            nsc_active = None
            if mut_v or chg_v:
                nsc_active = True
            elif nsc_v is not None and not isinstance(nsc_v, bool):
                try:
                    nsc_int = int(nsc_v)
                    if nsc_int <= 0:
                        nsc_active = False
                        nsc_rem = 0.0
                    elif now_sim_t is not None:
                        if nsc_int > now_sim_t:
                            nsc_active = True
                            nsc_rem = round((nsc_int - now_sim_t) / 10000000.0, 2)
                        else:
                            nsc_active = False
                            nsc_rem = 0.0
                except Exception:
                    pass
            else:
                nsc_active = False
                nsc_rem = 0.0
            if nsc_active is not None:
                timers_state["session_change_timer_active"] = bool(nsc_active)
            if nsc_rem is not None:
                timers_state["session_change_remaining_s"] = nsc_rem
    except Exception:
        pass
    if has_char:
        try:
            cw_svc = (getattr(sm, "services", {}) or {}).get("crimewatchSvc") if sm is not None else None
            if cw_svc is not None:
                wpn_act = None
                wpn_state_val = None
                idle_states = set([0, 100])
                cw_idle_attr = getattr(cw_svc, "weaponsTimerStateIdle", None)
                if cw_idle_attr is not None and not isinstance(cw_idle_attr, bool):
                    try:
                        idle_states.add(int(cw_idle_attr))
                    except Exception:
                        pass
                try:
                    import crimewatch.const as _cw_const
                    const_idle = getattr(_cw_const, "weaponsTimerStateIdle", None)
                    if const_idle is not None and not isinstance(const_idle, bool):
                        idle_states.add(int(const_idle))
                except Exception:
                    pass
                if hasattr(cw_svc, "HaveWeaponsTimer"):
                    try:
                        wpn_act = bool(cw_svc.HaveWeaponsTimer())
                    except Exception:
                        wpn_act = None
                if hasattr(cw_svc, "GetWeaponsTimers"):
                    try:
                        wt_res = cw_svc.GetWeaponsTimers()
                        if isinstance(wt_res, (tuple, list)) and len(wt_res) >= 1:
                            wpn_state_val = wt_res[0]
                            if wpn_act is None and wpn_state_val is not None:
                                try:
                                    wpn_act = int(wpn_state_val) not in idle_states
                                except Exception:
                                    wpn_act = "idle" not in str(wpn_state_val).lower()
                    except Exception:
                        pass
                if wpn_state_val is None:
                    wpn_state_val = getattr(cw_svc, "weaponsTimerState", None)
                if wpn_act is None and wpn_state_val is not None:
                    try:
                        wpn_act = int(wpn_state_val) not in idle_states
                    except Exception:
                        wpn_act = "idle" not in str(wpn_state_val).lower()
                if wpn_act is not None:
                    timers_state["weapons_timer_active"] = bool(wpn_act)
                if wpn_state_val is not None:
                    try:
                        timers_state["weapons_timer_state"] = int(wpn_state_val)
                    except Exception:
                        timers_state["weapons_timer_state"] = _safe_str(wpn_state_val, 32)
                crim_act = None
                if hasattr(cw_svc, "IsCriminal"):
                    try:
                        crim_act = bool(cw_svc.IsCriminal())
                    except Exception:
                        crim_act = None
                if crim_act is None and hasattr(cw_svc, "GetCriminalTimeRemaining"):
                    try:
                        crem = cw_svc.GetCriminalTimeRemaining()
                        if crem is not None and not isinstance(crem, bool):
                            crim_act = float(crem) > 0.0
                    except Exception:
                        crim_act = None
                if crim_act is not None:
                    timers_state["criminal_timer_active"] = bool(crim_act)
            if space_info.get("in_space"):
                ego_lock = bool((space_info.get("ego") or {}).get("lance_caster_lock"))
                sp_svc_t = (getattr(sm, "services", {}) or {}).get("space") if sm is not None else None
                timers_state["lance_firing_lock_active"] = bool(
                    ego_lock or (sp_svc_t is not None and bool(getattr(sp_svc_t, "lanceFiringLockActive", False)))
                )
        except Exception:
            pass

    try:
        structures_state, corp_state = _collect_cached_structures_and_corp_state(sm, sess_dict, bp_structures)
    except Exception:
        _clear_py2_exc()
        fallback_cid = _coerce_optional_int(sess_dict.get("corpid"))
        structures_state = {
            "current_structure_id": _coerce_optional_int(sess_dict.get("structureid")),
            "solar_system_id": _coerce_optional_int(sess_dict.get("solarsystemid") or sess_dict.get("solarsystemid2")),
            "dockable_structures_loaded": False,
            "dockable_structure_ids": [],
            "structures_by_id": dict(bp_structures or {}),
            "xlarge_citadel_ids_in_system": [],
        }
        corp_state = {
            "corp_id": fallback_cid,
            "is_player_corp": _is_player_corp_id(fallback_cid),
        }

    industry_state = _collect_cached_industry_state(sm, sess_dict, has_world_session, skills_state)
    contracts_state = _collect_cached_contracts_state(sm, sess_dict, has_world_session)
    agents_state = _collect_cached_agents_state(sm, sess_dict, has_world_session)
    slash_state = _collect_cached_slash_state(sm)

    return {
        "ts": round(time.time(), 3),
        "client_build": client_build,
        "client_version": client_version,
        "session": sess_dict,
        "active_view": cur_view,
        "current_view": cur_view,
        "is_loading": is_loading,
        "quasar_channel_state": quasar_state,
        "desktop": desktop_info,
        "charsel_state": charsel_state,
        "skills_state": skills_state,
        "wallet_state": wallet_state,
        "inventory_state": inventory_state,
        "ship_state": ship_state,
        "timers_state": timers_state,
        "clone_state": clone_state,
        "market_state": market_state,
        "bookmarks_state": bookmarks_state,
        "autopilot_state": autopilot_state,
        "structures_state": structures_state,
        "corp_state": corp_state,
        "industry_state": industry_state,
        "contracts_state": contracts_state,
        "agents_state": agents_state,
        "slash_state": slash_state,
        "locked_targets": locked_targets,
        "active_target_id": space_info.get("active_target_id"),
        "space": space_info,
        "warp_telemetry": dict(_WARP_TELEMETRY),
        "ui": ui_tree,
        "open_windows": ui_tree.get("open_windows", []),
        "modals": ui_tree.get("modals", []),
        "context_menu": ui_tree.get("context_menu", []),
        "flight_recorder_delta": new_flights[-40:],
    }


def _compute_state_diff(pre, post, scatters, target_item_id=None):
    pre_wins = set(w.get("window_id") or w.get("name") for w in (pre.get("open_windows") or []))
    post_wins = set(w.get("window_id") or w.get("name") for w in (post.get("open_windows") or []))
    wins_opened = sorted(list(post_wins - pre_wins))
    wins_closed = sorted(list(pre_wins - post_wins))
    pre_win_rects = dict(
        ((w.get("window_id") or w.get("name")), (w.get("x"), w.get("y"), w.get("w"), w.get("h"), w.get("minimized")))
        for w in (pre.get("open_windows") or [])
    )
    post_win_rects = dict(
        ((w.get("window_id") or w.get("name")), (w.get("x"), w.get("y"), w.get("w"), w.get("h"), w.get("minimized")))
        for w in (post.get("open_windows") or [])
    )
    windows_moved = pre_win_rects != post_win_rects

    pre_modals = set(m.get("title") or m.get("name") for m in (pre.get("modals") or []))
    post_modals = set(m.get("title") or m.get("name") for m in (post.get("modals") or []))
    modals_appeared = sorted(list(post_modals - pre_modals))

    view_changed = None
    if pre.get("active_view") != post.get("active_view"):
        view_changed = {"from": pre.get("active_view"), "to": post.get("active_view")}

    pre_sess = pre.get("session") or {}
    post_sess = post.get("session") or {}
    pre_sys = pre_sess.get("solarsystemid2") or pre_sess.get("solarsystemid")
    post_sys = post_sess.get("solarsystemid2") or post_sess.get("solarsystemid")
    solar_system_changed = None
    if pre_sys is not None and post_sys is not None and pre_sys != post_sys:
        solar_system_changed = {"from": pre_sys, "to": post_sys}

    pre_sk = pre.get("skills_state") or {}
    post_sk = post.get("skills_state") or {}
    skill_delta = {
        "queue_len_before": pre_sk.get("queue_len", 0),
        "queue_len_after": post_sk.get("queue_len", 0),
        "total_sp_before": pre_sk.get("total_sp", 0.0),
        "total_sp_after": post_sk.get("total_sp", 0.0),
        "trained_skills_before": pre_sk.get("total_trained_skills", 0),
        "trained_skills_after": post_sk.get("total_trained_skills", 0),
        "changed": (
            pre_sk.get("queue_len") != post_sk.get("queue_len")
            or pre_sk.get("total_sp") != post_sk.get("total_sp")
            or pre_sk.get("total_trained_skills") != post_sk.get("total_trained_skills")
            or pre_sk.get("queue_items") != post_sk.get("queue_items")
        ),
    }

    pre_isk = (pre.get("wallet_state") or {}).get("isk_balance")
    post_isk = (post.get("wallet_state") or {}).get("isk_balance")
    isk_delta = None
    if pre_isk is not None and post_isk is not None:
        isk_delta = round(float(post_isk) - float(pre_isk), 2)

    pre_sp = pre.get("space") or {}
    post_sp = post.get("space") or {}
    pre_ego = pre_sp.get("ego") or {}
    post_ego = post_sp.get("ego") or {}
    ship_delta = {
        "in_space_before": bool(pre_sp.get("in_space")),
        "in_space_after": bool(post_sp.get("in_space")),
        "mode_before": pre_ego.get("mode"),
        "mode_after": post_ego.get("mode"),
        "speed_before": pre_ego.get("speed_mps"),
        "speed_after": post_ego.get("speed_mps"),
        "locked_targets_before": len(pre.get("locked_targets") or []),
        "locked_targets_after": len(post.get("locked_targets") or []),
    }
    if target_item_id is not None:
        try:
            tid_int = int(target_item_id)
            for b in pre_sp.get("nearby_balls") or []:
                if int(b.get("item_id") or 0) == tid_int:
                    ship_delta["target_distance_m_before"] = b.get("distance_m")
                    break
            for b in post_sp.get("nearby_balls") or []:
                if int(b.get("item_id") or 0) == tid_int:
                    ship_delta["target_distance_m_after"] = b.get("distance_m")
                    break
        except Exception:
            pass

    pre_click_list = (pre.get("ui") or {}).get("clickable_widgets") or []
    post_click_list = (post.get("ui") or {}).get("clickable_widgets") or []
    pre_click_count = len(pre_click_list)
    post_click_count = len(post_click_list)
    pre_click_set = set(
        (w.get("path"), w.get("label"), w.get("x"), w.get("y"))
        for w in pre_click_list
    )
    post_click_set = set(
        (w.get("path"), w.get("label"), w.get("x"), w.get("y"))
        for w in post_click_list
    )
    widgets_changed = pre_click_set != post_click_set
    pre_menu_count = len(pre.get("context_menu") or [])
    post_menu_count = len(post.get("context_menu") or [])

    scatter_names = [s.get("event") for s in scatters]
    ui_changed = bool(
        wins_opened
        or wins_closed
        or windows_moved
        or modals_appeared
        or view_changed
        or bool(solar_system_changed)
        or skill_delta["changed"]
        or (isk_delta is not None and abs(isk_delta) > 0.001)
        or ship_delta["in_space_before"] != ship_delta["in_space_after"]
        or ship_delta["mode_before"] != ship_delta["mode_after"]
        or ship_delta["locked_targets_before"] != ship_delta["locked_targets_after"]
        or pre_click_count != post_click_count
        or widgets_changed
        or pre_menu_count != post_menu_count
        or len(scatter_names) > 0
    )

    return {
        "ui_changed": ui_changed,
        "windows_opened": wins_opened,
        "windows_closed": wins_closed,
        "modals_appeared": modals_appeared,
        "view_changed": view_changed,
        "solar_system_changed": solar_system_changed,
        "skill_queue_delta": skill_delta,
        "wallet_isk_delta": isk_delta,
        "ship_delta": ship_delta,
        "clickable_widget_count_delta": post_click_count - pre_click_count,
        "context_menu_count_delta": post_menu_count - pre_menu_count,
        "scatters_observed": scatter_names,
    }


_CORE_HUD_PRESERVE_TOKENS = (
    "lobby",
    "l_shipui",
    "shipui",
    "overview",
    "selecteditem",
    "droneview",
    "target",
    "neocom",
    "sidepanel",
    "infopanel",
    "activeitem",
    "stationservice",
)
_CHAT_WINDOW_TOKENS = (
    "chatwindowstack",
    "chatchannel",
    "xmppchat",
    "lscchannel",
    "channelwindow",
)


def _is_explicit_chrome_target(target_norm):
    """Return True only when a normalized action target explicitly names preserved HUD/chat chrome."""
    return bool(
        target_norm
        and any(
            tok == target_norm or (len(target_norm) >= 5 and tok in target_norm)
            for tok in (_CORE_HUD_PRESERVE_TOKENS + _CHAT_WINDOW_TOKENS)
        )
    )


def _is_preserved_chrome_window(w, keep_chat=True):
    if w is None:
        return False
    try:
        wid = _safe_str(getattr(w, "windowID", None) or getattr(w, "name", ""), 64)
        if isinstance(wid, tuple):
            wid = _safe_str(wid[0], 64)
        wname = _safe_str(getattr(w, "name", ""), 64)
        wcls = w.__class__.__name__
        combined = ("%s %s %s" % (wid, wname, wcls)).lower()
        if any(tok in combined for tok in _CORE_HUD_PRESERVE_TOKENS):
            return True
        if keep_chat and any(tok in combined for tok in _CHAT_WINDOW_TOKENS):
            return True
    except Exception:
        return False
    return False


def _cleanup_utility_windows(sm, keep_chat=True):
    """Deterministically close non-core utility windows and secondary views on persona rotation
    while preserving error modals (so BugOracle inspects them), station lobby, ship HUD, Overview,
    SelectedItem, DroneView, Neocom/SidePanel, and (optionally) chat channels."""
    uicore = _get_uicore()
    layers = getattr(uicore, "layer", None) if uicore is not None else None
    reg = getattr(uicore, "registry", None) if uicore is not None else None
    wins = list(reg.GetWindows() or []) if (reg is not None and hasattr(reg, "GetWindows")) else []
    if layers is not None:
        for lname in ("abovemain", "main"):
            lobj = getattr(layers, lname, None)
            for ch in list(getattr(lobj, "children", []) or []):
                if ch not in wins and not getattr(ch, "destroyed", False) and _is_visible(ch):
                    wins.append(ch)

    closed = []
    kept = []
    for w in wins:
        try:
            if getattr(w, "destroyed", False) or not _is_visible(w):
                continue
            wid = _safe_str(getattr(w, "windowID", None) or getattr(w, "name", ""), 64)
            if isinstance(wid, tuple):
                wid = _safe_str(wid[0], 64)
            wname = _safe_str(getattr(w, "name", ""), 64)
            wcls = w.__class__.__name__
            combined = ("%s %s %s" % (wid, wname, wcls)).lower()

            is_mod = bool(
                getattr(w, "isModal", False)
                or "messagebox" in combined
                or "popup" in combined
                or "hybridwindow" in combined
                or getattr(w, "_message_label", None) is not None
                or getattr(w, "msgKey", None) is not None
            )
            if is_mod:
                kept.append(wid or wcls)
                continue
            if _is_preserved_chrome_window(w, keep_chat=keep_chat):
                kept.append(wid or wcls)
                continue

            if hasattr(w, "Close"):
                w.Close()
            elif hasattr(w, "CloseByUser"):
                w.CloseByUser()
            if not getattr(w, "destroyed", False):
                try:
                    from carbonui.control.window import Window as _BaseWindow
                    _BaseWindow.Close(w)
                except Exception:
                    try:
                        w.display = False
                    except Exception:
                        pass
            closed.append(wid or wname or wcls)
        except Exception:
            pass

    closed_sec = None
    try:
        vs = sm.GetService("viewState") if sm is not None else None
        cur_vi = vs.GetCurrentViewInfo() if (vs is not None and hasattr(vs, "GetCurrentViewInfo")) else None
        cur_vname = _safe_str(getattr(cur_vi, "name", ""), 48)
        if cur_vname in (
            "paint_tool",
            "ship_skinr",
            "virtual_goods_store",
            "aurumstore",
            "starmap_new",
            "starmap",
            "systemmap",
            "systemmap_new",
            "planet",
            "shiptree",
            "career_portal",
            "skill_plan",
        ):
            if cur_vname == "skill_plan":
                try:
                    from eve.client.script.ui.skillPlan.skillPlanDockablePanel import SkillPlanDockablePanel
                    SkillPlanDockablePanel.CloseIfOpen()
                except Exception:
                    pass
            try:
                vs.CloseSecondaryView(cur_vname)
            except Exception:
                pass
            cur_vi2 = vs.GetCurrentViewInfo() if hasattr(vs, "GetCurrentViewInfo") else None
            if getattr(cur_vi2, "name", "") == cur_vname and hasattr(vs, "primaryInfo") and getattr(vs, "primaryInfo", None) is not None:
                try:
                    vs.secondaryInfo = None
                except Exception:
                    pass
            closed_sec = cur_vname
    except Exception:
        pass

    try:
        _close_neocom_panels_if_outside(None)
        _close_utilmenu_if_outside(None)
        _close_context_menus_if_outside(None)
        _dismiss_pinned_tooltip_if_outside(None)
    except Exception:
        pass

    return {
        "ok": True,
        "closed_windows": closed,
        "closed_secondary_view": closed_sec,
        "kept_windows": kept,
    }


def _row_field(obj, *names):
    """Read the first non-None field from a dict, KeyVal, or object attribute."""
    if obj is None:
        return None
    for name in names:
        if isinstance(obj, dict) and name in obj:
            val = obj[name]
            if val is not None:
                return val
            continue
        try:
            if hasattr(obj, name):
                val = getattr(obj, name)
                if val is not None:
                    return val
                continue
        except Exception:
            pass
        if hasattr(obj, "__getitem__"):
            try:
                val = obj[name]
                if val is not None:
                    return val
            except Exception:
                pass
    return None


def _push_hygiene_flight_suppress():
    tid = _get_macho_tasklet_id()
    _HYGIENE_FLIGHT_SUPPRESS_DEPTH[tid] = _HYGIENE_FLIGHT_SUPPRESS_DEPTH.get(tid, 0) + 1
    return tid


def _pop_hygiene_flight_suppress(tid):
    rem = _HYGIENE_FLIGHT_SUPPRESS_DEPTH.get(tid, 1) - 1
    if rem <= 0:
        _HYGIENE_FLIGHT_SUPPRESS_DEPTH.pop(tid, None)
    else:
        _HYGIENE_FLIGHT_SUPPRESS_DEPTH[tid] = rem


def _get_live_world_session_and_char(sm):
    sess = getattr(__builtin__, "session", None)
    if sess is None and sm is not None:
        sess = getattr(sm, "session", None)
    if not _has_live_world_session(sess):
        return None, 0
    char_id = _coerce_optional_int(getattr(sess, "charid", None)) or 0
    if char_id <= 0:
        return None, 0
    return sess, char_id


def _is_outstanding_contract_status(status):
    if status is None or isinstance(status, bool):
        return False
    if isinstance(status, _TEXT_TYPES):
        return _coerce_text(status, 32).lower() in ("0", "outstanding")
    try:
        return int(status) == 0
    except Exception:
        return False


def _resolve_contract_proxies(sm):
    """Collect distinct candidate proxies for contractProxy without starting UI services."""
    if sm is None:
        return []
    cands = []
    seen = set()

    def _add(p):
        if p is not None and id(p) not in seen:
            seen.add(id(p))
            cands.append(p)

    services = getattr(sm, "services", None) or {}
    contracts_svc = services.get("contracts")
    if contracts_svc is not None:
        _add(getattr(contracts_svc, "contractProxySvc", None))
    for getter_name in ("ProxySvc", "RemoteSvc"):
        getter = getattr(sm, getter_name, None)
        if callable(getter):
            try:
                _add(getter("contractProxy"))
            except Exception:
                pass
    return cands


def _cleanup_stale_contracts(sm, char_id, cancel_check=None):
    """Delete own personal unbid Outstanding contracts to avoid hitting the L0 slot cap."""
    result = {"deleted_contracts": [], "skipped_contracts": [], "errors": []}
    if callable(cancel_check) and cancel_check():
        return result
    proxies = _resolve_contract_proxies(sm)
    if not proxies:
        return result

    res = None
    active_proxy = None
    last_err = None
    for cand in proxies:
        if callable(cancel_check) and cancel_check():
            return result
        try:
            res = cand.GetContractListForOwner(int(char_id), 0, None, False)
            active_proxy = cand
            break
        except Exception as exc:
            last_err = repr(exc)
    if active_proxy is None:
        if last_err:
            result["errors"].append("GetContractListForOwner failed: %s" % (last_err,))
        return result

    if isinstance(res, (list, tuple)):
        rows = list(res)
    else:
        rows = _row_field(res, "contracts") or []

    for row in rows:
        if callable(cancel_check) and cancel_check():
            return result
        cid = _coerce_optional_int(_row_field(row, "contractID", "contract_id")) or 0
        if cid <= 0:
            continue
        issuer_id = _coerce_optional_int(_row_field(row, "issuerID", "issuer_id"))
        if issuer_id is None:
            result["skipped_contracts"].append({"contract_id": cid, "reason": "missing_issuer"})
            continue
        if issuer_id != int(char_id):
            result["skipped_contracts"].append({"contract_id": cid, "reason": "foreign_issuer"})
            continue
        for_corp = bool(_row_field(row, "forCorp", "for_corp"))
        if for_corp:
            result["skipped_contracts"].append({"contract_id": cid, "reason": "for_corp"})
            continue
        status = _row_field(row, "status")
        if not _is_outstanding_contract_status(status):
            result["skipped_contracts"].append({"contract_id": cid, "reason": "status_%s" % (status,)})
            continue
        bidder_id = _coerce_optional_int(_row_field(row, "currentBidderID", "current_bidder_id")) or 0
        if bidder_id > 0:
            result["skipped_contracts"].append({"contract_id": cid, "reason": "has_bidder"})
            continue
        if callable(cancel_check) and cancel_check():
            return result
        try:
            active_proxy.DeleteContract(int(cid))
            result["deleted_contracts"].append(cid)
        except Exception as exc:
            result["errors"].append("DeleteContract(%d) failed: %r" % (cid, exc))
    return result


def _has_cached_unstacked_cargo(ic_svc, sess, ship_id):
    """Inspect only session-matched locally cached ship cargo entries without remote List() RPCs."""
    invs = getattr(ic_svc, "inventories", None)
    if not isinstance(invs, dict) or ship_id <= 0:
        return False
    keys = ((int(ship_id), 5), (int(ship_id), None), int(ship_id))
    ship_entries = {}
    for key in keys:
        if key in invs and invs[key] is not None:
            ship_entries[key] = invs[key]
    safe_invs = _filter_session_safe_inventories(ship_entries, sess)
    seen_ids = set()
    counts = {}
    _NO_LISTED = object()
    for key in keys:
        iv = safe_invs.get(key)
        if iv is None:
            continue
        has_data, cached_items, listed_flags = _extract_inv_container_payload(iv)
        if not has_data:
            continue
        if listed_flags is not None:
            if listed_flags and (None not in listed_flags) and (5 not in listed_flags):
                continue
            if not listed_flags:
                own_d_iv = _safe_own_dict(iv)
                iv_has_listed = (
                    (own_d_iv is not None and "listed" in own_d_iv)
                    or (_safe_own_slot_attr(iv, "listed", _NO_LISTED) is not _NO_LISTED)
                )
                if iv_has_listed:
                    continue
        for it in cached_items:
            iid = _coerce_optional_int(_row_field(it, "itemID", "item_id"))
            if iid is not None:
                if iid in seen_ids:
                    continue
                seen_ids.add(iid)
            flag_id = _coerce_optional_int(_row_field(it, "flagID", "flag_id"))
            if flag_id is not None and flag_id != 5:
                continue
            singleton_raw = _row_field(it, "singleton")
            if isinstance(singleton_raw, bool):
                if singleton_raw:
                    continue
            else:
                singleton = _coerce_optional_int(singleton_raw)
                if singleton is not None and singleton != 0:
                    continue
            tid = _coerce_optional_int(_row_field(it, "typeID", "type_id")) or 0
            if tid <= 0:
                continue
            counts[tid] = counts.get(tid, 0) + 1
            if counts[tid] >= 2:
                return True
    return False


def _extract_stack_merged_count(stack_res):
    if stack_res is None or isinstance(stack_res, bool):
        return None
    if isinstance(stack_res, _HOOK_INT_TYPES):
        return int(stack_res)
    return _coerce_optional_int(_row_field(stack_res, "mergedCount", "merged_count"))


def _stack_active_inventories(sm, sess, stack_hangar=True, stack_cargo=True, cancel_check=None):
    """Merge duplicate unstacked item stacks in station/structure hangar and active ship cargo."""
    result = {"stacked_targets": [], "errors": []}
    if sm is None or sess is None:
        return result
    if callable(cancel_check) and cancel_check():
        return result
    services = getattr(sm, "services", None) or {}
    ic_svc = services.get("invCache")
    if ic_svc is None and hasattr(sm, "GetService"):
        try:
            ic_svc = sm.GetService("invCache")
        except Exception:
            ic_svc = None
    if ic_svc is None:
        return result

    station_id = _coerce_optional_int(getattr(sess, "stationid", None)) or 0
    structure_id = _coerce_optional_int(getattr(sess, "structureid", None)) or 0
    dock_loc = station_id or structure_id
    ship_id = _coerce_optional_int(getattr(sess, "shipid", None)) or 0

    if stack_hangar and dock_loc > 0:
        if callable(cancel_check) and cancel_check():
            return result
        hangar_inv = None
        if station_id > 0 and hasattr(ic_svc, "GetInventory"):
            try:
                hangar_inv = ic_svc.GetInventory(10004)
            except Exception:
                hangar_inv = None
        if hangar_inv is None and hasattr(ic_svc, "GetInventoryFromId"):
            try:
                hangar_inv = ic_svc.GetInventoryFromId(int(dock_loc))
            except Exception as exc:
                result["errors"].append("GetInventoryFromId(%d) failed: %r" % (dock_loc, exc))
        if hangar_inv is not None and hasattr(hangar_inv, "StackAll") and not (
            callable(cancel_check) and cancel_check()
        ):
            try:
                stack_res = hangar_inv.StackAll(4)
                merged_count = _extract_stack_merged_count(stack_res)
                if merged_count is None or merged_count > 0:
                    result["stacked_targets"].append("hangar:%d" % (dock_loc,))
            except Exception as exc:
                result["errors"].append("hangar StackAll(4) failed: %r" % (exc,))

    if stack_cargo and ship_id > 0 and not _is_ship_currently_warping(sm):
        if callable(cancel_check) and cancel_check():
            return result
        should_stack = (dock_loc > 0) or _has_cached_unstacked_cargo(ic_svc, sess, ship_id)
        if should_stack and hasattr(ic_svc, "GetInventoryFromId"):
            try:
                cargo_inv = ic_svc.GetInventoryFromId(int(ship_id))
                if cargo_inv is not None and hasattr(cargo_inv, "StackAll") and not (
                    callable(cancel_check) and cancel_check()
                ):
                    stack_res = cargo_inv.StackAll(5)
                    merged_count = _extract_stack_merged_count(stack_res)
                    if merged_count is None or merged_count > 0:
                        result["stacked_targets"].append("cargo:%d" % (ship_id,))
            except Exception as exc:
                result["errors"].append("cargo StackAll(5) failed: %r" % (exc,))

    return result


def _cleanup_persona_hygiene(
    sm,
    cleanup_contracts=True,
    stack_hangar=True,
    stack_cargo=True,
    suppress_flight=True,
    cancel_check=None,
):
    """Run idle contract-cap and inventory-stack hygiene without polluting flight recorder."""
    sess, char_id = _get_live_world_session_and_char(sm)
    out = {
        "ok": True,
        "deleted_contracts": [],
        "skipped_contracts": [],
        "stacked_targets": [],
        "errors": [],
    }
    if callable(cancel_check) and cancel_check():
        out["ok"] = False
        out["errors"].append("cleanup_persona_hygiene cancelled before start")
        return out
    if sess is None or char_id <= 0:
        out["skipped"] = "no_world_session"
        return out

    tid = _push_hygiene_flight_suppress() if suppress_flight else None
    try:
        if cleanup_contracts and not (callable(cancel_check) and cancel_check()):
            c_res = _cleanup_stale_contracts(sm, char_id, cancel_check=cancel_check)
            out["deleted_contracts"] = list(c_res.get("deleted_contracts") or [])
            out["skipped_contracts"] = list(c_res.get("skipped_contracts") or [])
            out["errors"].extend(c_res.get("errors") or [])
        if (stack_hangar or stack_cargo) and not (callable(cancel_check) and cancel_check()):
            s_res = _stack_active_inventories(
                sm,
                sess,
                stack_hangar=stack_hangar,
                stack_cargo=stack_cargo,
                cancel_check=cancel_check,
            )
            out["stacked_targets"] = list(s_res.get("stacked_targets") or [])
            out["errors"].extend(s_res.get("errors") or [])
        if (out["deleted_contracts"] or out["stacked_targets"]) and not (
            callable(cancel_check) and cancel_check()
        ):
            try:
                H._sleep_ms(120)
            except Exception:
                pass
        if out["errors"]:
            out["ok"] = False
    finally:
        if tid is not None:
            _pop_hygiene_flight_suppress(tid)
    return out


def _run_bounded_cleanup_tasklet(fn, timeout_label, empty_fallback, timeout_sec=4.0, cancel_flag=None):
    """Run a cleanup helper inside a bounded uthread tasklet with synchronous fallback."""
    try:
        import uthread as _ut_cln
    except ImportError:
        return fn()

    done_cln = [False]
    holder_cln = [None]
    err_cln = [None]

    def _cleanup_worker():
        try:
            holder_cln[0] = fn()
        except Exception as _cexc:
            err_cln[0] = repr(_cexc)
        finally:
            done_cln[0] = True

    def _mark_cancelled():
        if cancel_flag is not None:
            cancel_flag[0] = True

    try:
        _ut_cln.new(_cleanup_worker)
        t_start = time.time()
        while not done_cln[0] and (time.time() - t_start) < float(timeout_sec):
            H._sleep_ms(50)
        if done_cln[0] and isinstance(holder_cln[0], dict):
            return holder_cln[0]
    except Exception as _wexc:
        _mark_cancelled()
        err_cln[0] = err_cln[0] or repr(_wexc)

    if not done_cln[0]:
        _mark_cancelled()
    out = {
        k: (list(v) if isinstance(v, list) else v)
        for k, v in empty_fallback.items()
    }
    out["ok"] = False
    if err_cln[0]:
        out["error"] = err_cln[0]
    else:
        out["error"] = "%s tasklet timed out after %.1fs" % (timeout_label, float(timeout_sec))
    return out


cmd_map = {
    "inventory": "OpenInventory",
    "cargohold": "OpenCargoHoldOfActiveShip",
    "shiphangar": "OpenShipHangar",
    "itemhangar": "OpenHangarFloor",
    "market": "OpenMarket",
    "marketorders": "OpenMarketOrders",
    "multibuy": "OpenMultibuy",
    "charsheet": "OpenCharactersheet",
    "charactersheet": "OpenCharactersheet",
    "character": "OpenCharactersheet",
    "skills": "OpenSkillsWindow",
    "skillqueue": "OpenSkillsWindow",
    "skillswindow": "OpenSkillsWindow",
    "skilltree": "OpenSkillTreeWindow",
    "skillplan": "OpenSkillsWindow",
    "skillplans": "OpenSkillsWindow",
    "nes": "ToggleAurumStore",
    "newedenstore": "ToggleAurumStore",
    "plexstore": "ToggleAurumStore",
    "aurumstore": "ToggleAurumStore",
    "store": "ToggleAurumStore",
    "plexvault": "OpenPlexVault",
    "fitting": "OpenFitting",
    "fittingmgmt": "OpenFittingMgmt",
    "contracts": "OpenContracts",
    "industry": "OpenIndustry",
    "planets": "OpenPlanets",
    "pi": "OpenPlanets",
    "corp": "OpenCorporationPanel",
    "corporation": "OpenCorporationPanel",
    "fleet": "OpenFleet",
    "agency": "OpenAgencyNew",
    "jobboard": "OpenJobBoardWindow",
    "opportunities": "OpenJobBoardWindow",
    "assets": "OpenAssets",
    "wallet": "OpenWallet",
    "mail": "OpenMail",
    "notifications": "OpenNotificationReadingWnd",
    "notification": "OpenNotificationReadingWnd",
    "notificationpanel": "OpenNotificationReadingWnd",
    "map": "CmdToggleMap",
    "solarsystemmap": "CmdToggleSolarSystemMap",
    "dscan": "OpenDirectionalScanner",
    "directionalscanner": "OpenDirectionalScanner",
    "probe": "OpenProbeScanner",
    "probescanner": "OpenProbeScanner",
    "scanner": "OpenProbeScanner",
    "notepad": "OpenNotepad",
    "calculator": "OpenCalculator",
    "calendar": "OpenCalendar",
    "journal": "OpenJournal",
    "agentfinder": "OpenAgencyContentGroup",
    "lpstore": "OpenLpstore",
    "repair": "OpenRepairshop",
    "repairshop": "OpenRepairshop",
    "reprocessing": "OpenReprocessingPlant",
    "reprocessingplant": "OpenReprocessingPlant",
    "miningledger": "OpenLedger",
    "ledger": "OpenLedger",
    "mininghold": "OpenGeneralMiningHoldOfActiveShip",
    "orehold": "OpenGeneralMiningHoldOfActiveShip",
    "mineralhold": "OpenMineralHoldOfActiveShip",
    "moonmining": "OpenMoonMining",
    "insurance": "OpenInsurance",
    "bountyoffice": "OpenBountyOffice",
    "securityoffice": "OpenSecurityOffice",
    "militia": "OpenMilitia",
    "factionalwarfare": "OpenFwWindow",
    "fw": "OpenFwWindow",
    "insurgency": "OpenInsurgencyDashboard",
    "skinr": "OpenShipSKINRWindow",
    "shipskinr": "OpenShipSKINRWindow",
    "painttool": "OpenShipSKINRWindow",
    "structurebrowser": "OpenStructureBrowser",
    "shiptree": "CmdToggleShipTree",
    "isis": "CmdToggleShipTree",
    "aircareerprogram": "OpenAchievementsWindow",
    "acp": "OpenAchievementsWindow",
    "peopleandplaces": "OpenPeopleAndPlaces",
    "people": "OpenPeopleAndPlaces",
    "addressbook": "OpenPeopleAndPlaces",
    "contacts": "OpenPeopleAndPlaces",
    "locations": "OpenLocations",
    "bookmarks": "OpenLocations",
    "compare": "OpenCompare",
    "channels": "OpenChannels",
    "chat": "OpenChannels",
    "help": "OpenHelp",
    "log": "OpenLog",
}

OPEN_WINDOW_GUARDS = {
    "moonmining": "structure_control_only",
    "dscan": "space_only",
    "directionalscanner": "space_only",
    "probe": "space_only",
    "probescanner": "space_only",
    "scanner": "space_only",
    "lpstore": "docked_only",
    "repair": "docked_only",
    "repairshop": "docked_only",
    "reprocessing": "docked_only",
    "reprocessingplant": "docked_only",
    "insurance": "docked_only",
}


OPEN_WINDOW_CMD_MAP = cmd_map

_WINDOW_TARGET_ALIASES = {
    "inventory": ("inventory", "inventoryprimary", "inventorywnd"),
    "cargohold": ("cargohold", "inventory", "activeshipcargo", "shipcargo"),
    "shiphangar": ("shiphangar", "inventory", "stationships"),
    "itemhangar": ("itemhangar", "inventory", "stationitems"),
    "market": ("market", "regionalmarket"),
    "marketorders": ("marketorders", "marketorderswnd", "personalmarketorders"),
    "multibuy": ("multibuy", "multibuywnd"),
    "sellitems": ("sellitems", "sellitemswindow"),
    "marketmodifyaction": ("marketmodifyaction", "marketactionwindow"),
    "charsheet": ("charsheet", "charactersheet"),
    "charactersheet": ("charsheet", "charactersheet"),
    "character": ("charsheet", "charactersheet"),
    "skills": ("skills", "skillplan", "skillplandockablepanel", "skill_plan"),
    "skillqueue": ("skills", "skillqueue", "skillplan", "skillplandockablepanel", "skill_plan"),
    "skillswindow": ("skills", "skillplan", "skillplandockablepanel", "skill_plan"),
    "skillplan": ("skillplan", "skillplandockablepanel", "skills", "skill_plan"),
    "skillplans": ("skillplan", "skillplandockablepanel", "skills", "skill_plan"),
    "skillplanwindow": ("skillplan", "skillplandockablepanel", "skills", "skill_plan"),
    "skilltree": ("skilltree", "skill_tree", "skillplan", "skills"),
    "nes": ("aurumstore", "newedenstore", "virtualgoodsstore", "virtual_goods_store", "nes", "store"),
    "newedenstore": ("aurumstore", "newedenstore", "virtualgoodsstore", "virtual_goods_store", "nes"),
    "plexstore": ("aurumstore", "newedenstore", "virtualgoodsstore", "virtual_goods_store", "nes"),
    "aurumstore": ("aurumstore", "newedenstore", "virtualgoodsstore", "virtual_goods_store", "nes"),
    "store": ("aurumstore", "newedenstore", "virtualgoodsstore", "virtual_goods_store", "nes", "store"),
    "plexvault": ("plexvault", "inventory", "inventoryprimary", "inventorywnd"),
    "fitting": ("fitting", "fittingwindow"),
    "fittingmgmt": ("fittingmgmt", "fittingmanagement"),
    "contracts": ("contracts", "contractswindow"),
    "industry": ("industry", "industrywnd"),
    "planets": ("planets", "planet", "planetary"),
    "pi": ("planets", "planet", "planetary"),
    "corp": ("corp", "corporation"),
    "corporation": ("corp", "corporation"),
    "fleet": ("fleet", "fleetwindow"),
    "agency": ("agency", "agencywnd"),
    "jobboard": ("jobboard", "opportunities"),
    "opportunities": ("jobboard", "opportunities"),
    "assets": ("assets", "assetswindow"),
    "wallet": ("wallet", "walletwindow"),
    "mail": ("mail", "mailwindow"),
    "notifications": ("notification", "notifications", "notificationcenter", "notificationreading"),
    "notification": ("notification", "notifications", "notificationcenter", "notificationreading"),
    "notificationpanel": ("notification", "notifications", "notificationcenter", "notificationreading"),
    "notificationfeed": ("notification", "notifications", "notificationcenter", "notificationreading"),
    "notificationcenter": ("notification", "notifications", "notificationcenter", "notificationreading"),
    "notificationreading": ("notification", "notifications", "notificationcenter", "notificationreading"),
    "map": ("map", "starmap", "starmap_new", "mapbrowser"),
    "solarsystemmap": ("solarsystemmap", "systemmap", "systemmap_new"),
    "dscan": ("dscan", "directionalscanner"),
    "directionalscanner": ("dscan", "directionalscanner"),
    "probe": ("probe", "probescanner", "scanner"),
    "probescanner": ("probe", "probescanner", "scanner"),
    "scanner": ("probe", "probescanner", "scanner"),
    "notepad": ("notepad",),
    "calculator": ("calculator",),
    "calendar": ("calendar",),
    "journal": ("journal",),
    "agentfinder": ("agentfinder", "agency", "agencywnd"),
    "lpstore": ("lpstore", "loyaltypointstore"),
    "repair": ("repair", "repairshop"),
    "repairshop": ("repair", "repairshop"),
    "reprocessing": ("reprocessing", "reprocessingplant"),
    "reprocessingplant": ("reprocessing", "reprocessingplant"),
    "miningledger": ("miningledger", "ledger"),
    "ledger": ("miningledger", "ledger"),
    "mininghold": ("mininghold", "orehold", "inventory"),
    "orehold": ("mininghold", "orehold", "inventory"),
    "mineralhold": ("mineralhold", "inventory"),
    "insurance": ("insurance", "insurancewindow"),
    "bountyoffice": ("bountyoffice", "bounty"),
    "securityoffice": ("securityoffice", "security"),
    "militia": ("militia", "factionalwarfare", "fw"),
    "factionalwarfare": ("factionalwarfare", "factionwarfare", "fw", "militia"),
    "fw": ("factionalwarfare", "factionwarfare", "fw", "militia"),
    "insurgency": ("insurgency", "pirateinsurgency"),
    "skinr": ("skinr", "shipskinr", "ship_skinr", "paint_tool", "painttool"),
    "shipskinr": ("skinr", "shipskinr", "ship_skinr", "paint_tool", "painttool"),
    "painttool": ("skinr", "shipskinr", "ship_skinr", "paint_tool", "painttool"),
    "structurebrowser": ("structurebrowser",),
    "shiptree": ("shiptree", "isis"),
    "isis": ("shiptree", "isis"),
    "aircareerprogram": ("aircareerprogram", "career_portal", "careerportal", "achievements", "achievement"),
    "acp": ("aircareerprogram", "career_portal", "careerportal", "achievements", "achievement"),
    "peopleandplaces": ("peopleandplaces", "people", "addressbook", "contacts"),
    "people": ("people", "peopleandplaces", "addressbook", "contacts"),
    "addressbook": ("addressbook", "contacts", "peopleandplaces", "people"),
    "contacts": ("contacts", "addressbook", "peopleandplaces", "people"),
    "locations": ("locations", "bookmarks"),
    "bookmarks": ("locations", "bookmarks"),
    "compare": ("compare", "typecompare"),
    "channels": ("channels", "channel"),
    "chat": ("channels", "chat"),
    "help": ("help", "helpwindow"),
    "log": ("log", "logger", "logwindow"),
    "info": ("info", "infowindow"),
}


def _normalize_window_tok(val):
    return str(val or "").strip().lower().replace("_", "").replace("-", "").replace(" ", "")


def _window_target_tokens(t_norm):
    base = _WINDOW_TARGET_ALIASES.get(t_norm, (t_norm,) if t_norm else ())
    out = []
    for tok in base:
        nt = _normalize_window_tok(tok)
        if nt and nt not in out:
            out.append(nt)
    return tuple(out)


def _target_matches_window(t_norm, wid, wcap, wcls):
    tokens = _window_target_tokens(t_norm)
    if not tokens:
        return True
    wid_n = _normalize_window_tok(wid)
    wcap_n = _normalize_window_tok(wcap)
    wcls_n = _normalize_window_tok(wcls)
    return any((tok in wid_n or tok in wcap_n or tok in wcls_n) for tok in tokens)


def _target_matches_view(t_norm, view_name):
    if not t_norm or not view_name:
        return False
    vn = _normalize_window_tok(view_name)
    return any((tok in vn or vn in tok) for tok in _window_target_tokens(t_norm))


_PRIMARY_VIEW_NAMES = ("", "hangar", "inflight", "charsel", "station", "login", "intro")


def _current_secondary_view_name(sm):
    if sm is None:
        return ""
    try:
        svcs = getattr(sm, "services", None)
        vs_cur = svcs.get("viewState") if isinstance(svcs, dict) else None
        if vs_cur is None and hasattr(sm, "GetService"):
            vs_cur = sm.GetService("viewState")
        if vs_cur is None:
            return ""
        sec_cur = getattr(vs_cur, "secondaryInfo", None)
        if sec_cur is not None and getattr(sec_cur, "name", None):
            sec_name = _safe_str(getattr(sec_cur, "name", "") or "", 48)
            if sec_name.strip().lower() not in _PRIMARY_VIEW_NAMES:
                return sec_name
        if hasattr(vs_cur, "GetCurrentViewInfo"):
            vi_cur = vs_cur.GetCurrentViewInfo()
            vi_name = _safe_str(getattr(vi_cur, "name", "") or "", 48)
            if vi_name.strip().lower() not in _PRIMARY_VIEW_NAMES:
                return vi_name
    except Exception:
        pass
    return ""


def _find_matching_secondary_or_drawer_container(sm, t_norm):
    if not t_norm:
        return None, None, None
    tokens = _window_target_tokens(t_norm)
    svcs = getattr(sm, "services", {}) if sm is not None else {}
    if any(tok in ("notification", "notifications", "notificationcenter", "notificationreading") for tok in tokens):
        n_ui = svcs.get("notificationUIService") if isinstance(svcs, dict) else None
        if n_ui is None and sm is not None and hasattr(sm, "GetService"):
            try:
                n_ui = sm.GetService("notificationUIService")
            except Exception:
                n_ui = None
        nc = getattr(n_ui, "notificationCenter", None) if n_ui is not None else None
        if nc is not None:
            nc_cont = getattr(nc, "notificationContainer", None) or getattr(nc, "drawer", None) or nc
            if getattr(nc, "isShowingDrawer", False) or (nc_cont is not nc and _is_visible(nc_cont)):
                return nc_cont, "notifications", "drawer"
    if any(tok in ("skills", "skillplan", "skillplandockablepanel", "skillqueue") for tok in tokens):
        try:
            from eve.client.script.ui.skillPlan.skillPlanDockablePanel import SkillPlanDockablePanel
            sp_wnd = SkillPlanDockablePanel.GetIfOpen()
            if sp_wnd is not None and not getattr(sp_wnd, "destroyed", False) and _is_visible(sp_wnd):
                return sp_wnd, "SkillPlanDockablePanel", "dockable_panel"
        except Exception:
            pass
    if any(tok in ("dscan", "directionalscanner", "directionalscannerwindow", "directionalscannerpalette") for tok in tokens):
        ds_kind, ds_cont, _, ds_min = _find_directional_scanner_surface(_get_uicore(), include_minimized=False)
        if ds_cont is not None and not ds_min:
            wid_ds = _safe_str(getattr(ds_cont, "windowID", None) or "directionalScannerWindow", 64)
            return ds_cont, wid_ds, ("embedded_panel" if ds_kind == "embedded" else "window")
    sec_name = _current_secondary_view_name(sm)
    if sec_name and _target_matches_view(t_norm, sec_name):
        vs = svcs.get("viewState") if isinstance(svcs, dict) else None
        if vs is None and sm is not None and hasattr(sm, "GetService"):
            try:
                vs = sm.GetService("viewState")
            except Exception:
                vs = None
        if vs is not None:
            try:
                sec_vi = getattr(vs, "secondaryInfo", None)
                sec_view, sec_layer = _resolve_secondary_view_surface(vs, sec_vi, sec_name_hint=sec_name)
                return (sec_layer or sec_view), sec_name, "secondary_view"
            except Exception:
                pass
    return None, None, None


def get_open_window_cmd_map():
    return dict(cmd_map)


def _click_top_tabs_in_window(target="", max_tabs=6, require_match=False):
    """Click through visible top-level tabs inside the matching (or topmost) open window/panel."""
    uicore = _get_uicore()
    reg = getattr(uicore, "registry", None) if uicore is not None else None
    wins = list(reg.GetWindows() or []) if (reg is not None and hasattr(reg, "GetWindows")) else []
    t_norm = _normalize_window_tok(target)
    is_explicit_chrome = _is_explicit_chrome_target(t_norm)
    chosen = None
    surface_type = "window"
    chosen_id = ""
    for w in reversed(wins):
        if w is None or getattr(w, "destroyed", False) or not _is_visible(w):
            continue
        if not t_norm:
            if not _is_preserved_chrome_window(w, keep_chat=True):
                chosen = w
                break
            continue
        if not is_explicit_chrome and _is_preserved_chrome_window(w, keep_chat=True):
            continue
        wid = _safe_str(getattr(w, "windowID", None) or getattr(w, "name", ""), 64)
        wcap = _strip_tags(_safe_str(getattr(w, "caption", None) or "", 64))
        wcls = w.__class__.__name__
        if _target_matches_window(t_norm, wid, wcap, wcls):
            chosen = w
            break
    if chosen is None and t_norm:
        sm_obj = getattr(__builtin__, "sm", None)
        sec_cont, sec_id, sec_stype = _find_matching_secondary_or_drawer_container(sm_obj, t_norm)
        if sec_id:
            chosen = sec_cont
            chosen_id = sec_id
            surface_type = sec_stype or "secondary_view"
    if chosen is None and not chosen_id and wins and not (require_match and t_norm):
        for w in reversed(wins):
            if w is not None and not getattr(w, "destroyed", False) and _is_visible(w):
                if not is_explicit_chrome and _is_preserved_chrome_window(w, keep_chat=True):
                    continue
                chosen = w
                break
    if chosen is None and not chosen_id:
        return {
            "ok": False,
            "error": "no visible open window found for click_top_tabs (target=%r)" % (target,),
            "tabs_clicked": 0,
            "clicked_tabs": [],
            "window": None,
        }

    if not chosen_id:
        chosen_id = _safe_str(getattr(chosen, "windowID", None) or getattr(chosen, "name", "") or chosen.__class__.__name__, 64)
    seen = set()
    queue = [(chosen, 0)] if chosen is not None else []
    tab_group = None
    while queue and len(seen) < 160:
        node, depth = queue.pop(0)
        if node is None or id(node) in seen or getattr(node, "destroyed", False):
            continue
        seen.add(id(node))
        if node is not chosen and not _is_visible(node):
            continue
        cls_l = node.__class__.__name__.lower()
        if "tabgroup" in cls_l or (hasattr(node, "SelectByIdx") and isinstance(getattr(node, "tabs", None), (list, tuple))):
            tab_group = node
            break
        if depth < 8:
            for ch in list(getattr(node, "children", []) or [])[:30]:
                if id(ch) not in seen:
                    queue.append((ch, depth + 1))

    if tab_group is None:
        return {"ok": True, "tabs_clicked": 0, "clicked_tabs": [], "window": chosen_id, "surface_type": surface_type}

    tabs = list(getattr(tab_group, "tabs", None) or [])
    if not tabs:
        tabs = [
            ch for ch in list(getattr(tab_group, "children", []) or [])
            if ch is not None and not getattr(ch, "destroyed", False) and _is_visible(ch)
        ]
    clicked_tabs = []
    limit = max(1, int(max_tabs or 6))
    for idx, tab in enumerate(tabs[:limit]):
        if tab is None or getattr(tab, "destroyed", False):
            continue
        lbl = _strip_tags(
            _safe_str(
                getattr(tab, "text", None)
                or getattr(tab, "label", None)
                or _extract_widget_label(tab)
                or getattr(tab, "name", "")
                or ("tab_%d" % idx),
                64,
            )
        ).strip()
        try:
            blocked_reason = _preclick_block_reason(tab)
            if blocked_reason:
                rej_err = _click_rejection_error(blocked_reason)
                return {
                    "ok": False,
                    "error": rej_err or blocked_reason,
                    "tabs_clicked": len(clicked_tabs),
                    "clicked_tabs": clicked_tabs,
                    "window": chosen_id,
                }
            tab_click_res = None
            if callable(getattr(tab, "OnClick", None)) or callable(getattr(tab, "on_click", None)):
                tab_click_res = _invoke_widget_click(tab)
            elif hasattr(tab_group, "SelectByIdx"):
                tab_group.SelectByIdx(idx)
            elif callable(getattr(tab, "Select", None)):
                tab.Select()
            else:
                tab_click_res = _invoke_widget_click(tab)
            rej_err = _click_rejection_error(tab_click_res) if tab_click_res is not None else None
            if rej_err:
                return {
                    "ok": False,
                    "error": rej_err,
                    "tabs_clicked": len(clicked_tabs),
                    "clicked_tabs": clicked_tabs,
                    "window": chosen_id,
                }
            H._sleep_ms(120)
            clicked_tabs.append(lbl or ("tab_%d" % idx))
        except Exception as exc:
            return {
                "ok": False,
                "error": "clicking top tab %r in %r raised: %r" % (lbl, chosen_id, exc),
                "tabs_clicked": len(clicked_tabs),
                "clicked_tabs": clicked_tabs,
                "window": chosen_id,
            }
    return {
        "ok": True,
        "tabs_clicked": len(clicked_tabs),
        "clicked_tabs": clicked_tabs,
        "window": chosen_id,
    }


def _find_plex_vault_surface(uicore, opened_vis_ids=None):
    """Locate visible PLEX Vault UI, either standalone or embedded inside InventoryPrimary."""
    reg = getattr(uicore, "registry", None) if uicore is not None else None
    if reg is None or not hasattr(reg, "GetWindows"):
        return None, None
    try:
        wins = list(reg.GetWindows() or [])
    except Exception:
        wins = []
    for rw in reversed(wins):
        if rw is None or getattr(rw, "destroyed", False) or not _is_visible(rw):
            continue
        if _is_preserved_chrome_window(rw, keep_chat=True):
            continue
        wid_s = _safe_str(getattr(rw, "windowID", None) or getattr(rw, "name", ""), 64)
        wcap_s = _strip_tags(_safe_str(getattr(rw, "caption", None) or "", 64))
        wcls_s = rw.__class__.__name__
        if any("plexvault" in _normalize_window_tok(x) for x in (wid_s, wcap_s, wcls_s)):
            return "standalone", rw
        if not _target_matches_window("inventory", wid_s, wcap_s, wcls_s):
            continue
        curr_inv_id = getattr(rw, "currInvID", None)
        if curr_inv_id is not None:
            if "plex" in _safe_str(curr_inv_id, 96).lower():
                return "inventory_embedded", rw
            continue
        inv_cont = getattr(rw, "invCont", None)
        if inv_cont is not None and not getattr(inv_cont, "destroyed", False):
            ic_cls = inv_cont.__class__.__name__.lower()
            ic_name = _safe_str(getattr(inv_cont, "name", ""), 64).lower()
            ic_ctrl = getattr(inv_cont, "invController", None)
            ic_ctrl_cls = ic_ctrl.__class__.__name__.lower() if ic_ctrl is not None else ""
            ic_ctrl_id = ""
            if ic_ctrl is not None and callable(getattr(ic_ctrl, "GetInvID", None)):
                try:
                    ic_ctrl_id = _safe_str(ic_ctrl.GetInvID(), 96).lower()
                except Exception:
                    ic_ctrl_id = ""
            if any("plex" in tok for tok in (ic_cls, ic_name, ic_ctrl_cls, ic_ctrl_id)):
                return "inventory_embedded", rw
            # Restrict BFS strictly to the active invCont subtree (never the full Inventory
            # window/sidebar) and only match PLEX Vault container/action tokens (not PlexItem).
            seen = set()
            q = [(inv_cont, 0)]
            while q and len(seen) < 60:
                nd, depth = q.pop(0)
                if nd is None or id(nd) in seen or getattr(nd, "destroyed", False):
                    continue
                seen.add(id(nd))
                if nd is not inv_cont and not _is_visible(nd):
                    continue
                nd_cls = nd.__class__.__name__.lower()
                nd_name = _safe_str(getattr(nd, "name", ""), 64).lower()
                if any(tok in nd_cls or tok in nd_name for tok in ("plexvault", "plexaction")):
                    return "inventory_embedded", rw
                if depth < 6:
                    for ch in list(getattr(nd, "children", []) or [])[:20]:
                        if id(ch) not in seen:
                            q.append((ch, depth + 1))
            continue
    return None, None


def _is_list_group_open(sr_node):
    if sr_node is None:
        return False
    if isinstance(sr_node, dict):
        return bool(sr_node.get("open", False))
    val = getattr(sr_node, "open", None)
    if val is not None:
        return bool(val)
    get_fn = getattr(sr_node, "get", None)
    if callable(get_fn):
        try:
            return bool(get_fn("open", False))
        except Exception:
            pass
    return False


def _resolve_list_group_widget(node):
    """Walk up to 4 ancestors from node to locate an enclosing ListGroup widget and its sr.node."""
    cur = node
    for _ in range(4):
        if cur is None:
            break
        sr = getattr(cur, "sr", None)
        sr_node = getattr(sr, "node", None) if sr is not None else None
        cls_l = cur.__class__.__name__.lower()
        has_sub_fn = bool(
            sr_node is not None
            and (
                callable(sr_node.get("GetSubContent") if isinstance(sr_node, dict) else getattr(sr_node, "GetSubContent", None))
                or (isinstance(sr_node, dict) and "open" in sr_node)
                or hasattr(sr_node, "open")
            )
        )
        if sr_node is not None and (
            "listgroup" in cls_l
            or "foldergroup" in cls_l
            or callable(getattr(cur, "Toggle", None))
            or has_sub_fn
        ):
            return cur, sr_node
        cur = getattr(cur, "parent", None)
    return None, None


def _get_scroll_node_field(node_obj, key, default=None):
    if node_obj is None:
        return default
    if isinstance(node_obj, dict):
        return node_obj.get(key, default)
    val = getattr(node_obj, key, None)
    if val is not None:
        return val
    get_fn = getattr(node_obj, "get", None)
    if callable(get_fn):
        try:
            return get_fn(key, default)
        except Exception:
            pass
    return default


def _list_group_click_rejection(click_res):
    err = _click_rejection_error(click_res)
    if err:
        return err
    s = str(click_res or "")
    if s == "noop" or s.startswith(("disabled_widget(", "disabled_selected_item_button(")):
        return "ListGroup expansion rejected (%s)" % (s,)
    return ""


def _list_group_child_key(c_node):
    c_id = _get_scroll_node_field(c_node, "id", None)
    if c_id is not None:
        try:
            hash(c_id)
            return ("id", c_id)
        except Exception:
            return ("id_repr", repr(c_id))
    return ("obj", id(c_node))


def _expand_list_group_widget(lg_widget, sr_node, expand_children=False):
    """Idempotently expand a ListGroup (and optionally collapsed child ListGroups in the same scroll)."""
    blocked_reason = _preclick_block_reason(lg_widget)
    if blocked_reason:
        return {"ok": False, "error": _click_rejection_error(blocked_reason) or blocked_reason, "clicked_widget": blocked_reason}
    expanded_groups = []
    failed_children = []
    already_expanded = _is_list_group_open(sr_node)
    click_res = "already_expanded"
    if not already_expanded:
        if getattr(lg_widget, "enabled", None) is False:
            dis_res = _disabled_widget_result(lg_widget)
            return {"ok": False, "error": _list_group_click_rejection(dis_res), "clicked_widget": dis_res}
        click_res = _invoke_widget_click(lg_widget)
        click_err = _click_rejection_error(click_res)
        if click_err:
            return {"ok": False, "error": click_err, "clicked_widget": click_res}
        click_str = str(click_res or "")
        if click_str.startswith(("disabled_widget(", "disabled_selected_item_button(")):
            return {"ok": False, "error": _list_group_click_rejection(click_res), "clicked_widget": click_res}
        if not _is_list_group_open(sr_node) and callable(getattr(lg_widget, "Toggle", None)):
            lg_widget.Toggle()
            click_res = "Toggle(%s)" % (_safe_str(getattr(lg_widget, "name", "") or lg_widget.__class__.__name__, 48),)
        elif click_str == "noop":
            return {"ok": False, "error": _list_group_click_rejection(click_res), "clicked_widget": click_res}
        H._sleep_ms(200)
        lbl = _extract_widget_label(lg_widget) or _safe_str(_get_scroll_node_field(sr_node, "label", ""), 64)
        if not _is_list_group_open(sr_node):
            return {
                "ok": False,
                "error": "ListGroup %r remained collapsed after expansion attempt (%s)" % (lbl or "group", click_res),
                "clicked_widget": click_res,
                "already_expanded": False,
                "expanded_groups": expanded_groups,
            }
        expanded_groups.append(lbl or "group")

    if expand_children:
        scroll = _get_scroll_node_field(sr_node, "scroll", None)
        if scroll is not None and callable(getattr(scroll, "GetNodes", None)):
            parent_sub = int(_get_scroll_node_field(sr_node, "sublevel", 0) or 0)
            parent_id = _get_scroll_node_field(sr_node, "id", None)
            uic = _get_uicore()
            reg = getattr(uic, "registry", None) if uic is not None else None
            attempted_child_keys = set()
            open_children_seen = 0
            for _ in range(8):
                try:
                    nodes = list(scroll.GetNodes() or [])
                except Exception:
                    break
                parent_idx = -1
                for i_n, n_obj in enumerate(nodes):
                    if n_obj is sr_node:
                        parent_idx = i_n
                        break
                if parent_idx < 0 and parent_id is not None:
                    for i_n, n_obj in enumerate(nodes):
                        if _get_scroll_node_field(n_obj, "id", None) == parent_id:
                            parent_idx = i_n
                            break
                if parent_idx < 0:
                    break
                expanded_any = False
                for c_idx in range(parent_idx + 1, len(nodes)):
                    c_node = nodes[c_idx]
                    c_sub = int(_get_scroll_node_field(c_node, "sublevel", 0) or 0)
                    if c_sub <= parent_sub:
                        break
                    if c_sub > parent_sub + 2:
                        continue
                    c_panel = _get_scroll_node_field(c_node, "panel", None)
                    c_has_sub = callable(_get_scroll_node_field(c_node, "GetSubContent", None))
                    c_panel_is_group = bool(
                        c_panel is not None
                        and not getattr(c_panel, "destroyed", False)
                        and (
                            callable(getattr(c_panel, "Toggle", None))
                            or "listgroup" in c_panel.__class__.__name__.lower()
                            or "foldergroup" in c_panel.__class__.__name__.lower()
                        )
                    )
                    if not (c_has_sub or c_panel_is_group):
                        continue
                    if _is_list_group_open(c_node):
                        open_children_seen += 1
                        continue
                    c_key = _list_group_child_key(c_node)
                    if c_key in attempted_child_keys:
                        continue
                    attempted_child_keys.add(c_key)
                    c_lbl = _strip_tags(_safe_str(_get_scroll_node_field(c_node, "label", ""), 64)).strip() or ("subgroup_%d" % c_idx)
                    if (c_panel is None or getattr(c_panel, "destroyed", False)) and callable(getattr(scroll, "ShowNodeIdx", None)):
                        try:
                            scroll.ShowNodeIdx(c_idx)
                            H._sleep_ms(100)
                        except Exception:
                            pass
                        c_panel = _get_scroll_node_field(c_node, "panel", None)
                        if _is_list_group_open(c_node):
                            open_children_seen += 1
                            continue
                    if c_panel is not None and not getattr(c_panel, "destroyed", False):
                        if getattr(c_panel, "enabled", None) is False:
                            failed_children.append(c_lbl)
                            continue
                        c_click = _invoke_widget_click(c_panel)
                        c_err = _click_rejection_error(c_click)
                        if c_err:
                            return {
                                "ok": False,
                                "error": c_err,
                                "clicked_widget": c_click,
                                "expanded_groups": expanded_groups,
                                "failed_children": failed_children,
                            }
                        c_click_str = str(c_click or "")
                        if c_click_str.startswith(("disabled_widget(", "disabled_selected_item_button(")):
                            failed_children.append(c_lbl)
                            continue
                        if not _is_list_group_open(c_node) and callable(getattr(c_panel, "Toggle", None)):
                            c_panel.Toggle()
                    elif callable(getattr(scroll, "PrepareSubContent", None)):
                        if isinstance(c_node, dict):
                            c_node["open"] = True
                        else:
                            setattr(c_node, "open", True)
                        c_id = _get_scroll_node_field(c_node, "id", None)
                        if c_id is not None and reg is not None and callable(getattr(reg, "SetListGroupOpenState", None)):
                            try:
                                reg.SetListGroupOpenState(c_id, True)
                            except Exception:
                                pass
                        scroll.PrepareSubContent(c_node)
                    else:
                        failed_children.append(c_lbl)
                        continue
                    H._sleep_ms(200)
                    if _is_list_group_open(c_node):
                        expanded_groups.append(c_lbl)
                        open_children_seen += 1
                        expanded_any = True
                        break
                    failed_children.append(c_lbl)
                if not expanded_any:
                    break
            if failed_children and open_children_seen == 0:
                return {
                    "ok": False,
                    "error": "failed to expand child ListGroup(s): %s" % (", ".join(failed_children),),
                    "clicked_widget": click_res,
                    "already_expanded": already_expanded,
                    "expanded_groups": expanded_groups,
                    "failed_children": failed_children,
                }
    out_res = {
        "ok": True,
        "clicked_widget": click_res,
        "already_expanded": already_expanded,
        "expanded_groups": expanded_groups,
    }
    if failed_children:
        out_res["failed_children"] = failed_children
    return out_res


_SHIP_SPECIAL_HOLD_SPECS = {
    "OpenGeneralMiningHoldOfActiveShip": (
        ("generalMiningHoldCapacity", "specialOreHoldCapacity"),
        1556,
        "General Mining Hold",
    ),
    "OpenMineralHoldOfActiveShip": (
        ("specialMineralHoldCapacity",),
        1558,
        "Mineral Hold",
    ),
}


def _active_ship_special_hold_status(sm, mname):
    """Return (has_hold_or_None, ship_type_id_or_None, hold_label_or_None) for ship-hold commands.

    Returns has_hold=None whenever active ship or dogma attributes cannot be positively resolved
    so callers always fail closed on missing/broken dogma state.
    """
    spec = _SHIP_SPECIAL_HOLD_SPECS.get(mname)
    if spec is None:
        return (None, None, None)
    attr_names, attr_id, hold_label = spec
    sess = getattr(__builtin__, "session", None)
    ship_id = _coerce_optional_int(getattr(sess, "shipid", None)) if sess is not None else None
    if ship_id is None or ship_id <= 0 or sm is None:
        return (None, None, hold_label)

    services = getattr(sm, "services", None) or {}
    godma = services.get("godma")
    if godma is None and hasattr(sm, "GetService"):
        try:
            godma = sm.GetService("godma")
        except Exception:
            godma = None
    state_mgr = getattr(godma, "stateManager", None) if godma is not None else None
    inv_items = getattr(state_mgr, "invItems", None) if state_mgr is not None else None

    dogma_loc = None
    cdi = services.get("clientDogmaIM")
    if cdi is None and hasattr(sm, "GetService"):
        try:
            cdi = sm.GetService("clientDogmaIM")
        except Exception:
            cdi = None
    if cdi is not None and hasattr(cdi, "GetDogmaLocation"):
        try:
            dogma_loc = cdi.GetDogmaLocation()
        except Exception:
            dogma_loc = None

    ship_item = inv_items.get(ship_id) if isinstance(inv_items, dict) else None
    ship_type_id = _coerce_optional_int(getattr(ship_item, "typeID", None)) if ship_item is not None else None
    if (ship_type_id is None or ship_type_id <= 0) and dogma_loc is not None:
        try:
            d_items = getattr(dogma_loc, "dogmaItems", None)
            d_ship = d_items.get(ship_id) if isinstance(d_items, dict) else None
            if d_ship is None and hasattr(dogma_loc, "GetDogmaItem"):
                d_ship = dogma_loc.GetDogmaItem(ship_id)
            if d_ship is not None:
                ship_type_id = _coerce_optional_int(getattr(d_ship, "typeID", None))
                if ship_item is None:
                    ship_item = d_ship
        except Exception:
            pass
    if (ship_type_id is None or ship_type_id <= 0) and services.get("michelle") is not None:
        try:
            mic = services.get("michelle")
            bp = mic.GetBallpark() if hasattr(mic, "GetBallpark") else None
            sb = bp.GetBall(ship_id) if (bp is not None and hasattr(bp, "GetBall")) else None
            if sb is not None:
                ship_type_id = _coerce_optional_int(getattr(sb, "typeID", None))
            if (ship_type_id is None or ship_type_id <= 0) and bp is not None:
                slims = getattr(bp, "slimItems", None)
                slim_s = slims.get(ship_id) if hasattr(slims, "get") else None
                if slim_s is not None:
                    ship_type_id = _coerce_optional_int(getattr(slim_s, "typeID", None))
                    if ship_item is None:
                        ship_item = slim_s
        except Exception:
            pass

    st_obj = None
    if ship_type_id is not None and ship_type_id > 0 and state_mgr is not None and hasattr(state_mgr, "GetType"):
        sup_ht = _push_hygiene_flight_suppress()
        try:
            st_obj = state_mgr.GetType(int(ship_type_id))
        except Exception:
            st_obj = None
        finally:
            _pop_hygiene_flight_suppress(sup_ht)

    cap_val = None
    for aname in attr_names:
        cand = _read_godma_attr(ship_item, state_mgr, dogma_loc, ship_id, aname, attr_id)
        if cand is not None:
            cap_val = cand
            break
    if cap_val is None and st_obj is not None:
        for aname in attr_names:
            cand = _read_godma_attr(st_obj, state_mgr, None, None, aname, attr_id)
            if cand is not None:
                cap_val = cand
                break
    if cap_val is None and ship_type_id is not None and ship_type_id > 0 and dogma_loc is not None:
        d_static = getattr(dogma_loc, "dogmaStaticMgr", None)
        if d_static is not None:
            for meth_s in ("GetTypeAttribute2", "GetTypeAttribute"):
                fn_s = getattr(d_static, meth_s, None)
                if callable(fn_s):
                    try:
                        cand = _coerce_finite_float(fn_s(int(ship_type_id), attr_id))
                        if cand is not None:
                            cap_val = cand
                            break
                    except Exception:
                        pass

    if cap_val is None:
        return (None, ship_type_id, hold_label)
    return (bool(cap_val > 0.0), ship_type_id, hold_label)


def _open_client_window(sm, target, require_open=False, allow_missing_ship_hold=False):
    uicore = _get_uicore()
    layers = getattr(uicore, "layer", None) if uicore is not None else None
    menu_layer = getattr(layers, "menu", None) if layers is not None else None
    if menu_layer is not None:
        try:
            for mv in list(getattr(menu_layer, "children", []) or []):
                if hasattr(mv, "CloseMenu"):
                    mv.CloseMenu()
                elif hasattr(mv, "Close"):
                    mv.Close()
            if hasattr(menu_layer, "Flush"):
                menu_layer.Flush()
        except Exception:
            pass
    cmd_svc = getattr(uicore, "cmd", None) if uicore is not None else None
    if cmd_svc is None:
        try:
            cmd_svc = sm.GetService("cmd")
        except Exception:
            cmd_svc = None

    raw_target = str(target or "").strip()
    t = _normalize_window_tok(raw_target)
    reg = getattr(uicore, "registry", None) if uicore is not None else None

    def _current_sec_view():
        return _current_secondary_view_name(sm)

    pre_sec_view = _current_sec_view()

    def _verify_matching_surface_open(pre_sec_view="", opened_vis_ids=None):
        post_sec_view = _current_sec_view()
        if post_sec_view and (
            (t and _target_matches_view(t, post_sec_view))
            or post_sec_view != pre_sec_view
        ):
            return True
        if opened_vis_ids:
            return True
        sec_cont, sec_id, _ = _find_matching_secondary_or_drawer_container(sm, t)
        if sec_id and (sec_cont is None or _is_visible(sec_cont) or sec_id == "notifications"):
            return True
        if reg is not None and hasattr(reg, "GetWindows"):
            is_explicit_chrome = _is_explicit_chrome_target(t)
            try:
                for rw in list(reg.GetWindows() or []):
                    if rw is None or getattr(rw, "destroyed", False) or not _is_visible(rw):
                        continue
                    if not is_explicit_chrome and _is_preserved_chrome_window(rw, keep_chat=True):
                        continue
                    wid_s = _safe_str(getattr(rw, "windowID", None) or getattr(rw, "name", ""), 64)
                    wcap_s = _strip_tags(_safe_str(getattr(rw, "caption", None) or "", 64))
                    wcls_s = rw.__class__.__name__
                    if t and _target_matches_window(t, wid_s, wcap_s, wcls_s):
                        return True
            except Exception:
                pass
        return False

    if t in ("skills", "skillqueue", "skillswindow", "skillplan", "skillplans", "skillplanwindow"):
        try:
            sp_svc = sm.GetService("skillPlanSvc")
            if hasattr(sp_svc, "GetAllPersonal"):
                sp_svc.GetAllPersonal()
            from eve.client.script.ui.skillPlan.skillPlanDockablePanel import SkillPlanDockablePanel
            wnd = SkillPlanDockablePanel.Open()
            if wnd is not None and hasattr(wnd, "IsMinimized") and wnd.IsMinimized() and hasattr(wnd, "Maximize"):
                wnd.Maximize()
            H._sleep_ms(500)
            if wnd is None:
                wnd = SkillPlanDockablePanel.GetIfOpen()
            sp_visible = bool(wnd is not None and not getattr(wnd, "destroyed", False) and _is_visible(wnd))
            if require_open and not sp_visible and not _verify_matching_surface_open(pre_sec_view=pre_sec_view):
                return {
                    "ok": False,
                    "error": "open_window %r produced no visible SkillPlanDockablePanel" % (raw_target,),
                }
            return {"ok": True, "opened_via": "SkillPlanDockablePanel.Open"}
        except Exception:
            pass

    if t in ("notifications", "notification", "notificationpanel", "notificationfeed", "notificationcenter", "notificationreading"):
        svcs = getattr(sm, "services", {}) if sm is not None else {}
        n_ui = svcs.get("notificationUIService")
        if n_ui is None and sm is not None and hasattr(sm, "GetService"):
            try:
                n_ui = sm.GetService("notificationUIService")
            except Exception:
                n_ui = None
        if n_ui is not None:
            try:
                nc = getattr(n_ui, "notificationCenter", None)
                if nc is None and hasattr(n_ui, "_ConstructNotificationCenter"):
                    n_ui._ConstructNotificationCenter()
                    nc = getattr(n_ui, "notificationCenter", None)
                if nc is not None:
                    already_showing = bool(getattr(nc, "isShowingDrawer", False))
                    if not already_showing and hasattr(nc, "OpenDrawer"):
                        nc.OpenDrawer()
                        H._sleep_ms(500)
                    nc_cont = getattr(nc, "notificationContainer", None) or getattr(nc, "drawer", None)
                    drawer_open = bool(getattr(nc, "isShowingDrawer", False) or (nc_cont is not None and _is_visible(nc_cont)))
                    if drawer_open or not require_open:
                        via_n = (
                            "notificationUIService.notificationCenter (already open)"
                            if already_showing
                            else "notificationUIService.notificationCenter.OpenDrawer"
                        )
                        return {"ok": True, "opened_via": via_n}
            except Exception:
                pass
        n_svc = svcs.get("notificationSvc")
        if n_svc is None and sm is not None and hasattr(sm, "GetService"):
            try:
                n_svc = sm.GetService("notificationSvc")
            except Exception:
                n_svc = None
        if n_svc is not None:
            try:
                if hasattr(n_svc, "GetAllFormattedNotifications"):
                    n_svc.GetAllFormattedNotifications()
                if hasattr(n_svc, "OpenNotificationReadingWnd"):
                    n_svc.OpenNotificationReadingWnd()
                    H._sleep_ms(500)
                    if not require_open or _verify_matching_surface_open(pre_sec_view=pre_sec_view):
                        return {"ok": True, "opened_via": "notificationSvc.OpenNotificationReadingWnd"}
                    return {
                        "ok": False,
                        "error": "open_window %r produced no visible notification drawer or window" % (raw_target,),
                    }
            except Exception:
                pass

    mname = cmd_map.get(t, raw_target)
    if mname == "OpenMoonMining":
        sess = getattr(__builtin__, "session", None)
        struct_id = getattr(sess, "structureid", None) if sess is not None else None
        ship_id = getattr(sess, "shipid", None) if sess is not None else None
        if not struct_id or struct_id != ship_id:
            return {
                "ok": False,
                "error": "Moon Mining Scheduling requires controlling an Upwell Refinery with an active Standup Moon Drill; use 'miningledger' or 'structurebrowser' instead",
            }
    if mname in ("OpenDirectionalScanner", "OpenProbeScanner"):
        sess = getattr(__builtin__, "session", None)
        if sess is not None and (getattr(sess, "stationid", None) is not None or getattr(sess, "structureid", None) is not None):
            return {"ok": False, "error": "%s is only available while undocked in space" % (mname,)}
    if mname in ("OpenLpstore", "OpenLPStore", "OpenRepairshop", "OpenReprocessingPlant", "OpenInsurance"):
        sess = getattr(__builtin__, "session", None)
        if sess is None or (getattr(sess, "stationid", None) is None and getattr(sess, "structureid", None) is None):
            return {"ok": False, "error": "%s requires being docked at a station or structure; call dock first" % (mname,)}
    if cmd_svc is not None and hasattr(cmd_svc, mname):
        if mname == "OpenDirectionalScanner":
            pre_ds_kind, pre_ds_cont, pre_ds_host, pre_ds_min = _find_directional_scanner_surface(uicore, include_minimized=True)
            if pre_ds_cont is not None:
                if pre_ds_min:
                    _maximize_dscan_surface(pre_ds_cont, pre_ds_host)
                ds_kind, ds_cont, _, ds_min = _find_directional_scanner_surface(uicore, include_minimized=False)
                if ds_cont is not None and not ds_min:
                    return {
                        "ok": True,
                        "opened_via": "DirectionalScanner (%s, already open)" % (ds_kind,),
                        "opened_window_count": 0,
                    }

        def _reg_window_vis_map():
            snap = {}
            if reg is None or not hasattr(reg, "GetWindows"):
                return snap
            try:
                for rw in list(reg.GetWindows() or []):
                    if getattr(rw, "destroyed", False):
                        continue
                    try:
                        vis = bool(_is_visible(rw))
                    except Exception:
                        vis = True
                    snap[id(rw)] = vis
            except Exception:
                pass
            return snap

        pre_snap = _reg_window_vis_map()
        fn = getattr(cmd_svc, mname)
        cmd_args = ()
        cmd_kwargs = {}
        if mname == "OpenAgencyContentGroup" and t == "agentfinder":
            cg_id = 28
            try:
                from eve.client.script.ui.shared.agencyNew.contentGroups import contentGroupConst as _cgc
                cg_id = int(getattr(_cgc, "contentGroupAgentFinder", 28) or 28)
            except Exception:
                pass
            cmd_args = (cg_id,)
        elif mname == "OpenDirectionalScanner" and _find_solar_system_map_panel(uicore, include_minimized=True) is not None:
            # When SolarSystemViewPanel is already open (visible or minimized), V24
            # OpenDirectionalScanner(toggle=True) toggles D-Scan; pass toggle=False when
            # supported so open never acts as close.
            try:
                code_obj = getattr(fn, "__code__", None)
                varnames = getattr(code_obj, "co_varnames", ()) if code_obj is not None else ()
                if "toggle" in varnames:
                    cmd_kwargs["toggle"] = False
            except Exception:
                pass
        try:
            fn(*cmd_args, **cmd_kwargs)
        except Exception as exc:
            if "WindowBlockedFromOpening" in repr(exc) or getattr(exc, "msg", None) == "WindowBlockedFromOpening":
                H._sleep_ms(1200)
                fn(*cmd_args, **cmd_kwargs)
            else:
                raise
        H._sleep_ms(500)
        post_snap = _reg_window_vis_map()
        closed_ids = [wid for wid in pre_snap if wid not in post_snap]
        opened_vis_ids = [wid for wid, vis in post_snap.items() if wid not in pre_snap and vis]
        post_sec_view = _current_sec_view()
        sec_toggled_closed = bool(
            pre_sec_view
            and _target_matches_view(t, pre_sec_view)
            and post_sec_view != pre_sec_view
            and not _target_matches_view(t, post_sec_view)
        )
        retried = False
        if (closed_ids and not opened_vis_ids) or sec_toggled_closed:
            # ToggleOpenClose-style commands (e.g. OpenLedger / CmdToggleMap) close an already-open
            # window, secondary view, or zombie; re-invoke once so open_window guarantees opening.
            fn(*cmd_args, **cmd_kwargs)
            H._sleep_ms(500)
            retried = True
            post_snap = _reg_window_vis_map()
            opened_vis_ids = [wid for wid, vis in post_snap.items() if wid not in pre_snap and vis]

        if mname == "OpenDirectionalScanner":
            ds_kind, ds_cont, ds_host, ds_min = _find_directional_scanner_surface(uicore, include_minimized=True)
            if ds_cont is not None and ds_min:
                _maximize_dscan_surface(ds_cont, ds_host)
            ds_kind, ds_cont, ds_host, ds_min = _find_directional_scanner_surface(uicore, include_minimized=False)
            if ds_cont is None or ds_min:
                return {
                    "ok": False,
                    "error": "open_window %r produced no visible Directional Scanner window or panel (cmd=%s)" % (raw_target, mname),
                }
            via_msg = "uicore.cmd.%s (retried after toggle-close)" % mname if retried else "uicore.cmd.%s" % mname
            return {
                "ok": True,
                "opened_via": "%s (%s)" % (via_msg, ds_kind),
                "opened_window_count": len(opened_vis_ids) if opened_vis_ids else 1,
            }

        if mname == "OpenPlexVault" and reg is not None and hasattr(reg, "GetWindows"):
            pv_kind, _ = _find_plex_vault_surface(uicore)
            if pv_kind is None:
                for _ in range(5):
                    H._sleep_ms(150)
                    pv_kind, _ = _find_plex_vault_surface(uicore)
                    if pv_kind is not None:
                        break
            if pv_kind is not None:
                via_msg = "uicore.cmd.%s (retried after toggle-close)" % mname if retried else "uicore.cmd.%s" % mname
                return {
                    "ok": True,
                    "opened_via": "%s (%s)" % (via_msg, pv_kind),
                    "opened_window_count": len(opened_vis_ids) if opened_vis_ids else 1,
                }
            if require_open:
                return {
                    "ok": False,
                    "error": "open_window %r produced no visible PLEX Vault or Inventory PLEX Vault surface (cmd=%s)" % (raw_target, mname),
                }

        if require_open and not _verify_matching_surface_open(pre_sec_view=pre_sec_view, opened_vis_ids=opened_vis_ids):
            if mname in _SHIP_SPECIAL_HOLD_SPECS:
                has_hold, ship_tid, hold_label = _active_ship_special_hold_status(sm, mname)
                if has_hold is False and allow_missing_ship_hold:
                    return {
                        "ok": True,
                        "opened_via": "uicore.cmd.%s (no-op: active ship type %s has no %s)" % (
                            mname,
                            ship_tid if ship_tid is not None else "unknown",
                            hold_label,
                        ),
                        "opened_window_count": 0,
                        "ship_lacks_hold": True,
                        "ship_type_id": ship_tid,
                    }
                if has_hold is False:
                    return {
                        "ok": False,
                        "error": "open_window %r produced no visible window or secondary view (cmd=%s; active ship type %s has no %s)" % (
                            raw_target,
                            mname,
                            ship_tid if ship_tid is not None else "unknown",
                            hold_label,
                        ),
                        "ship_lacks_hold": True,
                        "ship_type_id": ship_tid,
                    }
                if has_hold is True:
                    return {
                        "ok": False,
                        "error": "open_window %r produced no visible window or secondary view (cmd=%s; active ship type %s has %s)" % (
                            raw_target,
                            mname,
                            ship_tid if ship_tid is not None else "unknown",
                            hold_label,
                        ),
                        "ship_type_id": ship_tid,
                    }
            return {
                "ok": False,
                "error": "open_window %r produced no visible window or secondary view (cmd=%s)" % (raw_target, mname),
            }

        via_msg = "uicore.cmd.%s (retried after toggle-close)" % mname if retried else "uicore.cmd.%s" % mname
        return {"ok": True, "opened_via": via_msg, "opened_window_count": len(opened_vis_ids)}

    if t in ("nes", "newedenstore", "plexstore", "aurumstore", "store"):
        try:
            vs = sm.GetService("viewState")
            vs.ToggleSecondaryView("aurumstore")
            H._sleep_ms(600)
            post_sec = _current_sec_view()
            if require_open and pre_sec_view and _target_matches_view(t, pre_sec_view) and not _target_matches_view(t, post_sec):
                vs.ToggleSecondaryView("aurumstore")
                H._sleep_ms(600)
                post_sec = _current_sec_view()
            if require_open and not _verify_matching_surface_open(pre_sec_view=pre_sec_view):
                return {
                    "ok": False,
                    "error": "open_window %r did not open aurumstore secondary view (current=%r)" % (raw_target, post_sec),
                }
            return {"ok": True, "opened_via": "viewState.ToggleSecondaryView(aurumstore)"}
        except Exception as exc:
            return {"ok": False, "error": "aurumstore open failed: %r" % (exc,)}

    return {"ok": False, "error": "unknown window target %r (normalized=%r)" % (target, t)}


def _run_gm_slash(sm, scmd):
    slash_svc = sm.GetService("slash") if sm is not None else None
    if scmd == "/" and slash_svc is not None and hasattr(slash_svc, "FetchRemoteCommandList"):
        try:
            if hasattr(slash_svc, "remoteCommandList"):
                delattr(slash_svc, "remoteCommandList")
        except Exception:
            pass
        slash_svc.FetchRemoteCommandList()
        cmds = getattr(slash_svc, "remoteCommandList", None)
        if cmds:
            return "Commands: [%s]" % (", ".join(repr(str(c)) for c in cmds))
        try:
            H._try_slash(sm, "/", raise_on_error=True)
        except Exception as exc:
            args = getattr(exc, "args", None)
            if isinstance(args, tuple) and len(args) >= 2 and isinstance(args[1], dict) and args[1].get("reason"):
                return _safe_str(args[1]["reason"], 2000)
            return _safe_str(repr(exc), 2000)
        return "FetchRemoteCommandList OK (empty)"
    # Pre-seed remoteCommandList if absent so client-side helpers never block on the
    # "Hmmm: Unable to acquire server slash command list" modal dialog during automated playtesting.
    if slash_svc is not None and (not hasattr(slash_svc, "remoteCommandList") or getattr(slash_svc, "remoteCommandList", None) is None):
        try:
            setattr(
                slash_svc,
                "remoteCommandList",
                [
                    "advancetime",
                    "cleartimers",
                    "completeindustry",
                    "completejob",
                    "completeskills",
                    "createitem",
                    "dogma",
                    "ffstructure",
                    "finishskills",
                    "fit",
                    "giveisk",
                    "giveskill",
                    "heal",
                    "kill",
                    "moveme",
                    "repair",
                    "secstatus",
                    "spawn",
                    "standings",
                    "tr",
                    "unspawn",
                    "upwelltimer",
                ],
            )
        except Exception:
            pass
    return H._try_slash(sm, scmd, raise_on_error=True)


def _invoke_text_submit_candidates(candidates, result):
    for obj_t, mname in candidates:
        fn = getattr(obj_t, mname, None) if obj_t is not None else None
        if not callable(fn):
            continue
        try:
            fn()
            result["submitted"] = mname
            return True
        except TypeError:
            _, _, tb_exc = sys.exc_info()
            has_inner = tb_exc is not None and tb_exc.tb_next is not None
            tb_exc = None
            if has_inner:
                raise
            continue
    return False


_ASYNC_SECONDARY_VIEWS = (
    "ship_skinr",
    "paint_tool",
    "virtual_goods_store",
    "aurumstore",
    "career_portal",
    "skill_plan",
    "skill_tree",
    "starmap_new",
    "systemmap_new",
    "planet",
    "shiptree",
)


def _settle_secondary_view_transition(
    sm,
    pre_state,
    inspect_ui_fn=None,
    sleep_fn=None,
    max_polls=12,
    poll_ms=250,
):
    """Wait briefly for async secondary view windows (e.g. ShipSKINRWindow) to populate child pages
    before post_state / screenshot capture, avoiding false-positive blank-window captures."""
    if sm is None:
        return
    try:
        vs = getattr(sm, "services", {}).get("viewState")
        if vs is None or not hasattr(vs, "GetCurrentViewInfo"):
            return
        vi = vs.GetCurrentViewInfo()
        cur_view = _safe_str(getattr(vi, "name", "") or "", 48)
    except Exception:
        return
    pre_view = _safe_str((pre_state or {}).get("active_view") or "", 48)
    if not cur_view or cur_view == pre_view or cur_view not in _ASYNC_SECONDARY_VIEWS:
        return

    inspect_fn = inspect_ui_fn or _inspect_uicore_tree
    sleeper = sleep_fn
    if sleeper is None:
        try:
            sleeper = sys.modules[__name__]._sleep_ms
        except Exception:
            return

    def _snapshot():
        try:
            tree = inspect_fn() or {}
        except Exception:
            return 0, False, False
        cw = tree.get("clickable_widgets") or []
        modals = tree.get("modals") or []
        has_page_content = True
        if cur_view == "ship_skinr":
            has_page_content = any(
                "page_container/" in str(w.get("path") or "")
                for w in cw
                if isinstance(w, dict)
            )
        return len(cw), bool(modals), has_page_content

    prev_cnt, has_modal, has_page_content = _snapshot()
    if has_modal:
        return
    stable_polls = 0
    for _ in range(int(max_polls)):
        sleeper(poll_ms)
        cnt, has_modal, has_page_content = _snapshot()
        if has_modal:
            return
        if has_page_content and cnt == prev_cnt and cnt > 0:
            stable_polls += 1
            if stable_polls >= 2:
                return
        else:
            stable_polls = 0
            prev_cnt = cnt


def _has_ancestor_named(node, fragment_lower):
    cur = node
    seen = set()
    while cur is not None and id(cur) not in seen:
        seen.add(id(cur))
        try:
            nm = _safe_str(getattr(cur, "name", ""), 64).lower()
            if fragment_lower in nm:
                return True
            cur = getattr(cur, "parent", None)
        except Exception:
            break
    return False


def _settle_after_action(sm, pre_flight_seq, pre_scatter_seq, min_settle_ms=0, max_ms=250):
    """Event-driven settle poll: waits briefly until in-flight RPCs drain and UI layer/scatters stabilize."""
    waited = 0
    try:
        sleeper = sys.modules[__name__]._sleep_ms if hasattr(sys.modules.get(__name__), "_sleep_ms") else H._sleep_ms
    except Exception:
        sleeper = H._sleep_ms

    if min_settle_ms and int(min_settle_ms) > 0:
        ms = min(int(min_settle_ms), 5000)
        sleeper(ms)
        waited += ms

    def _ui_sig():
        try:
            uc = _get_uicore()
            ly = getattr(uc, "layer", None) if uc is not None else None
            m_cnt = len(getattr(getattr(ly, "main", None), "children", None) or []) if ly is not None else 0
            modal_cnt = len(_active_modal_keys())
        except Exception:
            m_cnt, modal_cnt = 0, 0
        return (m_cnt, modal_cnt, _SCATTER_SEQ, _FLIGHT_SEQ)

    sleeper(25)
    waited += 25
    prev_sig = _ui_sig()
    in_flight = _has_in_flight_rpc(sm)
    if prev_sig[1] > 0 and not in_flight:
        return waited
    stable_ticks = 0
    cap = max(25, int(max_ms or 250))
    in_flight_cap = max(cap, min(max(cap * 4, 1500), 2500))
    had_in_flight = bool(in_flight)
    while waited < (in_flight_cap if had_in_flight else cap):
        in_flight = _has_in_flight_rpc(sm)
        if in_flight:
            had_in_flight = True
        cur_sig = _ui_sig()
        if not in_flight and cur_sig == prev_sig:
            stable_ticks += 1
            if stable_ticks >= 1:
                break
        else:
            stable_ticks = 0
            prev_sig = cur_sig
        limit = in_flight_cap if had_in_flight else cap
        step_ms = min(25, limit - waited)
        if step_ms <= 0:
            break
        sleeper(step_ms)
        waited += step_ms
    return waited


def _wait_session_settled(timeout_ms=5000, poll_ms=50):
    """Yield non-busily until session.mutating and session.changing clear before actions."""
    def _get_sess():
        s = getattr(__builtin__, "session", None)
        if s is None:
            eve_obj = getattr(__builtin__, "eve", None)
            s = getattr(eve_obj, "session", None) if eve_obj is not None else None
        return s

    def _is_settled(s):
        if s is None:
            return True
        return (not getattr(s, "mutating", 0)) and (getattr(s, "changing", None) is None)

    if _is_settled(_get_sess()):
        return True

    sleeper = H._sleep_ms
    try:
        mod = sys.modules.get(__name__)
        if mod is not None and hasattr(mod, "_sleep_ms"):
            sleeper = mod._sleep_ms
    except Exception:
        pass

    step_ms = max(10, int(poll_ms or 50))
    max_ms = max(0, int(timeout_ms or 0))
    max_polls = max(1, (max_ms + step_ms - 1) // step_ms) if max_ms > 0 else 0
    deadline = time.time() + (max_ms / 1000.0)
    for _ in range(max_polls):
        sleeper(step_ms)
        if _is_settled(_get_sess()):
            return True
        if time.time() >= deadline:
            break
    return _is_settled(_get_sess())


_WORLD_SESSION_ACTION_TYPES = frozenset(
    (
        "open_window",
        "show_info",
        "cleanup_utility_windows",
        "open_structure_cosmetics",
        "activate_module",
        "station_command",
        "space_command",
        "select_overview",
        "select_overview_tab",
        "switch_overview_tab",
        "save_location",
        "warp_to_location",
        "warp_to_bookmark",
        "set_destination",
        "engage_autopilot",
        "toggle_autopilot",
    )
)


_OVERVIEW_TAB_NON_LEAF_CLASS_TOKENS = (
    "TabGroup",
    "Container",
    "Group",
    "Bar",
    "Label",
    "Panel",
    "Holder",
    "List",
    "Wrapper",
    "Scroll",
)
_OVERVIEW_TAB_NON_LEAF_EXACT_CLASSES = (
    "Transform",
    "Sprite",
    "Fill",
    "Frame",
)
_OVERVIEW_TAB_NON_LEAF_NAME_SUFFIXES = (
    "tabgroup",
    "container",
    "group",
    "bar",
    "label",
    "panel",
    "holder",
    "list",
    "wrapper",
    "cont",
)


def _normalize_overview_tab_tok(val):
    cleaned = _strip_tags(_safe_str(val or "", 64))
    u = _to_unicode(cleaned).strip().lower()
    u = u.replace(u"_", u"").replace(u"-", u"").replace(u" ", u"")
    return _to_utf8(u)


def _is_overview_tab_non_leaf_node(cls_name, w_name):
    if not cls_name:
        return True
    if cls_name in _OVERVIEW_TAB_NON_LEAF_EXACT_CLASSES or cls_name.endswith("Cont"):
        return True
    for tok in _OVERVIEW_TAB_NON_LEAF_CLASS_TOKENS:
        if tok in cls_name:
            return True
    if "Tab" not in cls_name:
        w_low = _to_utf8(_to_unicode(w_name or "").strip().lower())
        if w_low and w_low.endswith(_OVERVIEW_TAB_NON_LEAF_NAME_SUFFIXES):
            return True
    return False


def _overview_tab_click_rejection(click_res):
    err = _click_rejection_error(click_res)
    if err:
        return err
    s = _safe_str(click_res or "", 160).strip()
    if (
        not s
        or s == "noop"
        or s.startswith((
            "disabled_widget(",
            "disabled_selected_item_button(",
            "RaiseWindow(",
            "CloseTooltipPanel(",
        ))
    ):
        return "OverviewTab click rejected (%s)" % (s or "empty",)
    return ""


def _read_overview_tab_selected_state(tab_w):
    """Return True/False if tab_w exposes IsSelected/isSelected, or None when absent."""
    fn = getattr(tab_w, "IsSelected", None)
    if callable(fn):
        try:
            return bool(fn())
        except Exception:
            pass
    for attr_n in ("isSelected", "_isSelected"):
        val = getattr(tab_w, attr_n, None)
        if isinstance(val, bool):
            return val
    return None


def _collect_overview_tab_widgets(ov_w):
    """Collect pickable OverviewTab leaf widgets inside an OverviewWindow in display order."""
    tabs = []
    seen = set()

    def _walk(node, depth, inside_tab_group):
        if node is None or depth > 14 or id(node) in seen:
            return
        if getattr(node, "destroyed", False) or not _is_visible(node):
            return
        seen.add(id(node))
        cls_name = node.__class__.__name__
        w_name = _safe_str(getattr(node, "name", ""), 64)
        w_low = _to_utf8(_to_unicode(w_name).lower())
        is_group = (
            ("OverviewTabGroup" in cls_name)
            or ("TabGroup" in cls_name and "overview" in w_low)
            or ("OverviewTab" in cls_name and _is_overview_tab_non_leaf_node(cls_name, w_name))
        )
        is_non_leaf = _is_overview_tab_non_leaf_node(cls_name, w_name)
        is_tab = (not is_non_leaf) and (
            ("OverviewTab" in cls_name)
            or w_name.startswith("OverviewTab")
            or (inside_tab_group and "Tab" in cls_name)
        )
        if is_tab:
            if _is_pickable(node):
                tabs.append(node)
            return
        children = getattr(node, "children", None)
        if children:
            try:
                for ch in list(children):
                    _walk(ch, depth + 1, inside_tab_group or is_group)
            except Exception:
                pass
        for t_attr in ("tabs", "tabList"):
            t_list = getattr(node, t_attr, None)
            if isinstance(t_list, (list, tuple)):
                for ch in list(t_list):
                    _walk(ch, depth + 1, True)

    _walk(ov_w, 0, False)
    return tabs


def _select_overview_tab(uicore, target, fallback_targets=None):
    """Click a pickable Overview tab matching target or fallback_targets in priority order."""
    candidates = []
    raw_list = []
    if isinstance(target, (list, tuple)):
        raw_list.extend(list(target))
    elif target:
        raw_list.append(target)
    if isinstance(fallback_targets, (list, tuple)):
        raw_list.extend(list(fallback_targets))
    elif fallback_targets:
        raw_list.append(fallback_targets)
    for item in raw_list:
        s = _to_utf8(item or "").strip()
        if s and s not in candidates:
            candidates.append(s)
    if not candidates:
        candidates = ["General", "WarpTo", "All"]

    ov_wins = []
    reg = getattr(uicore, "registry", None) if uicore is not None else None
    if reg is not None and hasattr(reg, "GetWindows"):
        try:
            for rw in list(reg.GetWindows() or []):
                if rw is None or getattr(rw, "destroyed", False) or not _is_visible(rw):
                    continue
                rw_id = _safe_str(getattr(rw, "windowID", "") or getattr(rw, "name", ""), 96)
                if "Overview" in rw.__class__.__name__ or "overview" in _to_utf8(_to_unicode(rw_id).lower()):
                    ov_wins.append(rw)
        except Exception:
            pass
    if not ov_wins and uicore is not None:
        layers_ov = getattr(uicore, "layer", None)
        main_l = getattr(layers_ov, "main", None) if layers_ov is not None else None
        for ch in list(getattr(main_l, "children", []) or []):
            if ch is None or getattr(ch, "destroyed", False) or not _is_visible(ch):
                continue
            ch_id = _safe_str(getattr(ch, "windowID", "") or getattr(ch, "name", ""), 96)
            if "Overview" in ch.__class__.__name__ or "overview" in _to_utf8(_to_unicode(ch_id).lower()):
                ov_wins.append(ch)
    if not ov_wins:
        return {"ok": False, "error": "no visible Overview window found for select_overview_tab", "_retryable": True}

    all_tabs = []
    for ov_w in ov_wins:
        for tab in _collect_overview_tab_widgets(ov_w):
            lbl = _strip_tags(_safe_str(_extract_widget_label(tab), 64)).strip()
            wname = _safe_str(getattr(tab, "name", ""), 64).strip()
            all_tabs.append((
                ov_w,
                tab,
                lbl,
                wname,
                _to_utf8(_to_unicode(lbl).lower()),
                _to_utf8(_to_unicode(wname).lower()),
                _normalize_overview_tab_tok(lbl),
                _normalize_overview_tab_tok(wname),
            ))

    if not all_tabs:
        return {"ok": False, "error": "no pickable OverviewTab widgets found in Overview window", "_retryable": True}

    matched = None
    for cand in candidates:
        cand_low = _to_utf8(_to_unicode(cand).lower())
        cand_norm = _normalize_overview_tab_tok(cand)
        for entry in all_tabs:
            _, _, lbl, wname, lbl_low, wname_low, lbl_n, wname_n = entry
            if (
                (lbl and (lbl_low == cand_low or (cand_norm and lbl_n == cand_norm)))
                or (wname and (wname_low == cand_low or (cand_norm and wname_n == cand_norm)))
            ):
                matched = entry
                break
        if matched is not None:
            break

    if matched is None:
        avail = [lbl or wname for _, _, lbl, wname, _, _, _, _ in all_tabs]
        return {
            "ok": False,
            "error": "no matching Overview tab found for %r (available=%r)" % (candidates, avail),
        }

    ov_w, tab_w, lbl, wname, _, _, _, _ = matched
    click_res = _invoke_widget_click(tab_w)
    if _safe_str(click_res or "", 160).strip().startswith("CloseTooltipPanel("):
        H._sleep_ms(120)
        click_res = _invoke_widget_click(tab_w)
    click_err = _overview_tab_click_rejection(click_res)
    if click_err:
        return {"ok": False, "error": click_err, "clicked_widget": click_res}
    H._sleep_ms(150)
    sel_state = _read_overview_tab_selected_state(tab_w)
    if sel_state is False:
        H._sleep_ms(150)
        sel_state = _read_overview_tab_selected_state(tab_w)
    else:
        H._sleep_ms(150)
    if sel_state is False:
        return {
            "ok": False,
            "error": "OverviewTab %r did not become selected after click (clicked_widget=%r)" % (lbl or wname, click_res),
            "clicked_widget": click_res,
        }
    ov_cap = _strip_tags(_safe_str(getattr(ov_w, "caption", "") or "", 96))
    return {
        "ok": True,
        "selected_overview_tab": lbl or wname,
        "matched_widget": "%s(%s)" % (tab_w.__class__.__name__, wname),
        "clicked_widget": click_res,
        "overview_caption": ov_cap,
    }


def _world_action_block_error(atype):
    """Return a formatted disconnect/modal block error for live in-world actions, or ''."""
    if atype not in _WORLD_SESSION_ACTION_TYPES:
        return ""
    reason = _preclick_block_reason(None)
    if not reason:
        return ""
    return _click_rejection_error(reason) or reason


def _execute_action(sm, action):
    global _CONSUMED_FLIGHT_ERR_SEQ, _LAST_SNAPSHOT, _LAST_SNAPSHOT_SM, _LAST_SNAPSHOT_TS
    _install_flight_recorder_hooks(sm)
    _install_warp_telemetry(sm)
    if (
        action.get("reuse_pre_state", True)
        and _LAST_SNAPSHOT is not None
        and _LAST_SNAPSHOT_SM is sm
        and (time.time() - float(_LAST_SNAPSHOT_TS or 0.0)) <= 2.5
    ):
        pre_state = _LAST_SNAPSHOT
    else:
        pre_state = _get_state_snapshot(sm)
    pre_flight_seq = _FLIGHT_SEQ
    pre_scatter_seq = _SCATTER_SEQ
    pre_modal_cnt = len(_RECENT_MODALS)
    since_flight_err_seq = _CONSUMED_FLIGHT_ERR_SEQ
    if _FLIGHT_SEQ < since_flight_err_seq:
        since_flight_err_seq = 0
    try:
        import evomu_site as _es
        cur_exc_seq = int(getattr(_es, "_EXC_SEQ", 0) or 0)
        since_exc_seq = getattr(_es, "_PT_CONSUMED_EXC_SEQ", None)
        if since_exc_seq is None:
            since_exc_seq = 0
        else:
            since_exc_seq = int(since_exc_seq or 0)
            if cur_exc_seq < since_exc_seq:
                since_exc_seq = 0
        cur_guard_seq = int(getattr(_es, "_GUARD_HIT_SEQ", 0) or 0)
        since_guard_seq = getattr(_es, "_PT_CONSUMED_GUARD_SEQ", None)
        if since_guard_seq is None:
            since_guard_seq = 0
        else:
            since_guard_seq = int(since_guard_seq or 0)
            if cur_guard_seq < since_guard_seq:
                since_guard_seq = 0
    except Exception:
        _es = None
        since_exc_seq = 0
        since_guard_seq = 0
    since_sim_seq = H.snapshot_sim_time_cursor() if hasattr(H, "snapshot_sim_time_cursor") else 0

    raw_atype = _to_utf8(action.get("type", "") or "").strip()
    raw_target = _to_utf8(action.get("target") or "").strip()
    raw_cmd = _to_utf8(action.get("command") or action.get("slash_cmd") or "").strip()
    explicit_wait_raw = action.get("wait_ms")
    if explicit_wait_raw is None:
        explicit_wait_raw = action.get("wait_after_ms")
    wait_ms = int(explicit_wait_raw or 0)

    # Normalize schema action aliases to internal handlers
    atype = raw_atype
    target = raw_target
    _clicked_node_ref = [None]
    if raw_atype in ("open_neocom", "open_window"):
        atype = "open_window"
        if not target and raw_cmd:
            target = raw_cmd
    elif raw_atype == "close_window":
        atype = "close_modal_or_window"
    elif raw_atype == "slash_command":
        atype = "run_slash"
        if not target and raw_cmd:
            target = raw_cmd
    elif raw_atype == "complete_skills":
        atype = "run_slash"
        target = raw_cmd if raw_cmd.startswith("/") else ("/completeskills %s" % (raw_target or raw_cmd or "all")).strip()
        raw_cmd = target
    elif raw_atype == "advance_upwell_timer":
        atype = "run_slash"
        target = raw_cmd if raw_cmd.startswith("/") else ("/upwelltimer %s" % (raw_target or raw_cmd)).strip()
        raw_cmd = target
    elif raw_atype == "complete_industry_jobs":
        atype = "run_slash"
        target = raw_cmd if raw_cmd.startswith("/") else ("/completeindustry %s" % (raw_target or raw_cmd)).strip()
        raw_cmd = target
    elif raw_atype == "advance_server_time":
        atype = "run_slash"
        target = raw_cmd if raw_cmd.startswith("/") else ("/advancetime %s" % (raw_target or raw_cmd or "3600")).strip()
        raw_cmd = target
    elif raw_atype == "clear_timers":
        atype = "run_slash"
        target = "/cleartimers"
        raw_cmd = target
    elif raw_atype == "undock":
        atype = "station_command"
        target = "undock"
    elif raw_atype == "open_plex_store":
        atype = "station_command"
        target = "open_plex_store"
    elif raw_atype == "train_skill":
        atype = "station_command"
        target = "inject_and_train_skill"
        if raw_target.isdigit():
            action = dict(action)
            action["type_id"] = int(raw_target)
    elif raw_atype in ("warp_to", "dock", "jump_gate", "approach", "orbit", "keep_at_range", "lock_target", "align", "align_to", "stop"):
        atype = "space_command"
        target = "align_to" if raw_atype in ("align", "align_to") else raw_atype
        if raw_target.isdigit():
            action = dict(action)
            if not action.get("item_id"):
                action["_inferred_item_id"] = True
            action["item_id"] = int(raw_target)
    elif raw_atype in ("cleanup_windows", "cleanup_utility_windows"):
        atype = "cleanup_utility_windows"
    elif raw_atype == "click":
        atype = "click_widget" if raw_target else "click_xy"
    elif raw_atype in ("drag", "drag_and_drop"):
        atype = "drag_widget"
    elif raw_atype in ("type", "input_text", "enter_text"):
        atype = "type_text"
    elif raw_atype in ("key_press", "hotkey", "press_hotkey", "shortcut"):
        atype = "press_key"

    if atype == "wait":
        for _cand in (raw_target, raw_cmd):
            _s = _to_utf8(_cand or "").strip().lower()
            if _s.startswith("wait "):
                _s = _s[5:].strip()
            if _s.endswith("ms"):
                _s = _s[:-2].strip()
            if _s.isdigit():
                _parsed_wait_ms = int(_s)
                if _parsed_wait_ms > 0 and (explicit_wait_raw is None or wait_ms <= 500) and _parsed_wait_ms > wait_ms:
                    wait_ms = _parsed_wait_ms
                break

    effective_wait_ms = (
        min(max(int(wait_ms or 500), 0), 30000)
        if atype == "wait"
        else min(max(int(wait_ms), 0), 5000)
    )

    if action.get("scenario_mode", False):
        allow_time_control = bool(
            action.get("host_time_control", action.get("time_control", False))
        )
    else:
        allow_time_control = bool(
            action.get("host_time_control", action.get("time_control", True))
        )
    uicore = _get_uicore()
    layers = getattr(uicore, "layer", None) if uicore is not None else None
    result = {"ok": True, "action_ok": True, "action_type": raw_atype, "target": raw_target}
    cancel_flag = [False]
    cancel_reason = [None]

    def _abort_if_cancelled():
        if not cancel_flag[0]:
            return False
        result["ok"] = False
        if not result.get("error"):
            result["error"] = cancel_reason[0] or "action cancelled after timeout"
        return True

    def _do_action():
        try:
            if atype in _WORLD_SESSION_ACTION_TYPES:
                modal_tag, _ = _active_disconnect_modal_info()
                if modal_tag:
                    result["ok"] = False
                    result["error"] = _click_rejection_error("ModalBlocked(%s)" % (modal_tag,))
                    return
            if atype not in ("wait", "close_modal_or_window"):
                _wait_session_settled(timeout_ms=5000, poll_ms=50)
            world_block_err = _world_action_block_error(atype)
            if world_block_err:
                result["ok"] = False
                result["error"] = world_block_err
                return
            if atype in (
                "open_window",
                "click_top_tabs",
                "show_info",
                "close_modal_or_window",
                "space_command",
                "station_command",
                "open_structure_cosmetics",
                "run_slash",
                "slash_command",
                "close_window",
            ):
                _close_neocom_panels_if_outside(None)
                _close_utilmenu_if_outside(None)
                _close_context_menus_if_outside(None)
                _dismiss_pinned_tooltip_if_outside(None)
            sess = getattr(__builtin__, "session", None)
            if atype == "open_window":
                req_open = bool(action.get("require_window_open"))
                allow_missing_hold = bool(action.get("allow_missing_ship_hold"))
                open_res = _open_client_window(
                    sm,
                    target,
                    require_open=req_open,
                    allow_missing_ship_hold=allow_missing_hold,
                )
                result.update(open_res)
                if open_res.get("ok") and action.get("click_top_tabs") and not open_res.get("ship_lacks_hold"):
                    tab_res = _click_top_tabs_in_window(
                        target,
                        max_tabs=int(action.get("max_tabs", 6) or 6),
                        require_match=True,
                    )
                    result["tabs"] = tab_res
                    if not tab_res.get("ok"):
                        result["ok"] = False
                        result["error"] = tab_res.get("error") or "click_top_tabs failed"

            elif atype == "click_top_tabs":
                result.update(_click_top_tabs_in_window(target, max_tabs=int(action.get("max_tabs", 6) or 6)))

            elif atype == "show_info":
                raw_tid = action.get("type_id")
                if raw_tid in (None, "") and target and str(target).strip().isdigit():
                    raw_tid = str(target).strip()
                try:
                    tid_int = int(raw_tid or 0)
                except Exception:
                    tid_int = 0
                raw_iid = action.get("item_id")
                try:
                    iid_int = int(raw_iid) if raw_iid not in (None, "", 0) else None
                except Exception:
                    iid_int = None
                if tid_int <= 0:
                    result["ok"] = False
                    result["error"] = "show_info requires a positive integer type_id (got %r)" % (raw_tid,)
                else:
                    svcs_info = getattr(sm, "services", {}) if sm is not None else {}
                    info_svc = svcs_info.get("info") if isinstance(svcs_info, dict) else None
                    if info_svc is None and sm is not None and hasattr(sm, "GetService"):
                        info_svc = sm.GetService("info")
                    if info_svc is None or not hasattr(info_svc, "ShowInfo"):
                        result["ok"] = False
                        result["error"] = "info service does not expose ShowInfo"
                    else:
                        if iid_int is not None:
                            info_svc.ShowInfo(tid_int, itemID=iid_int)
                        else:
                            info_svc.ShowInfo(tid_int)
                        H._sleep_ms(450)
                        result["show_info_type_id"] = tid_int
                        result["category"] = _to_utf8(action.get("category") or "")
                        reg_si = getattr(uicore, "registry", None) if uicore is not None else None
                        if reg_si is not None and hasattr(reg_si, "GetWindows"):
                            found_info_wid = None
                            for rw in reversed(list(reg_si.GetWindows() or [])):
                                if rw is None or getattr(rw, "destroyed", False) or not _is_visible(rw):
                                    continue
                                wid_si = _safe_str(getattr(rw, "windowID", None) or getattr(rw, "name", ""), 64)
                                wcap_si = _strip_tags(_safe_str(getattr(rw, "caption", None) or "", 64))
                                wcls_si = rw.__class__.__name__
                                hay_si = (wid_si + " " + wcap_si + " " + wcls_si).lower()
                                if "info" in hay_si:
                                    found_info_wid = wid_si or wcls_si
                                    break
                            if found_info_wid is None:
                                result["ok"] = False
                                result["error"] = "show_info did not open a visible InfoWindow (type_id=%d)" % tid_int
                            else:
                                result["opened_window"] = found_info_wid
                        if result.get("ok", True) and action.get("click_top_tabs"):
                            tab_res = _click_top_tabs_in_window(
                                "info",
                                max_tabs=int(action.get("max_tabs", 6) or 6),
                                require_match=True,
                            )
                            result["tabs"] = tab_res
                            if not tab_res.get("ok"):
                                result["ok"] = False
                                result["error"] = tab_res.get("error") or "show_info click_top_tabs failed"

            elif atype == "cleanup_utility_windows":
                result.update(_cleanup_utility_windows(sm, keep_chat=bool(action.get("keep_chat", True))))

            elif atype == "open_structure_cosmetics":
                try:
                    sess = getattr(__builtin__, "session", None)
                    cur_corpid = int(getattr(sess, "corpid", 0) or 0) if sess is not None else 0
                    is_docked = bool(
                        sess is not None
                        and (getattr(sess, "stationid", None) is not None or getattr(sess, "structureid", None) is not None)
                    )
                    if cur_corpid < 2000000 and is_docked:
                        try:
                            _run_gm_slash(sm, "/cleartimers")
                            _run_gm_slash(sm, "/giveskill 3363 1")
                            stamp = int(time.time()) % 100000
                            sm.RemoteSvc("corpRegistry").AddCorporation(
                                "EvoMu Designers %d" % stamp,
                                "EV%03d" % (stamp % 1000),
                            )
                            H._sleep_ms(400)
                            H._sync_quasar_gateway(sm, int(getattr(sess, "charid", 0) or 0))
                        except Exception:
                            pass
                    cur_corpid = int(getattr(sess, "corpid", 0) or 0) if sess is not None else 0
                    prev_corprole = int(getattr(sess, "corprole", 0) or 0) if sess is not None else 0
                    spoofed_npc_role = False
                    if (cur_corpid < 2000000 or prev_corprole == 0) and sess is not None and hasattr(sess, "__dict__"):
                        try:
                            lp_svc = sm.GetService("loyaltyPointsWalletSvc")
                            if lp_svc is not None:
                                setattr(lp_svc, "_corpLPBalanceByIssuerCorpID", {})
                        except Exception:
                            pass
                        sess.__dict__["corprole"] = prev_corprole | 0x7FFFFFFFFFFFFFFF
                        spoofed_npc_role = True
                    try:
                        struct_id = int(raw_target) if raw_target.isdigit() else 1000000000001
                        sys_id = int(getattr(sess, "solarsystemid2", 0) or getattr(sess, "solarsystemid", 0) or 30000142)
                        cos_svc = sm.GetService("cosmeticsSvc") if sm is not None else None
                        ctrl = getattr(cos_svc, "_structure_cosmetic_states_controller", None)
                        if ctrl is None:
                            from cosmetics.client.structureCosmeticStatesController import (
                                StructureCosmeticStatesController,
                            )
                            pg = sm.GetService("publicGatewaySvc")
                            ctrl = StructureCosmeticStatesController(pg)
                        if hasattr(ctrl, "get_cosmetic_state"):
                            state = ctrl.get_cosmetic_state(struct_id, sys_id, force_refresh=True)
                            result["cosmetic_state"] = _safe_str(repr(state), 180)
                        lic_svc = sm.GetService("cosmeticsLicenseSvc") if sm is not None else None
                        if lic_svc is not None and hasattr(lic_svc, "get_structure_licenses_for_corporation"):
                            lics = lic_svc.get_structure_licenses_for_corporation()
                            result["corp_structure_licenses"] = _safe_str(repr(lics), 180)
                        try:
                            from eve.client.script.ui.cosmetics.structure.paintToolWnd import PaintToolWnd
                            PaintToolWnd.Open()
                            result["opened_window"] = "PaintToolWnd"
                        except Exception as wnd_exc:
                            result["window_note"] = _safe_str(repr(wnd_exc), 140)
                    finally:
                        if spoofed_npc_role and sess is not None and hasattr(sess, "__dict__"):
                            sess.__dict__["corprole"] = prev_corprole
                except Exception as exc:
                    result["ok"] = False
                    result["error"] = "open_structure_cosmetics failed: %r" % (exc,)

            elif atype == "activate_module":
                try:
                    vs = sm.GetService("viewState") if sm is not None else None
                    sec_vi = getattr(vs, "secondaryInfo", None) if vs is not None else None
                    if sec_vi is not None:
                        sec_name = _safe_str(getattr(sec_vi, "name", ""), 48)
                        if sec_name:
                            try:
                                vs.CloseSecondaryView(sec_name)
                                H._sleep_ms(250)
                            except Exception:
                                pass
                except Exception:
                    pass
                explicit_tid = None
                if raw_target and ":" in raw_target:
                    _rhs_parts = raw_target.split(":", 1)[1].strip().split()
                    if _rhs_parts and _rhs_parts[0].isdigit():
                        explicit_tid = int(_rhs_parts[0])
                mod_name_raw = raw_target.split(":", 1)[0].strip() if raw_target else ""
                _mod_parts = mod_name_raw.split() if mod_name_raw else []
                if (
                    len(_mod_parts) > 1
                    and _mod_parts[-1].isdigit()
                    and int(_mod_parts[-1]) >= 50000000
                    and explicit_tid is None
                ):
                    explicit_tid = int(_mod_parts[-1])
                    mod_name_raw = " ".join(_mod_parts[:-1]).strip()
                    _mod_parts = mod_name_raw.split() if mod_name_raw else []
                mod_target = mod_name_raw if _is_explicit_module_slot_or_id(mod_name_raw) else ""
                if mod_target.isdigit() and int(mod_target) >= 50000000:
                    explicit_tid = int(mod_target)
                    mod_target = ""
                    mod_name_raw = ""
                try:
                    from eve.client.script.parklife import states as _park_states
                    st_svc = sm.GetService("stateSvc") if hasattr(sm, "GetService") else None
                    tgt_svc = sm.GetService("target") if hasattr(sm, "GetService") else None
                    if explicit_tid and st_svc is not None:
                        st_svc.SetState(explicit_tid, _park_states.selected, 1)
                        st_svc.SetState(explicit_tid, _park_states.activeTarget, 1)
                    elif tgt_svc is not None and st_svc is not None:
                        t_map = getattr(tgt_svc, "targetsByID", None) or {}
                        if len(t_map) > 1:
                            mich_t = sm.services.get("michelle") if hasattr(sm, "services") else None
                            bp_t = mich_t.GetBallpark() if mich_t is not None else None
                            sid_t = int(getattr(sess, "shipid", 0) or 0) if sess is not None else 0
                            best_tid = None
                            best_d = 1e18
                            for _tid in list(t_map.keys()):
                                try:
                                    _d = float(bp_t.GetSurfaceDist(sid_t, int(_tid))) if (bp_t is not None and sid_t) else 0.0
                                    if _d < best_d:
                                        best_d = _d
                                        best_tid = int(_tid)
                                except Exception:
                                    pass
                            if best_tid is not None:
                                st_svc.SetState(best_tid, _park_states.selected, 1)
                                st_svc.SetState(best_tid, _park_states.activeTarget, 1)
                except Exception:
                    pass
                slot_name = mod_target or mod_name_raw or "inFlightHighSlot1"
                if mod_target:
                    candidates = [mod_target]
                    if mod_target.isdigit():
                        mb_cand = "ModuleButton_%s" % mod_target
                        if mb_cand not in candidates:
                            candidates.append(mb_cand)
                    _leaf_target = mod_target.rsplit("/", 1)[-1].strip()
                    _leaf_low = _leaf_target.lower()
                    _slot_prefixes = (
                        ("hiSlot", "inFlightHighSlot"),
                        ("medSlot", "inFlightMediumSlot"),
                        ("lowSlot", "inFlightLowSlot"),
                    )
                    for _short_p, _hud_p in _slot_prefixes:
                        _short_low = _short_p.lower()
                        _hud_low = _hud_p.lower()
                        if _leaf_low.startswith(_short_low) and _leaf_low[len(_short_low):].isdigit():
                            _idx = int(_leaf_low[len(_short_low):])
                            for _cand in ("%s%d" % (_short_p, _idx), "%s%d" % (_hud_p, _idx + 1)):
                                if _cand not in candidates:
                                    candidates.append(_cand)
                        elif _leaf_low.startswith(_hud_low) and _leaf_low[len(_hud_low):].isdigit():
                            _idx = int(_leaf_low[len(_hud_low):])
                            _cands = ["%s%d" % (_hud_p, _idx)]
                            if _idx >= 1:
                                _cands.append("%s%d" % (_short_p, _idx - 1))
                            for _cand in _cands:
                                if _cand not in candidates:
                                    candidates.append(_cand)
                elif mod_name_raw:
                    # Module display names (single- or multi-word, e.g. "Afterburner",
                    # "5MN Microwarpdrive I") are resolved via tiered hud_slot_buttons
                    # display-name matching rather than _find_widget or default slot fallbacks.
                    candidates = []
                else:
                    candidates = ["inFlightHighSlot1"]
                    for extra_cand in (
                        "ModuleButton_483",
                        "ModuleButton_3651",
                        "ModuleButton_482",
                        "inFlightHighSlot1",
                        "inFlightHighSlot2",
                        "inFlightHighSlot3",
                        "inFlightMediumSlot1",
                        "inFlightLowSlot1",
                        "hiSlot0",
                        "medSlot0",
                        "lowSlot0",
                    ):
                        if extra_cand not in candidates:
                            candidates.append(extra_cand)
                node = None
                fallback_offline_node = None
                fallback_slot_name = slot_name
                hud_slot_buttons = []
                for slot_idx in range(1, 9):
                    for prefix in ("inFlightHighSlot", "inFlightMediumSlot", "inFlightLowSlot"):
                        s_key = "%s%d" % (prefix, slot_idx)
                        slot_w = _find_widget(s_key, layers)
                        if slot_w is None:
                            continue
                        for ch in list(getattr(slot_w, "children", []) or []):
                            if hasattr(ch, "moduleinfo") or _safe_str(getattr(ch, "name", ""), 64).startswith("ModuleButton_"):
                                hud_slot_buttons.append((s_key, ch))
                for cand_name in candidates:
                    matched_buttons = []
                    first_node = _find_widget(cand_name, layers)
                    if first_node is not None:
                        if hasattr(first_node, "moduleinfo") or _safe_str(getattr(first_node, "name", ""), 64).startswith("ModuleButton_"):
                            matched_buttons.append(first_node)
                        else:
                            for ch in list(getattr(first_node, "children", []) or []):
                                if hasattr(ch, "moduleinfo") or _safe_str(getattr(ch, "name", ""), 64).startswith("ModuleButton_"):
                                    matched_buttons.append(ch)
                    cand_low = cand_name.lower()
                    for s_key, ch in hud_slot_buttons:
                        ch_name = _safe_str(getattr(ch, "name", ""), 64)
                        ch_low = ch_name.lower()
                        s_low = s_key.lower()
                        rel_slot_btn = ("%s/%s" % (s_low, ch_low)) if ch_low else ""
                        minfo = getattr(ch, "moduleinfo", None)
                        m_type = str(getattr(minfo, "typeID", "") or "") if minfo is not None else ""
                        m_item = str(getattr(minfo, "itemID", "") or "") if minfo is not None else ""
                        if (
                            ch_low == cand_low
                            or s_low == cand_low
                            or (rel_slot_btn and (cand_low == rel_slot_btn or cand_low.endswith("/" + rel_slot_btn)))
                            or (mod_target and (m_type == mod_target or m_item == mod_target))
                        ) and ch not in matched_buttons:
                            matched_buttons.append(ch)
                    for mb in matched_buttons:
                        if _stale_module_button_reason(mb, sm):
                            continue
                        if bool(getattr(mb, "online", False)):
                            node = mb
                            slot_name = _safe_str(getattr(mb, "name", "") or cand_name, 64)
                            break
                        elif fallback_offline_node is None:
                            fallback_offline_node = mb
                            fallback_slot_name = _safe_str(getattr(mb, "name", "") or cand_name, 64)
                    if node is not None:
                        break
                if node is None and fallback_offline_node is None and mod_name_raw:
                    query_norm = " ".join(mod_name_raw.lower().split())
                    tiered = {0: [], 1: [], 2: []}
                    for s_key, ch in hud_slot_buttons:
                        ch_name = _safe_str(getattr(ch, "name", ""), 64)
                        disp_norm = " ".join(_module_button_display_name(ch).lower().split())
                        if disp_norm == query_norm or ch_name.lower() == query_norm or s_key.lower() == query_norm:
                            tiered[0].append((s_key, ch))
                        elif len(query_norm) >= 3 and disp_norm.startswith(query_norm):
                            tiered[1].append((s_key, ch))
                        elif len(query_norm) >= 4 and query_norm in disp_norm:
                            tiered[2].append((s_key, ch))
                    for tier_idx in (0, 1, 2):
                        for s_key, ch in tiered[tier_idx]:
                            if _stale_module_button_reason(ch, sm):
                                continue
                            if bool(getattr(ch, "online", False)):
                                node = ch
                                slot_name = _safe_str(getattr(ch, "name", "") or s_key, 64)
                                break
                            elif fallback_offline_node is None:
                                fallback_offline_node = ch
                                fallback_slot_name = _safe_str(getattr(ch, "name", "") or s_key, 64)
                        if node is not None or fallback_offline_node is not None:
                            break
                if node is None and fallback_offline_node is not None:
                    node = fallback_offline_node
                    slot_name = _safe_str(getattr(node, "name", "") or fallback_slot_name, 64)
                    try:
                        minfo = getattr(node, "moduleinfo", None)
                        mod_item_id = getattr(minfo, "itemID", None) if minfo is not None else None
                        if mod_item_id and sm is not None and sess is not None and getattr(sess, "shipid", None):
                            dogma_lm = sm.GetService("godma").GetDogmaLM()
                            dogma_lm.SetModuleOnline(int(sess.shipid), int(mod_item_id))
                    except Exception:
                        pass
                    try:
                        if hasattr(node, "ShowOnline"):
                            node.ShowOnline()
                        node.online = True
                        H._sleep_ms(200)
                    except Exception:
                        pass
                if node is not None and (hasattr(node, "OnClick") or hasattr(node, "Click")):
                    click_res = _invoke_widget_click(node)
                    result["clicked_widget"] = click_res
                    result["activated_slot"] = slot_name
                    click_err = _click_rejection_error(click_res, slot_name=slot_name)
                    if click_err:
                        result["ok"] = False
                        result["error"] = click_err
                else:
                    result["ok"] = False
                    result["activated_slot"] = "none_fitted"
                    result["error"] = (
                        "Requested module %r not found on ship HUD rack" % (raw_target,)
                        if raw_target
                        else "No fitted active module button found on ship HUD rack"
                    )

            elif atype == "close_modal_or_window":
                closed = []
                reg = getattr(uicore, "registry", None) if uicore is not None else None
                wins = []
                if reg is not None:
                    if hasattr(reg, "GetModalWindow"):
                        try:
                            top_m = reg.GetModalWindow()
                            if top_m is not None and top_m not in wins:
                                wins.append(top_m)
                        except Exception:
                            pass
                    for mdl in reversed(list(getattr(reg, "modals", []) or [])):
                        if mdl is not None and mdl not in wins:
                            wins.append(mdl)
                reg_wins = list(reg.GetWindows() or []) if (reg is not None and hasattr(reg, "GetWindows")) else []
                for rw in reg_wins:
                    if rw not in wins:
                        wins.append(rw)
                if layers is not None:
                    for lname in ("modal", "abovemain", "main"):
                        lobj = getattr(layers, lname, None)
                        for ch in list(getattr(lobj, "children", []) or []):
                            if getattr(ch, "destroyed", False) or not _is_visible(ch):
                                continue
                            cname = _safe_str(getattr(ch, "name", ""), 64)
                            if lname == "modal" and cname.startswith("l_modal_"):
                                for gch in list(getattr(ch, "children", []) or []):
                                    if gch not in wins and not getattr(gch, "destroyed", False) and _is_visible(gch):
                                        wins.append(gch)
                            elif ch not in wins:
                                wins.append(ch)
                t_low = target.lower() if target else ""
                t_norm = _normalize_window_tok(target)
                is_explicit_chrome = _is_explicit_chrome_target(t_norm)
                has_visible_modal = any(
                    not getattr(w, "destroyed", False)
                    and _is_visible(w)
                    and bool(
                        getattr(w, "isModal", False)
                        or "MessageBox" in w.__class__.__name__
                        or "Popup" in w.__class__.__name__
                        or "Dialog" in w.__class__.__name__
                    )
                    for w in wins
                )
                for w in wins:
                    if getattr(w, "destroyed", False) or not _is_visible(w):
                        continue
                    wid = _safe_str(getattr(w, "windowID", None) or getattr(w, "name", ""), 64)
                    if isinstance(wid, tuple):
                        wid = _safe_str(wid[0], 64)
                    wname = _safe_str(getattr(w, "name", ""), 64)
                    wcap = _strip_tags(_safe_str(getattr(w, "caption", None) or _extract_widget_label(w), 100))
                    wcls = w.__class__.__name__
                    is_mod = bool(
                        getattr(w, "isModal", False)
                        or "MessageBox" in wcls
                        or "Popup" in wcls
                        or "Dialog" in wcls
                    )
                    if not is_mod and not is_explicit_chrome and _is_preserved_chrome_window(w, keep_chat=True):
                        continue
                    if not t_low and has_visible_modal and not is_mod:
                        continue
                    match = (
                        not t_low
                        or _target_matches_window(t_norm, wid, wname + " " + wcap, wcls)
                        or t_low in wid.lower()
                        or t_low in wname.lower()
                        or t_low in wcap.lower()
                        or t_low in wcls.lower()
                        or (t_low in ("modal", "popup", "dialog", "messagebox") and is_mod)
                    )
                    if match:
                        try:
                            try:
                                _close_context_menus_if_outside(None)
                                _dismiss_pinned_tooltip_if_outside(None)
                            except Exception:
                                pass
                            dismissed_via_button = False
                            if is_mod:
                                dismiss_btn = _find_modal_dismiss_button(w)
                                if dismiss_btn is not None:
                                    try:
                                        _invoke_widget_click(dismiss_btn)
                                        for _ in range(25):
                                            if getattr(w, "destroyed", False) or not _is_visible(w):
                                                dismissed_via_button = True
                                                break
                                            H._sleep_ms(10)
                                    except Exception as btn_exc:
                                        result["close_warning"] = _safe_str(repr(btn_exc), 160)
                            if dismissed_via_button:
                                closed.append(wid or wcap or wcls)
                                continue
                            if is_mod and hasattr(w, "SetModalResult"):
                                try:
                                    cancel_id = 2
                                    try:
                                        import carbonui.uiconst as _uiconst
                                        cancel_id = getattr(_uiconst, "ID_CANCEL", 2)
                                    except Exception:
                                        pass
                                    w.SetModalResult(cancel_id)
                                except Exception:
                                    pass
                            if not getattr(w, "destroyed", False) and _is_visible(w):
                                close_delegated_to_modal = False
                                try:
                                    if hasattr(w, "CloseByUser"):
                                        w.CloseByUser()
                                        if result.get("blocked_by_modal"):
                                            close_delegated_to_modal = True
                                    elif hasattr(w, "Close"):
                                        w.Close()
                                except Exception as close_exc:
                                    result["close_warning"] = _safe_str(repr(close_exc), 160)
                                if close_delegated_to_modal or result.get("blocked_by_modal"):
                                    continue
                            if not getattr(w, "destroyed", False):
                                for _ in range(15):
                                    if getattr(w, "destroyed", False) or result.get("blocked_by_modal"):
                                        break
                                    H._sleep_ms(10)
                            if result.get("blocked_by_modal"):
                                continue
                            if not getattr(w, "destroyed", False):
                                try:
                                    if hasattr(w, "Close"):
                                        w.Close()
                                    if not getattr(w, "destroyed", False):
                                        from carbonui.control.window import Window as _BaseWindow
                                        _BaseWindow.Close(w)
                                except Exception:
                                    try:
                                        w.display = False
                                    except Exception:
                                        pass
                                if uicore is not None and hasattr(uicore, "dockablePanelManager") and hasattr(w, "panelID"):
                                    try:
                                        uicore.dockablePanelManager.UnregisterPanel(w)
                                    except Exception:
                                        _clear_py2_exc()
                            closed.append(wid or wcap or wcls)
                        except Exception:
                            pass
                if not (not t_low and has_visible_modal):
                    if not t_norm or _target_matches_window(t_norm, "SkillPlanDockablePanel", "skills", "SkillPlanDockablePanel"):
                        try:
                            from eve.client.script.ui.skillPlan.skillPlanDockablePanel import SkillPlanDockablePanel
                            sp_open = SkillPlanDockablePanel.GetIfOpen()
                            if sp_open is not None and not getattr(sp_open, "destroyed", False) and _is_visible(sp_open):
                                SkillPlanDockablePanel.CloseIfOpen()
                                closed.append("SkillPlanDockablePanel")
                        except Exception:
                            pass
                    try:
                        vs = sm.GetService("viewState") if sm is not None else None
                        sec_vi = getattr(vs, "secondaryInfo", None) if vs is not None else None
                        cur_vi = sec_vi or (vs.GetCurrentViewInfo() if (vs is not None and hasattr(vs, "GetCurrentViewInfo")) else None)
                        cur_vname = _safe_str(getattr(cur_vi, "name", ""), 48)
                        if cur_vname in ("paint_tool", "ship_skinr", "virtual_goods_store", "aurumstore", "starmap_new", "starmap", "systemmap", "systemmap_new", "planet", "shiptree", "career_portal", "skill_plan", "skill_tree", "omega_upsell", "achievements") and (
                            not t_low
                            or _target_matches_view(t_norm, cur_vname)
                            or not closed
                            or any(_target_matches_view(_normalize_window_tok(c), cur_vname) for c in closed)
                        ):
                            if cur_vname == "skill_plan" or "skill" in t_low:
                                try:
                                    from eve.client.script.ui.skillPlan.skillPlanDockablePanel import SkillPlanDockablePanel
                                    SkillPlanDockablePanel.CloseIfOpen()
                                except Exception:
                                    pass
                            try:
                                vs.CloseSecondaryView(cur_vname)
                            except Exception:
                                pass
                            cur_vi2 = vs.GetCurrentViewInfo() if hasattr(vs, "GetCurrentViewInfo") else None
                            if getattr(cur_vi2, "name", "") == cur_vname and hasattr(vs, "primaryInfo") and getattr(vs, "primaryInfo", None) is not None:
                                try:
                                    vs.secondaryInfo = None
                                except Exception:
                                    pass
                            if cur_vname not in closed:
                                closed.append(cur_vname)
                    except Exception:
                        pass
                try:
                    if not t_low or "notif" in t_low or _target_matches_window(t_norm, "notifications", "NotificationCenter", "NotificationCenter"):
                        svcs_c = getattr(sm, "services", {}) if sm is not None else {}
                        n_ui_c = svcs_c.get("notificationUIService")
                        nc_c = getattr(n_ui_c, "notificationCenter", None) if n_ui_c is not None else None
                        if nc_c is not None and getattr(nc_c, "isShowingDrawer", False):
                            if hasattr(nc_c, "CloseDrawer"):
                                nc_c.CloseDrawer()
                            elif hasattr(nc_c, "Hide"):
                                nc_c.Hide()
                            closed.append("notifications")
                except Exception:
                    pass
                try:
                    if t_norm and _target_matches_window(t_norm, "directionalScannerWindow", "Directional Scanner", "DirectionalScannerPalette"):
                        ds_kind_c, ds_cont_c, ds_host_c, _ = _find_directional_scanner_surface(uicore, include_minimized=True)
                        if ds_kind_c == "embedded" and ds_cont_c is not None:
                            mv_c = getattr(ds_host_c, "mapView", None) if ds_host_c is not None else None
                            if mv_c is not None and hasattr(mv_c, "CloseDirectionalScannerPalette"):
                                mv_c.CloseDirectionalScannerPalette()
                            elif mv_c is not None and hasattr(mv_c, "ToggleDirectionalScanner"):
                                mv_c.ToggleDirectionalScanner()
                            elif hasattr(ds_cont_c, "Close"):
                                ds_cont_c.Close()
                            else:
                                ds_cont_c.display = False
                            closed.append("directionalScannerWindow")
                        elif ds_kind_c == "standalone" and ds_cont_c is not None and not any("directionalscanner" in _normalize_window_tok(c) for c in closed):
                            if hasattr(ds_cont_c, "CloseByUser"):
                                ds_cont_c.CloseByUser()
                            elif hasattr(ds_cont_c, "Close"):
                                ds_cont_c.Close()
                            else:
                                ds_cont_c.display = False
                            closed.append("directionalScannerWindow")
                except Exception:
                    pass
                try:
                    _close_context_menus_if_outside(None)
                    _dismiss_pinned_tooltip_if_outside(None)
                except Exception:
                    pass
                result["closed"] = closed

            elif atype == "click_widget":
                hx = int(action["x"]) if action.get("x") is not None else None
                hy = int(action["y"]) if action.get("y") is not None else None
                expand_only = bool(action.get("expand_only"))
                expand_children = bool(action.get("expand_children"))
                node = _find_widget(target, layers, hint_x=hx, hint_y=hy)
                if node is None and target and (expand_only or "/" in target):
                    retry_attempts = 10 if expand_only else 1
                    for _ in range(retry_attempts):
                        H._sleep_ms(200)
                        node = _find_widget(target, layers, hint_x=hx, hint_y=hy)
                        if node is not None:
                            break
                if node is None and not (target and "/" in target) and hx is not None and hy is not None and (hx > 0 or hy > 0):
                    node = _find_widget_at_xy(hx, hy, layers)
                if node is None:
                    result["ok"] = False
                    result["error"] = "widget %r not found in visible uicore layers" % (target,)
                elif expand_only:
                    lg_widget, lg_sr_node = _resolve_list_group_widget(node)
                    if lg_widget is None:
                        result["ok"] = False
                        result["error"] = "widget %r (%s) is not an expandable ListGroup" % (
                            target,
                            node.__class__.__name__,
                        )
                    else:
                        _clicked_node_ref[0] = lg_widget
                        result["matched_widget"] = "%s(%s)" % (
                            lg_widget.__class__.__name__,
                            _safe_str(getattr(lg_widget, "name", ""), 48),
                        )
                        exp_res = _expand_list_group_widget(
                            lg_widget,
                            lg_sr_node,
                            expand_children=expand_children,
                        )
                        result.update(exp_res)
                else:
                    _clicked_node_ref[0] = node
                    result["matched_widget"] = "%s(%s)" % (node.__class__.__name__, _safe_str(getattr(node, "name", ""), 48))
                    click_res = _invoke_widget_click(
                        node,
                        right_click=bool(action.get("right_click")),
                        double_click=bool(action.get("double_click")),
                        click_x=hx,
                        click_y=hy,
                    )
                    result["clicked_widget"] = click_res
                    click_err = _click_rejection_error(click_res)
                    if click_err:
                        result["ok"] = False
                        result["error"] = click_err
                    elif getattr(node, "name", "") == "skillsBtn":
                        try:
                            from eve.client.script.ui.skillPlan.skillPlanDockablePanel import SkillPlanDockablePanel
                            sp_wnd = SkillPlanDockablePanel.GetIfOpen()
                            if sp_wnd is not None and hasattr(sp_wnd, "IsMinimized") and sp_wnd.IsMinimized() and hasattr(sp_wnd, "Maximize"):
                                sp_wnd.Maximize()
                                H._sleep_ms(300)
                        except Exception:
                            pass
                    elif getattr(node, "name", "") in ("StopButton", "stopButton", "MaxSpeedButton"):
                        H._sleep_ms(1200)

            elif atype == "click_xy":
                x_val = int(action.get("x", 0) or 0)
                y_val = int(action.get("y", 0) or 0)
                node = None
                if target:
                    cand = _find_widget(target, layers, hint_x=x_val, hint_y=y_val)
                    if cand is not None:
                        cx, cy, cw, ch = _widget_clipped_rect(cand)
                        if cw > 0 and ch > 0 and (cx - 16) <= x_val <= (cx + cw + 16) and (cy - 16) <= y_val <= (cy + ch + 16):
                            node = cand
                if node is None:
                    node = _find_widget_at_xy(x_val, y_val, layers)
                if node is None:
                    result["ok"] = False
                    result["error"] = "no clickable widget found at (%d, %d)" % (x_val, y_val)
                else:
                    _clicked_node_ref[0] = node
                    result["matched_widget"] = "%s(%s)" % (node.__class__.__name__, _safe_str(getattr(node, "name", ""), 48))
                    click_res = _invoke_widget_click(
                        node,
                        right_click=bool(action.get("right_click")),
                        double_click=bool(action.get("double_click")),
                        click_x=x_val,
                        click_y=y_val,
                    )
                    result["clicked_widget"] = click_res
                    click_err = _click_rejection_error(click_res)
                    if click_err:
                        result["ok"] = False
                        result["error"] = click_err
                    result["clicked_xy"] = [x_val, y_val]

            elif atype == "drag_widget":
                hx = int(action["x"]) if action.get("x") is not None else None
                hy = int(action["y"]) if action.get("y") is not None else None
                dx_to = int(action.get("dest_x", 0) or 0)
                dy_to = int(action.get("dest_y", 0) or 0)
                node = _find_widget(target, layers, hint_x=hx, hint_y=hy)
                if node is None and hx is not None and hy is not None and (hx > 0 or hy > 0):
                    node = _find_widget_at_xy(hx, hy, layers)
                if node is None:
                    result["ok"] = False
                    result["error"] = "source widget %r not found for drag" % (target,)
                else:
                    result["dragged_widget"] = _safe_str(getattr(node, "name", ""), 64)
                    dropped = False
                    slider_drag = _set_slider_from_x(node, dx_to if dx_to > 0 else hx)
                    if slider_drag is not None:
                        result["slider_updated"] = slider_drag
                        dropped = True
                    drag_src = None
                    drag_data = None
                    cur_s = node
                    for _ in range(4):
                        if cur_s is None:
                            break
                        if hasattr(cur_s, "GetDragData"):
                            try:
                                drag_data = cur_s.GetDragData()
                                if drag_data:
                                    drag_src = cur_s
                                    break
                            except Exception:
                                pass
                        cur_s = getattr(cur_s, "parent", None)
                    if drag_data and (dx_to > 0 or dy_to > 0):
                        dest_node = _find_widget_at_xy(dx_to, dy_to, layers, for_drop=True)
                        if dest_node is None:
                            dest_node = _find_widget_at_xy(dx_to, dy_to, layers, for_drop=False)
                        cur_d = dest_node
                        for _ in range(8):
                            if cur_d is None:
                                break
                            if _has_real_drop_handler(cur_d):
                                d_cls = cur_d.__class__.__name__
                                try:
                                    cur_d.OnDropData(drag_src, drag_data)
                                    H._sleep_ms(250)
                                    result["dropped_on"] = _safe_str(getattr(cur_d, "name", "") or d_cls, 64)
                                    dropped = True
                                    break
                                except Exception as drop_exc:
                                    if drop_exc.__class__.__name__ == "UserError":
                                        _notify_user_error(drop_exc, async_uthread=True)
                                        H._sleep_ms(150)
                                        result["dropped_on"] = _safe_str(getattr(cur_d, "name", "") or d_cls, 64)
                                        result["drop_user_error"] = _safe_str(getattr(drop_exc, "msg", str(drop_exc)), 80)
                                        result["ok"] = False
                                        result["action_ok"] = False
                                        result["error"] = "Client action rejected with %s" % (_format_user_error(drop_exc),)
                                        dropped = True
                                        break
                            cur_d = getattr(cur_d, "parent", None)
                    _tgt_l = (target or "").lower()
                    _node_name_l = _safe_str(getattr(node, "name", ""), 64).lower()
                    _allow_window_move = (
                        _node_name_l not in ("__content", "__clipper", "maincontainer", "scroll", "scrollcontainer")
                        and not any(k in _tgt_l for k in ("itementry_", "entry_", "blueprint", "modulebutton", "skill", "iconcontainer"))
                        and not any(k in _node_name_l for k in ("itementry_", "iconcontainer"))
                    )
                    if not dropped and not drag_data and _allow_window_move:
                        cur_w = node
                        for _ in range(12):
                            if cur_w is None:
                                break
                            if _is_top_level_window_node(cur_w):
                                try:
                                    wx, wy, ww, wh = _widget_abs_rect(cur_w)
                                    nx, ny, nw, nh = _widget_abs_rect(node)
                                    sx = hx if (hx is not None and hx > 0) else int(nx + nw // 2)
                                    sy = hy if (hy is not None and hy > 0) else int(ny + nh // 2)
                                    desk = getattr(uicore, "desktop", None)
                                    dw = int(getattr(desk, "width", 1280) or 1280) if desk is not None else 1280
                                    dh = int(getattr(desk, "height", 800) or 800) if desk is not None else 800
                                    if dx_to > 0 or dy_to > 0:
                                        new_left = max(0, min(max(0, dw - min(ww, dw) - 4), int(getattr(cur_w, "left", wx) or wx) + (dx_to - sx)))
                                        new_top = max(0, min(max(0, dh - min(wh, dh) - 4), int(getattr(cur_w, "top", wy) or wy) + (dy_to - sy)))
                                    else:
                                        new_left = max(48, min(max(48, dw - ww - 8), wx))
                                        new_top = max(8, min(max(8, dh - wh - 8), wy))
                                    cur_w.left = new_left
                                    cur_w.top = new_top
                                    result["moved_window"] = _safe_str(getattr(cur_w, "windowID", None) or getattr(cur_w, "name", ""), 64)
                                    result["new_pos"] = [new_left, new_top]
                                except Exception:
                                    pass
                                break
                            cur_w = getattr(cur_w, "parent", None)
                    if not dropped and "moved_window" not in result:
                        result["ok"] = False
                        result["action_ok"] = False
                        if drag_data:
                            result["error"] = (
                                "drag_widget on %r found GetDragData but no drop handler at (%s, %s)"
                                % (_safe_str(getattr(node, "name", "") or target, 64), dx_to, dy_to)
                            )
                        else:
                            result["error"] = (
                                "drag_widget on %r had no GetDragData drop target or movable Window ancestor"
                                % (_safe_str(getattr(node, "name", "") or target, 64),)
                            )

            elif atype == "wait":
                result["waited_ms"] = effective_wait_ms

            elif atype == "press_key":
                key_name = _to_utf8(action.get("key", "") or raw_cmd or target).strip()
                key_up = key_name.upper().replace(" ", "").replace("-", "+")
                key_cmd_map = {
                    "F1": "CmdActivateHighPowerSlot1",
                    "F2": "CmdActivateHighPowerSlot2",
                    "F3": "CmdActivateHighPowerSlot3",
                    "F4": "CmdActivateHighPowerSlot4",
                    "F5": "CmdActivateHighPowerSlot5",
                    "F6": "CmdActivateHighPowerSlot6",
                    "F7": "CmdActivateHighPowerSlot7",
                    "F8": "CmdActivateHighPowerSlot8",
                    "ALT+F1": "CmdActivateMediumPowerSlot1",
                    "ALT+F2": "CmdActivateMediumPowerSlot2",
                    "ALT+F3": "CmdActivateMediumPowerSlot3",
                    "ALT+F4": "CmdActivateMediumPowerSlot4",
                    "ALT+F5": "CmdActivateMediumPowerSlot5",
                    "ALT+F6": "CmdActivateMediumPowerSlot6",
                    "ALT+F7": "CmdActivateMediumPowerSlot7",
                    "ALT+F8": "CmdActivateMediumPowerSlot8",
                    "CTRL+F1": "CmdActivateLowPowerSlot1",
                    "CTRL+F2": "CmdActivateLowPowerSlot2",
                    "CTRL+F3": "CmdActivateLowPowerSlot3",
                    "CTRL+F4": "CmdActivateLowPowerSlot4",
                    "CTRL+F5": "CmdActivateLowPowerSlot5",
                    "CTRL+F6": "CmdActivateLowPowerSlot6",
                    "CTRL+F7": "CmdActivateLowPowerSlot7",
                    "CTRL+F8": "CmdActivateLowPowerSlot8",
                    "F9": "CmdToggleSolarSystemMap",
                    "F10": "CmdToggleMap",
                    "F11": "OpenMapBrowser",
                    "F12": "OpenHelp",
                    "ESCAPE": "OnEsc",
                    "ESC": "OnEsc",
                    "CTRL+SPACE": "CmdStopShip",
                    "ALT+C": "OpenCargoHoldOfActiveShip",
                    "ALT+F": "OpenFitting",
                    "ALT+G": "OpenCorporationPanel",
                    "ALT+E": "OpenPeopleAndPlaces",
                    "ALT+R": "OpenMarket",
                    "ALT+M": "OpenJournal",
                    "ALT+T": "OpenAssets",
                    "ALT+X": "OpenSkillsWindow",
                    "ALT+W": "OpenWallet",
                    "ALT+N": "OpenNotepad",
                    "ALT+I": "OpenIndustry",
                    "ALT+P": ("OpenProbeScanner",),
                    "ALT+D": ("OpenDirectionalScanner",),
                    "ALT+B": ("OpenFleet", "OpenContracts"),
                }
                cmd_svc = getattr(uicore, "cmd", None) if uicore is not None else None
                reg = getattr(uicore, "registry", None) if uicore is not None else None
                if key_up in ("RETURN", "ENTER", "KP_ENTER"):
                    focus = reg.GetFocus() if (reg is not None and hasattr(reg, "GetFocus")) else None
                    edit_f = _resolve_editable_widget(focus) if focus is not None else None
                    handled_ret = False
                    for cand_node in (edit_f, focus):
                        if cand_node is None:
                            continue
                        ctrl_f = getattr(cand_node, "controller", None)
                        for obj_t, mname in (
                            (ctrl_f, "on_return"),
                            (cand_node, "on_return"),
                            (cand_node, "OnReturn"),
                            (cand_node, "Confirm"),
                            (cand_node, "OnConfirm"),
                        ):
                            fn = getattr(obj_t, mname, None) if obj_t is not None else None
                            if callable(fn):
                                fn()
                                result["executed_cmd"] = "Return(%s.%s)" % (
                                    cand_node.__class__.__name__,
                                    mname,
                                )
                                handled_ret = True
                                break
                        if handled_ret:
                            break
                    if not handled_ret and focus is not None and callable(getattr(focus, "OnClick", None)):
                        focus.OnClick()
                        result["executed_cmd"] = "Return(OnClick:%s)" % (focus.__class__.__name__,)
                        handled_ret = True
                    if not handled_ret and cmd_svc is not None and hasattr(cmd_svc, "Confirm"):
                        try:
                            cmd_svc.Confirm()
                            result["executed_cmd"] = "cmd.Confirm"
                            handled_ret = True
                        except Exception:
                            pass
                    if not handled_ret:
                        result["executed_cmd"] = "Return(noop_no_focused_confirm)"
                elif key_up in ("TAB", "SHIFT+TAB"):
                    all_edits = []
                    def _collect_edits(n, d=0):
                        if n is None or d > 16 or not _is_pickable(n):
                            return
                        if _is_editable_input_node(n):
                            all_edits.append(n)
                        for ch in list(getattr(n, "children", []) or []):
                            _collect_edits(ch, d + 1)
                    if uicore is not None:
                        for _, lobj in _iter_visible_layers(uicore):
                            _collect_edits(lobj, 0)
                    if all_edits:
                        cur_focus = reg.GetFocus() if (reg is not None and hasattr(reg, "GetFocus")) else None
                        cur_edit = _resolve_editable_widget(cur_focus) if cur_focus is not None else None
                        if cur_edit in all_edits:
                            idx_cur = all_edits.index(cur_edit)
                            delta = -1 if key_up == "SHIFT+TAB" else 1
                            nxt_edit = all_edits[(idx_cur + delta) % len(all_edits)]
                        else:
                            nxt_edit = all_edits[-1] if key_up == "SHIFT+TAB" else all_edits[0]
                        if reg is not None and hasattr(reg, "SetFocus"):
                            reg.SetFocus(nxt_edit)
                        result["executed_cmd"] = "%s(focused:%s)" % (
                            key_up,
                            _safe_str(getattr(nxt_edit, "name", nxt_edit.__class__.__name__), 48),
                        )
                    else:
                        tab_cmd = "OnShiftTab" if key_up == "SHIFT+TAB" else "OnTab"
                        tab_fn = getattr(cmd_svc, tab_cmd, None) if cmd_svc is not None else None
                        if callable(tab_fn):
                            tab_fn()
                            result["executed_cmd"] = tab_cmd
                        else:
                            result["executed_cmd"] = "%s(noop_no_visible_editable)" % (key_up,)
                else:
                    raw_mapped = key_cmd_map.get(key_up, key_name)
                    if isinstance(raw_mapped, tuple):
                        resolved_cmd = next((c for c in raw_mapped if cmd_svc is not None and hasattr(cmd_svc, c)), raw_mapped[0])
                    else:
                        resolved_cmd = raw_mapped
                    if cmd_svc is not None and hasattr(cmd_svc, resolved_cmd):
                        if resolved_cmd.startswith("Open") or "Toggle" in resolved_cmd:
                            _close_context_menus_if_outside(None)
                            _dismiss_pinned_tooltip_if_outside(None)
                        elif resolved_cmd == "OnEsc":
                            _dismiss_pinned_tooltip_if_outside(None)
                        getattr(cmd_svc, resolved_cmd)()
                        if resolved_cmd == "OnEsc":
                            _dismiss_pinned_tooltip_if_outside(None)
                        if getattr(cmd_svc, "combatFunctionLoaded", None) is not None and hasattr(cmd_svc, "UnloadCombatCommand"):
                            H._sleep_ms(50)
                            try:
                                cmd_svc.UnloadCombatCommand()
                            except Exception:
                                pass
                            if resolved_cmd.startswith("CmdActivate"):
                                result["ok"] = False
                                result["error"] = "Command %s requires a locked target (loaded targeting cursor); call lock_target first" % (resolved_cmd,)
                        result["executed_cmd"] = resolved_cmd
                    else:
                        result["ok"] = False
                        result["error"] = "key/cmd %r (resolved=%r) not found on uicore.cmd" % (key_name, resolved_cmd)

            elif atype == "type_text":
                explicit_xy = bool(
                    action.get("x") is not None
                    and action.get("y") is not None
                    and (int(action["x"]) > 0 or int(action["y"]) > 0)
                )
                clear_requested = bool(action.get("clear"))
                raw_txt_input = action.get("text")
                if raw_txt_input in (None, ""):
                    raw_txt_input = action.get("command") or action.get("slash_cmd")
                clear_only = bool(clear_requested and raw_txt_input in (None, ""))
                used_target_as_text = False
                if clear_only:
                    raw_txt_input = ""
                elif raw_txt_input in (None, ""):
                    if raw_target and (
                        "/" in raw_target
                        or "_" in raw_target
                        or (
                            not explicit_xy
                            and _resolve_editable_widget(_find_widget(raw_target, layers)) is not None
                        )
                    ):
                        result["ok"] = False
                        result["error"] = "type_text targeting widget %r requires non-empty 'command' or 'text'" % (raw_target,)
                        return
                    raw_target_unstripped = _to_utf8(action.get("target") or "")
                    raw_txt_input = raw_target_unstripped or raw_target
                    used_target_as_text = True
                u_txt = _to_unicode(raw_txt_input)
                should_submit = (
                    clear_only
                    or bool(action.get("submit"))
                    or u_txt.endswith(u"\n")
                    or u_txt.endswith(u"\r")
                    or u_txt.endswith(u"\\n")
                    or u_txt.endswith(u"\\r")
                )
                while u_txt.endswith((u"\n", u"\r", u"\\n", u"\\r")):
                    if u_txt.endswith(u"\\r\\n"):
                        u_txt = u_txt[:-4]
                    elif u_txt.endswith((u"\\n", u"\\r")):
                        u_txt = u_txt[:-2]
                    else:
                        u_txt = u_txt.rstrip(u"\r\n")
                reg = getattr(uicore, "registry", None) if uicore is not None else None
                edit_node = None
                explicit_target = bool(
                    not used_target_as_text
                    and raw_target
                    and (clear_requested or action.get("text") or raw_txt_input or raw_cmd or "/" in raw_target or "_" in raw_target)
                )
                if explicit_target:
                    cand = _find_widget(raw_target, layers)
                    edit_node = _resolve_editable_widget(cand)
                if edit_node is None and explicit_xy:
                    cand = _find_widget_at_xy(int(action["x"]), int(action["y"]), layers)
                    edit_node = _resolve_editable_widget(cand)
                if edit_node is None and not explicit_target and not explicit_xy:
                    focus = reg.GetFocus() if (reg is not None and hasattr(reg, "GetFocus")) else None
                    edit_node = _resolve_editable_widget(focus)
                if edit_node is None and raw_target and not explicit_target and not used_target_as_text:
                    cand = _find_widget(raw_target, layers)
                    edit_node = _resolve_editable_widget(cand)
                if edit_node is None and not explicit_target and not explicit_xy:
                    edit_node = _find_any_visible_editable(layers)
                preserve_existing = bool(u_txt == u"" and should_submit and not clear_requested)
                wrote_txt, write_err = _write_editable_widget_text(
                    edit_node,
                    u_txt,
                    reg=reg,
                    preserve_existing=preserve_existing,
                )
                if wrote_txt:
                    result["typed_into"] = _safe_str(getattr(edit_node, "name", ""), 64)
                    if u_txt == u"" and clear_requested:
                        for clr_obj in (edit_node, getattr(edit_node, "parent", None)):
                            clr_fn = getattr(clr_obj, "ClearFilter", None) if clr_obj is not None else None
                            if callable(clr_fn):
                                try:
                                    clr_fn()
                                except Exception:
                                    pass
                    if should_submit:
                        if _is_eveui_text_field(edit_node):
                            submit_cands = (
                                (edit_node.controller, "on_return"),
                                (edit_node, "on_return"),
                                (edit_node, "OnReturn"),
                                (edit_node, "Confirm"),
                            )
                        else:
                            submit_cands = (
                                (edit_node, "OnReturn"),
                                (edit_node, "Confirm"),
                                (edit_node, "OnConfirm"),
                            )
                        _invoke_text_submit_candidates(submit_cands, result)
                elif write_err not in ("missing edit widget", "widget lacks text input interface"):
                    result["ok"] = False
                    result["error"] = write_err
                    return
                else:
                    result["ok"] = False
                    result["error"] = "no editable input widget found for target=%r" % (raw_target,)

            elif atype == "set_clipboard":
                raw_clip = action.get("text")
                if raw_clip in (None, ""):
                    raw_clip = action.get("command")
                if raw_clip is None or not isinstance(raw_clip, _TEXT_TYPES):
                    result["ok"] = False
                    result["error"] = "set_clipboard requires non-empty string 'text'"
                    return
                u_clip = _to_unicode(raw_clip)
                if not u_clip.strip():
                    result["ok"] = False
                    result["error"] = "set_clipboard requires non-empty string 'text'"
                    return
                clip_set = False
                try:
                    import blue as _blue_clip
                    pyos_mod = getattr(_blue_clip, "pyos", None)
                    set_fn = getattr(pyos_mod, "SetClipboardData", None) if pyos_mod is not None else None
                    if callable(set_fn):
                        set_fn(u_clip)
                        clip_set = True
                except Exception as clip_exc:
                    result["ok"] = False
                    result["error"] = "set_clipboard failed: %r" % (clip_exc,)
                    return
                if not clip_set:
                    result["ok"] = False
                    result["error"] = "blue.pyos.SetClipboardData unavailable"
                    return
                result["clipboard_chars"] = len(u_clip)

            elif atype == "run_slash":
                scmd = _to_utf8(
                    action.get("slash_cmd", "")
                    or (target if target.startswith("/") else "")
                    or raw_cmd
                    or target
                    or "/whoami"
                )
                try:
                    res = _run_gm_slash(sm, scmd)
                    if scmd.strip().lower().split()[:1] == ["/cleartimers"]:
                        if hasattr(H, "_clear_session_timer"):
                            H._clear_session_timer(sm, raise_on_error=False)
                        if sess is not None and hasattr(sess, "nextSessionChange"):
                            try:
                                # Keep a Python 2 long(0) so both DoSimClockRebase (+= delta_long) and FmtDateEng (requires long) work.
                                sess.nextSessionChange = getattr(__builtin__, "long", int)(0)
                            except Exception:
                                pass
                    result["slash_cmd"] = scmd
                    result["slash_result"] = _safe_str(res if isinstance(res, str) else repr(res), 2000)
                    try:
                        _sid = None
                        if isinstance(res, dict):
                            _sid = res.get("spawnedID") or res.get("npcID") or res.get("itemID")
                        elif res is not None:
                            _sid = (
                                getattr(res, "spawnedID", None)
                                or getattr(res, "npcID", None)
                                or getattr(res, "itemID", None)
                            )
                        if _sid:
                            result["spawned_id"] = int(_sid)
                    except Exception:
                        pass
                except Exception as exc:
                    result["ok"] = False
                    result["error"] = "slash %r raised: %r" % (scmd, exc)

            elif atype == "station_command":
                sub = target.lower()
                if sub == "undock":
                    try:
                        vs = sm.GetService("viewState") if sm is not None else None
                        sec_vi = getattr(vs, "secondaryInfo", None) if vs is not None else None
                        if sec_vi is not None:
                            sec_name = _safe_str(getattr(sec_vi, "name", ""), 48)
                            if sec_name:
                                vs.CloseSecondaryView(sec_name)
                    except Exception:
                        pass
                    H._undock_ship(sm, allow_time_control=allow_time_control)
                    result["undocked"] = True
                elif sub == "open_plex_store":
                    result.update(_open_client_window(sm, "nes"))
                elif sub == "create_skill_plan":
                    sp_svc = sm.GetService("skillPlanSvc")
                    plans = sp_svc.GetAllPersonal()
                    result["personal_plans_count"] = len(plans) if plans is not None else 0
                elif sub == "inject_and_train_skill":
                    skill_tid = int(action.get("type_id", 3300) or 3300)
                    try:
                        sq_svc = sm.GetService("skillqueue")
                    except Exception:
                        sq_svc = getattr(sm, "services", {}).get("skillqueue") or getattr(sm, "services", {}).get("skillQueue")
                    cur_lvl = 0
                    sk_obj = None
                    existing_q = []
                    try:
                        sk_svc = sm.GetService("skills")
                        sk_obj = sk_svc.GetSkill(skill_tid) if (sk_svc is not None and hasattr(sk_svc, "GetSkill")) else None
                        if sk_obj is not None:
                            cur_lvl = int(
                                getattr(sk_obj, "trainedSkillLevel", None)
                                or getattr(sk_obj, "skillLevel", None)
                                or getattr(sk_obj, "effectiveSkillLevel", 0)
                                or 0
                            )
                        if sq_svc is not None and hasattr(sq_svc, "GetQueue"):
                            for q_entry in list(sq_svc.GetQueue() or []):
                                q_tid = int(getattr(q_entry, "trainingTypeID", getattr(q_entry, "typeID", 0)) or 0)
                                q_lvl = int(getattr(q_entry, "trainingToLevel", getattr(q_entry, "level", 0)) or 0)
                                if q_tid > 0 and q_lvl > 0:
                                    existing_q.append((q_tid, q_lvl))
                                if q_tid == skill_tid and q_lvl > cur_lvl:
                                    cur_lvl = q_lvl
                    except Exception:
                        pass
                    if sk_obj is None:
                        purchased = sm.RemoteSvc("skillMgr2").PurchaseSkills([skill_tid])
                        for _ in range(10):
                            try:
                                if sk_svc is not None and hasattr(sk_svc, "GetSkill") and sk_svc.GetSkill(skill_tid) is not None:
                                    break
                            except Exception:
                                pass
                            try:
                                blue.pyos.synchro.SleepWallclock(50)
                            except Exception:
                                pass
                    else:
                        purchased = "already_injected"
                    target_lvl = min(5, max(1, cur_lvl + 1))
                    new_q = list(existing_q) + [(skill_tid, target_lvl)]
                    if cur_lvl >= 5:
                        result["already_max_level"] = 5
                    elif sq_svc is not None and hasattr(sq_svc, "BeginTransaction"):
                        try:
                            if not sq_svc.IsTransactionOpen():
                                sq_svc.BeginTransaction()
                            try:
                                sq_svc.AddSkillToQueue(skill_tid, target_lvl)
                            except Exception as _inner_sq_exc:
                                if getattr(_inner_sq_exc, "msg", None) == "QueueSkillNotUploaded" and sk_obj is None:
                                    try:
                                        blue.pyos.synchro.SleepWallclock(150)
                                    except Exception:
                                        pass
                                    try:
                                        if sq_svc.IsTransactionOpen() and hasattr(sq_svc, "RollbackTransaction"):
                                            sq_svc.RollbackTransaction()
                                        sq_svc.BeginTransaction()
                                    except Exception:
                                        pass
                                    sq_svc.AddSkillToQueue(skill_tid, target_lvl)
                                else:
                                    raise
                            sq_svc.CommitTransaction(activate=True)
                        except Exception as _sq_exc:
                            try:
                                if sq_svc.IsTransactionOpen() and hasattr(sq_svc, "RollbackTransaction"):
                                    sq_svc.RollbackTransaction()
                            except Exception:
                                pass
                            if _sq_exc.__class__.__name__ == "UserError":
                                raise
                            sm.RemoteSvc("skillMgr2").SaveSkillQueue(new_q, True)
                    else:
                        sm.RemoteSvc("skillMgr2").SaveSkillQueue(new_q, True)
                    result["trained_skill_type_id"] = skill_tid
                    result["trained_to_level"] = target_lvl
                    result["purchased"] = repr(purchased)[:120]
                elif sub == "buy_free_plex_pack":
                    fc = sm.RemoteSvc("FastCheckoutService")
                    offers_res = fc.GetOffersForUser()
                    offers = offers_res.get("offers", []) if isinstance(offers_res, dict) else getattr(offers_res, "offers", [])
                    free_offer = next((o for o in (offers or []) if float(o.get("price", 1.0)) == 0.0), None)
                    if free_offer:
                        buy_res = fc.BuyOffer(int(free_offer["offerId"]), 1)
                        result["buy_offer_result"] = repr(buy_res)[:160]
                    else:
                        result["ok"] = False
                        result["error"] = "no $0.00 FastCheckout PLEX offer found"
                elif sub == "buy_nes_offer":
                    st = sm.RemoteSvc("storeManager")
                    offers = st.get_offers() or []
                    if offers:
                        oid = int(getattr(offers[0], "offerID", offers[0].get("offerID", 1) if isinstance(offers[0], dict) else 1))
                        res = st.buy_offer(oid, "PLX", 1)
                        result["nes_buy_result"] = repr(res)[:160]
                elif sub == "repair_all":
                    sess = getattr(__builtin__, "session", None)
                    ship_id = int(getattr(sess, "shipid", 0) or 0)
                    if ship_id:
                        rep = sm.RemoteSvc("repairSvc").GetRepairQuote([ship_id])
                        result["repair_quote"] = repr(rep)[:120]
                else:
                    result["ok"] = False
                    result["error"] = "unknown station_command %r" % (sub,)

            elif atype == "space_command":
                sub = target.lower()
                try:
                    vs = sm.GetService("viewState") if sm is not None else None
                    sec_vi = getattr(vs, "secondaryInfo", None) if vs is not None else None
                    if sec_vi is not None:
                        sec_name = _safe_str(getattr(sec_vi, "name", ""), 48)
                        if sec_name:
                            vs.CloseSecondaryView(sec_name)
                except Exception:
                    pass
                sess = getattr(__builtin__, "session", None)
                sys_id = int(getattr(sess, "solarsystemid", 0) or 0) if sess is not None else 0
                is_docked = bool(
                    sess is not None
                    and (getattr(sess, "stationid", None) or getattr(sess, "structureid", None))
                )
                item_id = int(action.get("item_id", 0) or 0)
                dist = float(action.get("distance", 0.0) or 0.0)
                if is_docked:
                    result["ok"] = False
                    result["error"] = "cannot run space_command while docked"
                elif not sys_id:
                    result["ok"] = False
                    result["error"] = "cannot run space_command while not in space (no active solarsystemid)"
                else:
                    if (
                        sub in ("warp_to", "align_to", "approach", "orbit", "keep_at_range", "dock", "jump_gate")
                        and not _action_expects_in_warp_rejection(action)
                    ):
                        _wait_active_warp_before_command(
                            sm,
                            allow_time_control=allow_time_control,
                            cancel_check=lambda: cancel_flag[0],
                        )
                        if _abort_if_cancelled():
                            return
                        sess = getattr(__builtin__, "session", None)
                        sys_id = int(getattr(sess, "solarsystemid", 0) or 0) if sess is not None else 0
                    beyonce = H._get_beyonce(sm, sys_id)
                    michelle = sm.GetService("michelle")
                    bp = michelle.GetBallpark() if michelle is not None else None
                    if not item_id and sub not in ("jump_gate", "stop") and bp is not None:
                        sid = int(getattr(sess, "shipid", 0) or 0) if sess is not None else 0
                        item_id, resolve_err = _resolve_space_command_item_id(bp, sid, sub, raw_target)
                        if resolve_err:
                            result["ok"] = False
                            result["error"] = resolve_err
                    if not result.get("ok", True):
                        pass
                    elif sub == "warp_to":
                        _WARP_TELEMETRY["last_warp_saw_mode3"] = False
                        _WARP_TELEMETRY["last_warp_saw_fx_warping"] = False
                        _WARP_TELEMETRY["last_warp_saw_signal"] = False
                        _WARP_TELEMETRY["last_warp_peak_speed_mps"] = 0.0
                        _WARP_TELEMETRY["last_warp_samples"] = []
                        result["warp_target_id"] = int(item_id)
                        beyonce.CmdWarpToStuff("item", int(item_id), float(dist))
                        # Sample real-time warp tunnel & ball mode over 3.2 seconds WITHOUT instant 240s clock skip!
                        _req_bursts = list(action.get("burst_paths") or [])
                        _captured_bursts = []
                        _burst_ticks = (1, 3, 6)
                        for _w_idx in range(8):
                            H._sleep_sim_ms(400)
                            smp = _sample_ego_warp_state(sm)
                            _WARP_TELEMETRY["last_warp_samples"].append(smp)
                            if smp["mode"] == 3:
                                _WARP_TELEMETRY["last_warp_saw_mode3"] = True
                            if "effects.Warping" in smp["fx_activations"] or smp["has_warp_dest_cache"]:
                                _WARP_TELEMETRY["last_warp_saw_fx_warping"] = True
                            if smp["speed_mps"] > _WARP_TELEMETRY["last_warp_peak_speed_mps"]:
                                _WARP_TELEMETRY["last_warp_peak_speed_mps"] = smp["speed_mps"]
                            if _req_bursts and _w_idx in _burst_ticks:
                                _bp_out = _req_bursts.pop(0)
                                try:
                                    _bres = _capture_trinity_screenshot(_bp_out, skip_sleep=True)
                                    if isinstance(_bres, dict) and _bres.get("ok"):
                                        _captured_bursts.append(_bp_out)
                                except Exception:
                                    pass
                        if _captured_bursts:
                            result["captured_burst_paths"] = _captured_bursts
                        result["warp_target_id"] = int(item_id)
                        result["warp_realtime_telemetry"] = {
                            "saw_mode3": _WARP_TELEMETRY["last_warp_saw_mode3"],
                            "saw_fx_warping": _WARP_TELEMETRY["last_warp_saw_fx_warping"],
                            "saw_signal": _WARP_TELEMETRY["last_warp_saw_signal"],
                            "warp_signal_count": 1 if _WARP_TELEMETRY["last_warp_saw_signal"] else 0,
                            "started_count": int(_WARP_TELEMETRY.get("started_count", 0) or 0),
                            "finished_count": int(_WARP_TELEMETRY.get("finished_count", 0) or 0),
                            "in_warp": bool(_WARP_TELEMETRY.get("in_warp", False)),
                            "peak_speed_mps": _WARP_TELEMETRY["last_warp_peak_speed_mps"],
                        }
                        result["warp_telemetry"] = result["warp_realtime_telemetry"]
                    elif sub in ("align_to", "approach", "orbit", "keep_at_range", "stop"):
                        if sub == "align_to":
                            beyonce.CmdAlignTo(int(item_id))
                            want_modes = (0, 1)
                        elif sub == "approach":
                            beyonce.CmdFollowBall(int(item_id), 50.0)
                            want_modes = (1,)
                        elif sub == "orbit":
                            beyonce.CmdOrbit(int(item_id), float(dist or 5000.0))
                            want_modes = (4,)
                        elif sub == "keep_at_range":
                            beyonce.CmdFollowBall(int(item_id), float(dist or 10000.0))
                            want_modes = (1,)
                        else:
                            beyonce.CmdStop()
                            want_modes = (2,)
                        try:
                            sess_m = getattr(__builtin__, "session", None)
                            sid_m = int(getattr(sess_m, "shipid", 0) or 0) if sess_m is not None else 0
                            mich_m = sm.services.get("michelle") if hasattr(sm, "services") else None
                            deadline_m = time.time() + 2.2
                            while sid_m and mich_m is not None and time.time() < deadline_m:
                                bp_m = mich_m.GetBallpark()
                                ball_m = bp_m.GetBall(sid_m) if bp_m is not None else None
                                raw_mode = getattr(ball_m, "mode", None) if ball_m is not None else None
                                if raw_mode is not None and int(raw_mode) in want_modes:
                                    break
                                H._sleep_sim_ms(100)
                        except Exception:
                            pass
                    elif sub == "dock":
                        dock_id = int(item_id or 60003760)
                        sess_d = getattr(__builtin__, "session", None)
                        sid_d = int(getattr(sess_d, "shipid", 0) or 0) if sess_d is not None else 0
                        mich_d = sm.services.get("michelle") if hasattr(sm, "services") else None
                        bp_d = mich_d.GetBallpark() if (sid_d and mich_d is not None) else None
                        H._wait_view_settled(sm)
                        pre_clear_ok = (
                            bool(H._clear_session_timer(sm, raise_on_error=False))
                            if allow_time_control
                            else False
                        )
                        dock_started_at = time.time()
                        tc_state = {
                            "short_loop": bool(pre_clear_ok),
                            "clear_ok": bool(pre_clear_ok),
                        }
                        def _dock_loop_deadline():
                            return dock_started_at + (18.5 if tc_state["short_loop"] else 35.0)
                        def _dock_surf_dist():
                            cur_bp = mich_d.GetBallpark() if (sid_d and mich_d is not None) else bp_d
                            if cur_bp is None or not hasattr(cur_bp, "GetBall"):
                                return None
                            cur_tb = cur_bp.GetBall(dock_id)
                            if cur_tb is None:
                                return None
                            if hasattr(cur_bp, "GetSurfaceDist") and sid_d:
                                try:
                                    val = float(cur_bp.GetSurfaceDist(int(sid_d), dock_id))
                                    if val >= 0.0:
                                        return val
                                except Exception:
                                    pass
                            try:
                                raw_sd = getattr(cur_tb, "surfaceDist", None)
                                if raw_sd is not None:
                                    val = float(raw_sd)
                                    if val >= 0.0:
                                        return val
                            except Exception:
                                pass
                            return None
                        def _approach_dock_within(limit_m, max_iters):
                            beyonce.CmdFollowBall(dock_id, 0.0)
                            cur_sd = _dock_surf_dist()
                            steps = 0
                            while steps < (max_iters if tc_state["short_loop"] else max(max_iters, 50)):
                                if time.time() >= _dock_loop_deadline():
                                    break
                                if cur_sd is not None and cur_sd <= float(limit_m):
                                    break
                                if allow_time_control:
                                    adv_secs = 15 if (cur_sd is not None and cur_sd > 12000.0) else (10 if (cur_sd is not None and cur_sd > 4500.0) else 8)
                                    adv_ok = bool(H._advance_clock(sm, None, adv_secs, raise_on_error=False))
                                    tc_state["short_loop"] = adv_ok
                                    H._sleep_sim_ms(200 if adv_ok else 500)
                                else:
                                    H._sleep_sim_ms(500)
                                steps += 1
                                cur_sd = _dock_surf_dist()
                            tc_state["clear_ok"] = (
                                bool(H._clear_session_timer(sm, raise_on_error=False))
                                if allow_time_control
                                else False
                            )
                            return steps
                        def _already_docked():
                            s_cur = getattr(__builtin__, "session", None)
                            if s_cur is None:
                                return False
                            return bool(
                                getattr(s_cur, "stationid", None)
                                or getattr(s_cur, "structureid", None)
                                or getattr(s_cur, "solarsystemid", None) is None
                            )

                        pending_dock_exc = None
                        if not _already_docked():
                            bp_d = mich_d.GetBallpark() if (sid_d and mich_d is not None) else None
                            target_ball_d = bp_d.GetBall(dock_id) if (bp_d is not None and hasattr(bp_d, "GetBall")) else None
                            surf_d = _dock_surf_dist()
                            warp_too_short = False
                            if (bp_d is not None and target_ball_d is None) or (surf_d is not None and surf_d >= 150000.0):
                                try:
                                    beyonce.CmdWarpToStuff("item", dock_id, 0.0)
                                except Exception as warp_exc:
                                    warp_msg = str(warp_exc)
                                    if "MonikerSessionCheckFailure" in warp_msg and _already_docked():
                                        warp_too_short = False
                                    elif "WarpDistanceTooShort" not in warp_msg and "WarpTooShort" not in warp_msg:
                                        raise
                                    else:
                                        warp_too_short = True
                                if not warp_too_short and not _already_docked():
                                    warp_adv_ok = (
                                        bool(H._advance_clock(sm, None, 180, raise_on_error=False))
                                        if allow_time_control
                                        else False
                                    )
                                    tc_state["short_loop"] = warp_adv_ok
                                    H._sleep_sim_ms(400)
                                    H._wait_warp_fx_settled(
                                        sm,
                                        timeout_sec=(8.0 if warp_adv_ok else 35.0),
                                        allow_time_control=bool(allow_time_control and warp_adv_ok),
                                    )
                                    surf_d = _dock_surf_dist()
                            if not _already_docked():
                                if warp_too_short or (surf_d is not None and surf_d > 2400.0):
                                    _approach_dock_within(2200.0, 12)
                                if not allow_time_control or not tc_state["clear_ok"]:
                                    H._wait_session_timer_clear(max_wait_sec=12.0)
                                try:
                                    sm.RemoteSvc("stationSvc").Dock(dock_id)
                                except Exception as dock_exc:
                                    if "OutsideDockingPerimeter" not in str(dock_exc) and "DockingApproach" not in str(dock_exc):
                                        raise
                                    pending_dock_exc = dock_exc
                                    advanced = _approach_dock_within(2000.0, 10)
                                    if advanced > 0:
                                        try:
                                            sm.RemoteSvc("stationSvc").Dock(dock_id)
                                            pending_dock_exc = None
                                        except Exception as retry_exc:
                                            if "OutsideDockingPerimeter" not in str(retry_exc) and "DockingApproach" not in str(retry_exc):
                                                raise
                                            pending_dock_exc = retry_exc
                                    if pending_dock_exc is not None:
                                        # GetSurfaceDist/surfaceDist can report stale <=2000m (e.g. 0.0 on
                                        # large stations) while server perimeter check still rejects Dock.
                                        # Advance simulation with CmdFollowBall active and retry Dock
                                        # within dock_loop_deadline instead of stopping at 0 iterations.
                                        retry_idx = 0
                                        while retry_idx < (8 if tc_state["short_loop"] else 16):
                                            retry_idx += 1
                                            if time.time() >= _dock_loop_deadline():
                                                break
                                            if allow_time_control:
                                                adv_ok = bool(H._advance_clock(sm, None, 12, raise_on_error=False))
                                                tc_state["short_loop"] = adv_ok
                                                H._sleep_sim_ms(200 if adv_ok else 600)
                                                clear_ok = bool(H._clear_session_timer(sm, raise_on_error=False))
                                                tc_state["clear_ok"] = clear_ok
                                                if not clear_ok:
                                                    H._wait_session_timer_clear(max_wait_sec=4.0)
                                            else:
                                                H._sleep_sim_ms(600)
                                                H._wait_session_timer_clear(max_wait_sec=4.0)
                                            try:
                                                sm.RemoteSvc("stationSvc").Dock(dock_id)
                                                pending_dock_exc = None
                                                break
                                            except Exception as retry_exc:
                                                if "OutsideDockingPerimeter" not in str(retry_exc) and "DockingApproach" not in str(retry_exc):
                                                    raise
                                                pending_dock_exc = retry_exc
                                    if pending_dock_exc is not None:
                                        raise pending_dock_exc
                        dl_d = time.time() + (10.0 if (allow_time_control and tc_state["clear_ok"]) else 16.0)
                        while time.time() < dl_d:
                            sess_d = getattr(__builtin__, "session", None)
                            if (
                                (getattr(sess_d, "stationid", None) == dock_id or getattr(sess_d, "structureid", None) == dock_id)
                                and not getattr(sess_d, "mutating", 0)
                                and getattr(sess_d, "changing", None) is None
                            ):
                                break
                            H._sleep_ms(100)
                        if allow_time_control:
                            H._clear_session_timer(sm, raise_on_error=False)
                        H._ensure_view(sm, "hangar")
                    elif sub == "jump_gate":
                        sess_j = getattr(__builtin__, "session", None)
                        sid_j = int(getattr(sess_j, "shipid", 0) or 0) if sess_j is not None else 0
                        pre_sys = (
                            getattr(sess_j, "solarsystemid2", None)
                            or getattr(sess_j, "solarsystemid", None)
                        )
                        gate_id = int(item_id or 0)
                        slims_j = getattr(bp, "slimItems", {}) if bp is not None else {}
                        if (
                            gate_id
                            and action.get("_inferred_item_id")
                            and isinstance(slims_j, dict)
                            and slims_j
                            and gate_id not in slims_j
                        ):
                            gate_id = 0
                        if not gate_id and bp is not None:
                            q_low = _to_utf8(action.get("target") or "").strip().lower()
                            slims_j = slims_j or {}
                            is_generic_q = q_low in ("", "stargate", "gate", "nearest", "any")
                            cands = []
                            unmatched = []
                            for bid, slim in slims_j.items():
                                if int(bid) == sid_j or int(getattr(slim, "groupID", 0) or 0) != 10:
                                    continue
                                gname = _safe_str(_resolve_ball_name(slim, bid), 64)
                                b_j = bp.GetBall(bid)
                                bdist = _resolve_ball_surface_dist(bp, sid_j, bid, ball=b_j)
                                if is_generic_q:
                                    cands.append((0, bdist, int(bid), gname))
                                else:
                                    st_tier = _match_stargate_target_tier(slim, gname, q_low)
                                    if st_tier is not None:
                                        cands.append((st_tier, bdist, int(bid), gname))
                                    else:
                                        unmatched.append((bdist, gname))
                            if cands:
                                cands.sort(key=lambda t: (t[0], t[1], t[2]))
                                gate_id = cands[0][2]
                                result["resolved_gate_name"] = cands[0][3]
                            elif unmatched:
                                unmatched.sort(key=lambda t: t[0])
                                avail = ", ".join(t[1] for t in unmatched[:6])
                                result["ok"] = False
                                result["error"] = "no Stargate matching %r (available: %s)" % (action.get("target"), avail)
                        if not gate_id and not result.get("error"):
                            result["ok"] = False
                            result["error"] = "no Stargate (groupID=10) found in solar system ballpark"
                        elif gate_id:
                            mich_j = sm.GetService("michelle")
                            bp_j = mich_j.GetBallpark() if mich_j is not None else None
                            target_ball_j = bp_j.GetBall(gate_id) if (bp_j is not None and hasattr(bp_j, "GetBall")) else None
                            surf_j = None
                            if target_ball_j is not None:
                                try:
                                    if bp_j is not None and hasattr(bp_j, "GetSurfaceDist") and sid_j:
                                        surf_j = float(bp_j.GetSurfaceDist(int(sid_j), gate_id))
                                    else:
                                        surf_j = float(getattr(target_ball_j, "surfaceDist", 0.0) or 0.0)
                                except Exception:
                                    surf_j = None
                            warp_too_short_j = False
                            warp_adv_ok_j = bool(allow_time_control)
                            did_warp_j = False
                            if (bp_j is not None and target_ball_j is None) or (surf_j is not None and surf_j >= 150000.0):
                                try:
                                    beyonce.CmdWarpToStuff("item", gate_id, 0.0)
                                except Exception as warp_exc_j:
                                    if "WarpDistanceTooShort" not in str(warp_exc_j) and "WarpTooShort" not in str(warp_exc_j):
                                        raise
                                    warp_too_short_j = True
                                if not warp_too_short_j:
                                    did_warp_j = True
                                    warp_adv_ok_j = (
                                        bool(H._advance_clock(sm, None, 180, raise_on_error=False))
                                        if allow_time_control
                                        else False
                                    )
                                    H._sleep_sim_ms(400)
                                    H._wait_warp_fx_settled(
                                        sm,
                                        timeout_sec=(8.0 if warp_adv_ok_j else 35.0),
                                        allow_time_control=bool(allow_time_control and warp_adv_ok_j),
                                    )
                                    bp_j = mich_j.GetBallpark() if mich_j is not None else None
                                    target_ball_j = bp_j.GetBall(gate_id) if (bp_j is not None and hasattr(bp_j, "GetBall")) else None
                                    surf_j = None
                                    if target_ball_j is not None:
                                        try:
                                            if bp_j is not None and hasattr(bp_j, "GetSurfaceDist") and sid_j:
                                                surf_j = float(bp_j.GetSurfaceDist(int(sid_j), gate_id))
                                            else:
                                                surf_j = float(getattr(target_ball_j, "surfaceDist", 0.0) or 0.0)
                                        except Exception:
                                            surf_j = None
                            if warp_too_short_j or surf_j is None or surf_j > 2400.0:
                                beyonce.CmdFollowBall(gate_id, 0.0)
                                approach_tc_ok = bool(warp_adv_ok_j) if did_warp_j else bool(allow_time_control)
                                gate_started_at = time.time()
                                gate_step = 0
                                while gate_step < (14 if approach_tc_ok else 50):
                                    if time.time() >= gate_started_at + (18.0 if approach_tc_ok else 25.0):
                                        break
                                    gate_step += 1
                                    if allow_time_control:
                                        step_adv_ok = bool(H._advance_clock(sm, None, 8, raise_on_error=False))
                                        approach_tc_ok = step_adv_ok
                                        H._sleep_sim_ms(200 if step_adv_ok else 500)
                                    else:
                                        H._sleep_sim_ms(500)
                                    target_ball_j = bp_j.GetBall(gate_id) if (bp_j is not None and hasattr(bp_j, "GetBall")) else None
                                    if target_ball_j is not None:
                                        try:
                                            cur_sd_j = (
                                                float(bp_j.GetSurfaceDist(int(sid_j), gate_id))
                                                if (bp_j is not None and hasattr(bp_j, "GetSurfaceDist") and sid_j)
                                                else float(getattr(target_ball_j, "surfaceDist", 0.0) or 0.0)
                                            )
                                            if cur_sd_j <= 2200.0:
                                                break
                                        except Exception:
                                            pass
                            jump_clear_ok = (
                                bool(H._clear_session_timer(sm, raise_on_error=False))
                                if allow_time_control
                                else False
                            )
                            if not jump_clear_ok:
                                H._wait_session_timer_clear(max_wait_sec=12.0)
                            beyonce.CmdStargateJump(gate_id)
                            dl_j = time.time() + (12.0 if jump_clear_ok else 18.0)
                            post_sys = pre_sys
                            while time.time() < dl_j:
                                sess_now = getattr(__builtin__, "session", None)
                                cur_sys = (
                                    getattr(sess_now, "solarsystemid2", None)
                                    or getattr(sess_now, "solarsystemid", None)
                                )
                                if (
                                    cur_sys is not None
                                    and cur_sys != pre_sys
                                    and not getattr(sess_now, "mutating", 0)
                                    and getattr(sess_now, "changing", None) is None
                                ):
                                    post_sys = cur_sys
                                    break
                                H._sleep_sim_ms(200)
                            if allow_time_control:
                                H._clear_session_timer(sm, raise_on_error=False)
                            H._wait_view_settled(sm)
                            for _ in range(20):
                                bp_done = mich_j.GetBallpark() if mich_j is not None else None
                                slims_done = getattr(bp_done, "slimItems", None) if bp_done is not None else None
                                if (
                                    bp_done is not None
                                    and isinstance(slims_done, dict)
                                    and (
                                        any(int(getattr(s, "groupID", 0) or 0) == 10 for s in slims_done.values())
                                        or len(slims_done) > 1
                                    )
                                ):
                                    break
                                H._sleep_sim_ms(150)
                            sess_final = getattr(__builtin__, "session", None)
                            post_sys = (
                                getattr(sess_final, "solarsystemid2", None)
                                or getattr(sess_final, "solarsystemid", None)
                            )
                            result["jump_gate_id"] = gate_id
                            result["from_system_id"] = pre_sys
                            result["to_system_id"] = post_sys
                            if post_sys == pre_sys:
                                result["ok"] = False
                                result["error"] = "jump_gate did not change solar system (still %r)" % (pre_sys,)
                    elif sub == "lock_target":
                        tid = int(item_id)
                        tgt_svc = sm.GetService("target")
                        is_fully_locked = False
                        is_targeting = False
                        try:
                            is_fully_locked = tid in (getattr(tgt_svc, "targetsByID", None) or {})
                            is_targeting = tid in (tgt_svc.GetTargeting() or ())
                        except Exception:
                            is_fully_locked = False
                            is_targeting = False
                        try:
                            from eve.client.script.parklife import states as _park_states
                            st_svc = sm.GetService("stateSvc")
                            st_svc.SetState(tid, _park_states.selected, 1)
                            # Only mark activeTarget when already fully locked; setting activeTarget
                            # on an unlocked target pre-fires queued ModuleButtons via OnStateChange
                            # -> dogmaIM.Activate(..., TargetNotLocked) before TryLockTarget completes.
                            if is_fully_locked:
                                st_svc.SetState(tid, _park_states.activeTarget, 1)
                        except Exception:
                            pass
                        already_locked = is_fully_locked or is_targeting
                        if already_locked:
                            try:
                                sm.GetService("godma").GetDogmaLM().AddTarget(tid)
                            except Exception:
                                pass
                            result["note"] = "Target %d already locking/locked (selected as activeTarget)" % (tid,)
                        else:
                            cur_sess = getattr(__builtin__, "session", None)
                            if tid in (
                                getattr(cur_sess, "shipid", None),
                                getattr(cur_sess, "structureid", None),
                            ):
                                result["ok"] = False
                                result["error"] = "Cannot lock own ship/structure %d" % (tid,)
                            else:
                                slim = None
                                has_rec_fn = hasattr(tgt_svc, "GetBallparkRecord")
                                if has_rec_fn:
                                    try:
                                        slim = tgt_svc.GetBallparkRecord(tid)
                                    except Exception:
                                        slim = None
                                if has_rec_fn and slim is None:
                                    result["ok"] = False
                                    result["error"] = "Target %d not in ballpark (missing or destroyed)" % (tid,)
                                else:
                                    non_tgt = ()
                                    try:
                                        import const as _eve_const
                                        non_tgt = getattr(_eve_const, "nonTargetableGroups", ()) or ()
                                    except Exception:
                                        non_tgt = ()
                                    if slim is not None and getattr(slim, "groupID", None) in non_tgt:
                                        result["ok"] = False
                                        result["error"] = "Target %d (groupID=%s) is not targetable" % (
                                            tid,
                                            getattr(slim, "groupID", None),
                                        )
                                    else:
                                        tgt_svc.TryLockTarget(tid)
                    elif sub == "unlock_target":
                        tgt_svc = sm.GetService("target")
                        tgt_svc.UnlockTarget(int(item_id))
            elif atype == "select_character":
                req_cid = int(action.get("character_id", 0) or (raw_target if raw_target.isdigit() else 0) or 0)
                req_name = _to_utf8(action.get("target") or raw_cmd or "").strip().lower()
                cs_layer = getattr(getattr(uicore, "layer", None), "charsel", None) if uicore is not None else None
                cs_info = _inspect_charsel_state(sm)
                if not cs_info.get("active") or cs_layer is None:
                    result["ok"] = False
                    result["error"] = "character selection screen is not active"
                else:
                    matched_cid = req_cid
                    if not matched_cid and req_name:
                        for c_entry in cs_info.get("characters") or []:
                            if req_name in str(c_entry.get("name") or "").lower():
                                matched_cid = int(c_entry.get("character_id") or 0)
                                break
                    if not matched_cid and (cs_info.get("characters") or []):
                        matched_cid = int(cs_info["characters"][0]["character_id"])
                    if not matched_cid:
                        result["ok"] = False
                        result["error"] = "character %r not found on charsel screen (%r)" % (raw_target, cs_info.get("names"))
                    else:
                        slots_by_cid = getattr(cs_layer, "slotsByCharID", None)
                        target_slot = None
                        if isinstance(slots_by_cid, dict):
                            target_slot = slots_by_cid.get(int(matched_cid))
                            if target_slot is None:
                                target_slot = slots_by_cid.get(str(matched_cid))
                        if target_slot is None:
                            for sl in _collect_charsel_slots(cs_layer):
                                scid = _extract_charsel_slot_cid(sl)
                                if scid and int(scid) == int(matched_cid):
                                    target_slot = sl
                                    break
                        if getattr(cs_layer, "ready", None) is False:
                            ready_dl = time.time() + 3.0
                            while getattr(cs_layer, "ready", None) is False and time.time() < ready_dl:
                                H._sleep_ms(100)
                        was_ready = bool(getattr(cs_layer, "ready", False))

                        def _charsel_entry_started():
                            s_chk = getattr(__builtin__, "session", None)
                            if s_chk is not None and (
                                getattr(s_chk, "charid", None) == matched_cid
                                or getattr(s_chk, "mutating", 0)
                                or getattr(s_chk, "changing", None) is not None
                            ):
                                return True
                            if was_ready and getattr(cs_layer, "ready", None) is False:
                                return True
                            return False

                        entered = False
                        if target_slot is not None:
                            enter_slot_fn = getattr(cs_layer, "EnterGameWithCharacter", None)
                            if callable(enter_slot_fn):
                                try:
                                    enter_slot_fn(target_slot)
                                    entered = True
                                except Exception:
                                    entered = False
                            if not entered and hasattr(target_slot, "OnClick"):
                                target_slot.OnClick()
                                H._sleep_ms(150)
                                if _charsel_entry_started():
                                    entered = True
                            if not entered and hasattr(target_slot, "OnDblClick"):
                                try:
                                    target_slot.OnDblClick()
                                    entered = True
                                except Exception:
                                    entered = False
                        if not entered:
                            for confirm_attr, c_args in (
                                ("ConfirmWithCharID", (int(matched_cid),)),
                                ("_CharacterSelection__Confirm", (int(matched_cid), None)),
                                ("SelectCharacterID", (int(matched_cid),)),
                                ("Confirm", ()),
                            ):
                                cfn = getattr(cs_layer, confirm_attr, None)
                                if callable(cfn):
                                    try:
                                        cfn(*c_args)
                                        entered = True
                                        break
                                    except TypeError:
                                        try:
                                            cfn()
                                            entered = True
                                            break
                                        except Exception:
                                            pass
                        if not entered:
                            sm.GetService("sessionMgr").PerformSessionChange(
                                "charsel",
                                sm.RemoteSvc("charUnboundMgr").SelectCharacterID,
                                int(matched_cid),
                                None,
                                True,
                            )
                        dl_cs = time.time() + 18.0
                        while time.time() < dl_cs:
                            s_now = getattr(__builtin__, "session", None)
                            if (
                                getattr(s_now, "charid", None) == matched_cid
                                and not getattr(s_now, "mutating", 0)
                                and getattr(s_now, "changing", None) is None
                            ):
                                break
                            H._sleep_ms(150)
                        s_now = getattr(__builtin__, "session", None)
                        if getattr(s_now, "stationid", None) or getattr(s_now, "structureid", None):
                            H._ensure_view(sm, "hangar")
                        elif getattr(s_now, "solarsystemid", None) or getattr(s_now, "solarsystemid2", None):
                            H._ensure_view(sm, "inflight")
                        H._sync_quasar_gateway(sm, int(matched_cid))
                        result["selected_character_id"] = int(matched_cid)
            elif atype in ("select_overview_tab", "switch_overview_tab"):
                sess_ovt = getattr(__builtin__, "session", None)
                sys_ovt = int(getattr(sess_ovt, "solarsystemid", 0) or 0) if sess_ovt is not None else 0
                if not sys_ovt or getattr(sess_ovt, "stationid", None) or getattr(sess_ovt, "structureid", None):
                    result["ok"] = False
                    result["error"] = "select_overview_tab requires being undocked in space"
                else:
                    raw_tab_tgt = action.get("target")
                    if raw_tab_tgt in (None, "") and raw_cmd:
                        raw_tab_tgt = raw_cmd
                    fb_tabs = action.get("fallback_targets")
                    if fb_tabs is None:
                        fb_tabs = action.get("fallback_tabs")
                    ovt_res = _select_overview_tab(uicore, raw_tab_tgt, fallback_targets=fb_tabs)
                    if not ovt_res.get("ok") and ovt_res.get("_retryable"):
                        for _ in range(5):
                            H._sleep_ms(200)
                            ovt_res = _select_overview_tab(uicore, raw_tab_tgt, fallback_targets=fb_tabs)
                            if ovt_res.get("ok") or not ovt_res.get("_retryable"):
                                break
                    ovt_res.pop("_retryable", None)
                    result.update(ovt_res)
            elif atype == "select_overview":
                sess_ov = getattr(__builtin__, "session", None)
                sys_ov = int(getattr(sess_ov, "solarsystemid", 0) or 0) if sess_ov is not None else 0
                if not sys_ov or getattr(sess_ov, "stationid", None):
                    result["ok"] = False
                    result["error"] = "select_overview requires being undocked in space"
                else:
                    q_low = _to_utf8(action.get("target") or raw_cmd or "").strip().lower()
                    req_iid = int(action.get("item_id", 0) or (q_low if q_low.isdigit() else 0) or 0)
                    mich_ov = sm.GetService("michelle")
                    bp_ov = mich_ov.GetBallpark() if mich_ov is not None else None
                    sid_ov = int(getattr(sess_ov, "shipid", 0) or 0)
                    chosen_id = req_iid
                    chosen_name = ""
                    chosen_node = None
                    # Try OverviewWindow visible entries first
                    reg_ov = getattr(uicore, "registry", None) if uicore is not None else None
                    wins_ov = list(reg_ov.GetWindows() or []) if (reg_ov is not None and hasattr(reg_ov, "GetWindows")) else []
                    best_ov = None
                    for ov_w in wins_ov:
                        if getattr(ov_w, "destroyed", False) or not _is_visible(ov_w):
                            continue
                        if "Overview" not in ov_w.__class__.__name__ and "overview" not in str(getattr(ov_w, "windowID", "") or "").lower():
                            continue
                        sc_ov = getattr(ov_w, "scroll", None)
                        if sc_ov is None or not hasattr(sc_ov, "GetNodes"):
                            continue
                        for nd in list(sc_ov.GetNodes() or []):
                            bid_nd = getattr(nd, "itemID", None)
                            slim_nd = getattr(nd, "slimItem", None)
                            if bid_nd is None and slim_nd is not None:
                                bid_nd = getattr(slim_nd, "itemID", None)
                            if bid_nd is None or int(bid_nd) == sid_ov:
                                continue
                            nm_nd = _strip_tags(_safe_str(getattr(nd, "label", "") or getattr(nd, "name", "") or _resolve_ball_name(slim_nd, bid_nd), 64))
                            nm_nd_lc = nm_nd.lower()
                            gid_nd = int(getattr(slim_nd, "groupID", 0) or 0) if slim_nd is not None else 0
                            ov_tier = None
                            if req_iid and int(bid_nd) == req_iid:
                                ov_tier = 0
                            elif not q_low:
                                ov_tier = 1
                            elif (gid_nd == 10 or nm_nd_lc.startswith("stargate (")) and q_low not in ("stargate", "gate", "celestial"):
                                st_tier = _match_stargate_target_tier(slim_nd, nm_nd, q_low)
                                if st_tier is not None:
                                    ov_tier = st_tier
                            elif nm_nd_lc == q_low:
                                ov_tier = 0
                            elif (
                                (q_low in nm_nd_lc)
                                or (q_low == "planet" and gid_nd == 7)
                                or (q_low == "stargate" and gid_nd == 10)
                                or (q_low == "station" and gid_nd == 15)
                                or (q_low == "celestial" and gid_nd in (6, 7, 8, 10, 15))
                            ):
                                ov_tier = 2
                            if ov_tier is not None and (best_ov is None or ov_tier < best_ov[0]):
                                best_ov = (ov_tier, int(bid_nd), nm_nd, (sc_ov, nd))
                                if ov_tier == 0:
                                    break
                        if best_ov is not None and best_ov[0] == 0:
                            break
                    if best_ov is not None:
                        _, chosen_id, chosen_name, chosen_node = best_ov
                    if not chosen_id and bp_ov is not None:
                        chosen_id, r_err = _resolve_space_command_item_id(bp_ov, sid_ov, "approach", raw_target or "planet")
                        if r_err:
                            result["ok"] = False
                            result["error"] = r_err
                    if chosen_id:
                        if chosen_node is not None:
                            try:
                                sc_obj, nd_obj = chosen_node
                                panel_obj = getattr(nd_obj, "panel", None)
                                if panel_obj is not None and hasattr(panel_obj, "OnClick"):
                                    panel_obj.OnClick()
                                elif hasattr(sc_obj, "SelectNode"):
                                    sc_obj.SelectNode(nd_obj)
                            except Exception:
                                pass
                        try:
                            from eve.client.script.parklife import states as _park_states
                            sm.GetService("stateSvc").SetState(int(chosen_id), _park_states.selected, 1)
                        except Exception:
                            pass
                        result["selected_item_id"] = int(chosen_id)
                        if chosen_name:
                            result["selected_name"] = chosen_name
            elif atype == "save_location":
                bm_name = _to_utf8(action.get("target") or raw_cmd or "Scenario Bookmark").strip()
                sess_bm_s = getattr(__builtin__, "session", None)
                bm_char_s = _coerce_optional_int(getattr(sess_bm_s, "charid", None)) if sess_bm_s is not None else None
                has_explicit_no_char = bool(
                    sess_bm_s is not None
                    and (
                        (hasattr(sess_bm_s, "charid") and not (bm_char_s is not None and bm_char_s > 0))
                        or (
                            not (bm_char_s is not None and bm_char_s > 0)
                            and not getattr(sess_bm_s, "shipid", None)
                            and not getattr(sess_bm_s, "solarsystemid", None)
                        )
                    )
                )
                cmd_svc_bm = getattr(uicore, "cmd", None) if uicore is not None else None
                bm_svc = sm.GetService("bookmarkSvc") if (sm is not None and not has_explicit_no_char) else None
                created_bm = False
                if has_explicit_no_char:
                    result["ok"] = False
                    result["error"] = "save_location requires an active character session (session.charid is unset)"
                else:
                    if cmd_svc_bm is not None and hasattr(cmd_svc_bm, "CmdCreateBookmark"):
                        try:
                            cmd_svc_bm.CmdCreateBookmark()
                            H._sleep_ms(300)
                            reg_bm = getattr(uicore, "registry", None)
                            for bw in list(reg_bm.GetWindows() or []) if reg_bm is not None else []:
                                if "bookmark" in bw.__class__.__name__.lower() and _is_visible(bw):
                                    ed = None
                                    for fld in ("locationName", "nameEdit", "labelEdit", "nameField", "edit", "name", "label"):
                                        cand = getattr(bw, fld, None)
                                        if cand is not None and (
                                            _is_editable_input_node(cand)
                                            or hasattr(cand, "SetValue")
                                            or hasattr(cand, "SetText")
                                        ):
                                            ed = cand
                                            break
                                    if ed is None:
                                        ed = _find_first_descendant_editable(bw, max_depth=16)
                                    wrote_name, _ = _write_editable_widget_text(
                                        ed, _to_unicode(bm_name), reg=reg_bm
                                    )
                                    if wrote_name:
                                        for cbtn in ("Confirm", "Submit", "OnConfirm"):
                                            fn_bm = getattr(bw, cbtn, None)
                                            if callable(fn_bm):
                                                fn_bm()
                                                created_bm = True
                                                break
                                    if not created_bm and hasattr(bw, "Close"):
                                        try:
                                            bw.Close()
                                        except Exception:
                                            pass
                                    break
                        except Exception:
                            created_bm = False
                    if not created_bm and bm_svc is not None and hasattr(bm_svc, "BookmarkLocation"):
                        loc_id_bm = int(getattr(sess_bm_s, "shipid", 0) or getattr(sess_bm_s, "solarsystemid", 0) or 0)
                        bm_svc.BookmarkLocation(loc_id_bm, None, bm_name, "")
                        created_bm = True
                    if not created_bm:
                        result["ok"] = False
                        result["error"] = "save_location could not trigger BookmarkLocationWindow or bookmarkSvc"
                    else:
                        H._sleep_ms(350)
                        result["bookmark_name"] = bm_name
            elif atype in ("warp_to_location", "warp_to_bookmark"):
                bm_q = _to_utf8(action.get("target") or raw_cmd or "").strip().lower()
                sess_bm = getattr(__builtin__, "session", None)
                bm_char_id = _coerce_optional_int(getattr(sess_bm, "charid", None)) if sess_bm is not None else None
                bm_svc = sm.GetService("bookmarkSvc") if (sm is not None and bm_char_id is not None and bm_char_id > 0) else None
                found_bm = None
                if bm_svc is not None:
                    bmap = getattr(bm_svc, "bookmarkMap", None)
                    if not isinstance(bmap, dict) and hasattr(bm_svc, "GetBookmarks"):
                        bmap = bm_svc.GetBookmarks()
                    if isinstance(bmap, dict):
                        for bmid, bm_obj in bmap.items():
                            memo = _safe_str(getattr(bm_obj, "memo", None) or getattr(bm_obj, "name", "") or "", 64)
                            if not bm_q or bm_q in memo.lower() or str(bmid) == bm_q:
                                found_bm = (bmid, bm_obj, memo)
                                break
                if not (bm_char_id is not None and bm_char_id > 0):
                    result["ok"] = False
                    result["error"] = "warp_to_location requires an active character session (session.charid is unset)"
                elif found_bm is None:
                    result["ok"] = False
                    result["error"] = "saved location %r not found in bookmarkSvc" % (action.get("target"),)
                else:
                    bmid, bm_obj, memo = found_bm
                    if not _action_expects_in_warp_rejection(action):
                        _wait_active_warp_before_command(
                            sm,
                            allow_time_control=allow_time_control,
                            cancel_check=lambda: cancel_flag[0],
                        )
                        if _abort_if_cancelled():
                            return
                    _WARP_TELEMETRY["last_warp_saw_mode3"] = False
                    _WARP_TELEMETRY["last_warp_saw_fx_warping"] = False
                    _WARP_TELEMETRY["last_warp_saw_signal"] = False
                    _WARP_TELEMETRY["last_warp_peak_speed_mps"] = 0.0
                    _WARP_TELEMETRY["last_warp_samples"] = []
                    dist_bm = float(action.get("distance", 0.0) or 0.0)
                    menu_svc = None
                    try:
                        menu_svc = sm.GetService("menu")
                    except Exception:
                        menu_svc = None
                    if menu_svc is not None and hasattr(menu_svc, "WarpToBookmark"):
                        menu_svc.WarpToBookmark(bm_obj, warpRange=dist_bm)
                    else:
                        sess_wb = getattr(__builtin__, "session", None)
                        sys_wb = int(getattr(sess_wb, "solarsystemid", 0) or 0)
                        H._get_beyonce(sm, sys_wb).CmdWarpToStuff("bookmark", int(bmid), dist_bm)
                    for _w_idx in range(8):
                        H._sleep_sim_ms(400)
                        smp = _sample_ego_warp_state(sm)
                        _WARP_TELEMETRY["last_warp_samples"].append(smp)
                        if smp["mode"] == 3:
                            _WARP_TELEMETRY["last_warp_saw_mode3"] = True
                        if "effects.Warping" in smp["fx_activations"] or smp["has_warp_dest_cache"]:
                            _WARP_TELEMETRY["last_warp_saw_fx_warping"] = True
                        if smp["speed_mps"] > _WARP_TELEMETRY["last_warp_peak_speed_mps"]:
                            _WARP_TELEMETRY["last_warp_peak_speed_mps"] = smp["speed_mps"]
                    result["bookmark_id"] = int(bmid) if str(bmid).isdigit() else str(bmid)
                    result["bookmark_name"] = memo
                    result["warp_telemetry"] = {
                        "saw_mode3": _WARP_TELEMETRY["last_warp_saw_mode3"],
                        "saw_fx_warping": _WARP_TELEMETRY["last_warp_saw_fx_warping"],
                        "saw_signal": _WARP_TELEMETRY["last_warp_saw_signal"],
                        "warp_signal_count": 1 if _WARP_TELEMETRY["last_warp_saw_signal"] else 0,
                        "started_count": int(_WARP_TELEMETRY.get("started_count", 0) or 0),
                        "finished_count": int(_WARP_TELEMETRY.get("finished_count", 0) or 0),
                        "in_warp": bool(_WARP_TELEMETRY.get("in_warp", False)),
                        "peak_speed_mps": _WARP_TELEMETRY["last_warp_peak_speed_mps"],
                    }
            elif atype == "set_destination":
                dest_raw = _to_utf8(action.get("target") or raw_cmd or "").strip()
                dest_id = int(action.get("system_id", 0) or (dest_raw if dest_raw.isdigit() else 0) or 0)
                if not dest_id and dest_raw:
                    try:
                        map_svc = sm.GetService("map")
                        if map_svc is not None and hasattr(map_svc, "GetItem"):
                            pass
                        c_cfg = getattr(__builtin__, "cfg", None)
                        locs = getattr(c_cfg, "evelocations", None)
                        if locs is not None and hasattr(locs, "data"):
                            for lid, lrec in locs.data.items():
                                if _to_utf8(getattr(lrec, "locationName", "") or "").lower() == dest_raw.lower():
                                    dest_id = int(lid)
                                    break
                    except Exception:
                        pass
                if not dest_id:
                    result["ok"] = False
                    result["error"] = "set_destination could not resolve solar system %r" % (dest_raw,)
                else:
                    starmap_svc = sm.GetService("starmap")
                    starmap_svc.SetWaypoint(int(dest_id), clearOtherWaypoints=bool(action.get("clear_other", True)))
                    H._sleep_ms(300)
                    path = list(starmap_svc.GetDestinationPath() or []) if hasattr(starmap_svc, "GetDestinationPath") else []
                    result["destination_id"] = int(dest_id)
                    result["route"] = [int(x) for x in path if str(x).isdigit()]
            elif atype in ("engage_autopilot", "toggle_autopilot"):
                ap_svc = sm.GetService("autoPilot")
                want_on = _to_utf8(action.get("target") or "on").strip().lower() not in ("off", "false", "0")
                cur_on = bool(ap_svc.GetState()) if (ap_svc is not None and hasattr(ap_svc, "GetState")) else False
                if cur_on != want_on:
                    cmd_svc_ap = getattr(uicore, "cmd", None) if uicore is not None else None
                    if cmd_svc_ap is not None and hasattr(cmd_svc_ap, "CmdToggleAutopilot"):
                        cmd_svc_ap.CmdToggleAutopilot()
                    elif ap_svc is not None and hasattr(ap_svc, "SetOn") and want_on:
                        ap_svc.SetOn()
                    elif ap_svc is not None and hasattr(ap_svc, "SetOff") and not want_on:
                        ap_svc.SetOff()
                    H._sleep_ms(300)
                result["autopilot_active"] = bool(ap_svc.GetState()) if (ap_svc is not None and hasattr(ap_svc, "GetState")) else want_on
            else:
                result["ok"] = False
                result["error"] = "unsupported action type %r" % (raw_atype,)
        except Exception as exc:
            tb_full = traceback.format_exc()
            result["ok"] = False
            if exc.__class__.__name__ == "UserError":
                result["error"] = "Client action rejected with %s" % (_format_user_error(exc),)
            else:
                result["error"] = "%s: %s" % (exc.__class__.__name__, exc)
            result["traceback"] = tb_full[-1200:]
            if (
                exc.__class__.__name__ == "UserError"
                and atype in ("click_widget", "click_xy", "drag_widget", "press_key", "type_text")
            ):
                _notify_user_error(exc, async_uthread=True)
            elif _es is not None and ("eve/client/script/" in tb_full or "packages/" in tb_full):
                try:
                    _es._log_exc_line("Action tasklet exception (%s):\n%s" % (raw_atype, tb_full))
                except Exception:
                    pass

    def _modal_key(obj, cls_n):
        wid = _safe_str(getattr(obj, "windowID", None) or getattr(obj, "name", None), 64)
        return (id(obj), wid, cls_n)

    def _active_modal_keys():
        seen_modals = set()
        reg = getattr(uicore, "registry", None) if uicore is not None else None
        if reg is not None and hasattr(reg, "GetWindows"):
            try:
                for w in list(reg.GetWindows() or []):
                    if not getattr(w, "destroyed", False) and _is_visible(w):
                        cls_n = w.__class__.__name__
                        if (
                            getattr(w, "isModal", False)
                            or "MessageBox" in cls_n
                            or "Popup" in cls_n
                            or "HybridWindow" in cls_n
                            or "Dialog" in cls_n
                        ):
                            seen_modals.add(_modal_key(w, cls_n))
            except Exception:
                pass
        modal_layer = getattr(layers, "modal", None) if layers is not None else None
        if modal_layer is not None:
            def _scan_modal_node(node, depth):
                if node is None or depth > 3 or getattr(node, "destroyed", False) or not _is_visible(node):
                    return
                cls_n = node.__class__.__name__
                if (
                    depth == 1
                    or getattr(node, "isModal", False)
                    or "MessageBox" in cls_n
                    or "Popup" in cls_n
                    or "HybridWindow" in cls_n
                    or "Dialog" in cls_n
                    or _is_top_level_window_node(node)
                ):
                    seen_modals.add(_modal_key(node, cls_n))
                for sub in list(getattr(node, "children", []) or []):
                    _scan_modal_node(sub, depth + 1)
            _scan_modal_node(modal_layer, 0)
        return seen_modals

    pre_modal_keys = _active_modal_keys()
    done_flag = [False]
    try:
        import uthread

        def _worker():
            try:
                _do_action()
            finally:
                done_flag[0] = True

        uthread.new(_worker)
        eff_cmd_t = target.lower() if (atype == "space_command" and target) else raw_atype
        max_wait_s = (
            42.0
            if eff_cmd_t == "jump_gate"
            else (
                38.0
                if eff_cmd_t == "dock"
                else (
                    25.0
                    if eff_cmd_t in (
                        "warp_to",
                        "warp_to_location",
                        "warp_to_bookmark",
                        "undock",
                        "select_character",
                        "approach",
                        "orbit",
                        "keep_at_range",
                        "align_to",
                        "align",
                        "stop",
                        "space_command",
                    )
                    or atype in ("select_character", "warp_to_location", "warp_to_bookmark", "space_command")
                    else 12.0
                )
            )
        )
        t_start = time.time()
        while not done_flag[0] and (time.time() - t_start) < max_wait_s:
            H._sleep_ms(50)
            # If a modal dialog popped up and blocked the worker tasklet inside MessageBox.Execute(),
            # break after 0.8s so serve_forever_on_stackless never deadlocks or waits 12s!
            if (time.time() - t_start) > 0.8:
                if bool(_active_modal_keys() - pre_modal_keys):
                    cancel_reason[0] = "action cancelled after modal block"
                    cancel_flag[0] = True
                    result["blocked_by_modal"] = True
                    break
        if not done_flag[0] and not result.get("blocked_by_modal"):
            cancel_reason[0] = "action cancelled after timeout"
            cancel_flag[0] = True
            result["ok"] = False
            result["error"] = "action tasklet timed out after %.1fs" % (time.time() - t_start,)
    except Exception:
        _do_action()

    if atype == "wait":
        if action.get("strict_wait"):
            if effective_wait_ms > 0:
                H._sleep_ms(effective_wait_ms)
            result["waited_ms"] = effective_wait_ms
        else:
            pre_ego = (pre_state.get("space") or {}).get("ego") or {}
            pre_mode = pre_ego.get("mode")
            pre_in_warp = bool(pre_ego.get("signal_in_warp") or _WARP_TELEMETRY.get("in_warp"))
            pre_sys_w = (pre_state.get("session") or {}).get("solarsystemid2")
            pre_sta_w = (pre_state.get("session") or {}).get("stationid")
            pre_str_w = (pre_state.get("session") or {}).get("structureid")
            max_wait_budget = effective_wait_ms if (pre_mode == 3 or pre_in_warp) else min(effective_wait_ms, 3000)
            poll_step = 150 if (pre_mode == 3 or pre_in_warp) else 250
            waited_total = 0
            early_reason = ""
            wait_tgt_low = _to_utf8(action.get("target") or "").strip().lower()
            wait_exp_low = _to_utf8(action.get("expected_ui_and_state_change") or "").lower()
            allow_warp_tc = bool(
                allow_time_control
                and (pre_mode == 3 or pre_in_warp)
                and not _action_expects_in_warp_rejection(action)
                and (
                    "warp" in wait_tgt_low
                    or "arrival" in wait_tgt_low
                    or "warp" in wait_exp_low
                    or "arrival" in wait_exp_low
                    or max_wait_budget >= 3000
                )
            )
            last_tc_adv_ms = 0
            while waited_total < max_wait_budget:
                chunk_ms = min(poll_step, max_wait_budget - waited_total)
                if chunk_ms <= 0:
                    break
                H._sleep_ms(chunk_ms)
                waited_total += chunk_ms
                if len(_RECENT_MODALS) > pre_modal_cnt or bool(_active_modal_keys() - pre_modal_keys):
                    early_reason = "modal_appeared"
                    break
                if _FLIGHT_SEQ > pre_flight_seq and any(
                    r.get("status") != "OK" for r in _FLIGHT_RECORDER if r.get("seq", 0) > pre_flight_seq
                ):
                    early_reason = "flight_error"
                    break
                try:
                    cur_sess_w = getattr(__builtin__, "session", None)
                    if cur_sess_w is not None:
                        cur_sys_w = getattr(cur_sess_w, "solarsystemid2", None)
                        cur_sta_w = getattr(cur_sess_w, "stationid", None)
                        cur_str_w = getattr(cur_sess_w, "structureid", None)
                        if (
                            (pre_sys_w is not None and cur_sys_w is not None and cur_sys_w != pre_sys_w)
                            or (cur_sta_w != pre_sta_w)
                            or (cur_str_w != pre_str_w)
                        ):
                            early_reason = "session_changed"
                            break
                except Exception:
                    pass
                if pre_mode == 3 or pre_in_warp:
                    try:
                        cur_ego = _sample_ego_warp_state(sm)
                    except Exception:
                        cur_ego = None
                    cur_mode = cur_ego.get("mode") if cur_ego else None
                    cur_in_warp = bool((cur_ego and cur_ego.get("signal_in_warp")) or _WARP_TELEMETRY.get("in_warp"))
                    if cur_mode is not None and cur_mode != 3 and not cur_in_warp:
                        if waited_total < max_wait_budget:
                            H._sleep_ms(150)
                            waited_total += 150
                        if isinstance(getattr(H, "_WARP_SIGNAL_STATE", None), dict):
                            H._WARP_SIGNAL_STATE["in_warp"] = False
                        early_reason = "warp_finished"
                        break
                    if allow_warp_tc and waited_total >= 1200 and (waited_total - last_tc_adv_ms) >= 600:
                        last_tc_adv_ms = waited_total
                        try:
                            if not bool(H._advance_clock(sm, None, 5, raise_on_error=False)):
                                allow_warp_tc = False
                        except Exception:
                            allow_warp_tc = False
            result["waited_ms"] = waited_total
            if early_reason:
                result["wait_early_exit"] = early_reason
    elif result.get("blocked_by_modal"):
        H._sleep_ms(25)
    elif explicit_wait_raw is not None and (
        int(explicit_wait_raw or 0) >= 5000
        or action.get("settle_mode") == "fixed"
        or (
            result.get("ok", True)
            and atype == "space_command"
            and target in ("approach", "orbit", "keep_at_range", "align_to", "stop")
            and int(explicit_wait_raw or 0) > 600
        )
    ):
        if effective_wait_ms > 0:
            H._sleep_ms(effective_wait_ms)
            result["waited_ms"] = effective_wait_ms
    else:
        _min_s = int(action.get("min_settle_ms") or 0)
        if atype == "type_text":
            _typed_lbl = (_safe_str(result.get("typed_into", ""), 64) + " " + target).lower()
            if "filter" in _typed_lbl or "search" in _typed_lbl:
                _min_s = max(_min_s, 350)
        elif atype in ("click_widget", "click_xy", "drag_widget"):
            _click_lbl = (_safe_str(result.get("matched_widget", ""), 64) + " " + target).lower()
            if any(k in _click_lbl for k in ("stackall", "splitstack", "reprocess", "board ship")):
                _min_s = max(_min_s, 300)
            if "xmppchatchannels" in _click_lbl or _has_ancestor_named(_clicked_node_ref[0], "xmppchatchannels"):
                # XMPP channel Join/Create runs over TCP outside MachoNet; settle past OnEveMessage for OnChannelJoined.
                _min_s = max(_min_s, 350)
        _max_s = min(max(int(wait_ms or 250), _min_s + 150, 150), 600)
        result["waited_ms"] = _settle_after_action(
            sm,
            pre_flight_seq,
            pre_scatter_seq,
            min_settle_ms=_min_s,
            max_ms=_max_s,
        )

    # Destiny Orbit/Follow/Approach transitions can lag ~0.5-1.5s behind the Macho ACK;
    # poll ego mode/speed briefly so post_state does not report a false-positive mode=2 stall.
    if result.get("ok", True) and (
        (atype == "space_command" and target in ("orbit", "approach", "keep_at_range", "align_to"))
        or (
            atype in ("click_widget", "click_xy")
            and any(k in target.lower() for k in ("selecteditemorbit", "selecteditemapproach", "selecteditemkeepatrange", "selecteditemalign"))
        )
    ):
        min_speed_req = 0.1 if target == "align_to" else 0.5
        for _ in range(10):
            try:
                _smp = _sample_ego_warp_state(sm)
            except Exception:
                _smp = None
            if not _smp or (_smp.get("mode") != 2 and float(_smp.get("speed_mps") or 0.0) >= min_speed_req):
                break
            H._sleep_ms(100)

    # /spawn and /spawnnpc publish DoBallsAdded/AddBalls2 on the next 1 Hz Destiny tick;
    # poll michelle.GetBallpark().balls briefly so post_state and the next step see the new ball.
    _spawned_id = result.get("spawned_id")
    if (
        result.get("ok", True)
        and atype == "run_slash"
        and _spawned_id
        and str(result.get("slash_cmd") or "").strip().lower().startswith(("/spawn ", "/spawnnpc "))
    ):
        for _ in range(16):
            try:
                _mic = sm.GetService("michelle") if sm is not None else None
                _bp = _mic.GetBallpark() if _mic is not None else None
                _balls = getattr(_bp, "balls", None) if _bp is not None else None
                if _bp is None or _balls is None or _spawned_id in _balls:
                    break
            except Exception:
                break
            H._sleep_ms(100)

    if result.get("ok", True):
        _settle_secondary_view_transition(
            sm,
            pre_state,
            inspect_ui_fn=_inspect_uicore_tree,
            sleep_fn=H._sleep_ms,
        )

    result["action_ok"] = bool(result.get("ok", True))
    result["action_error"] = result.get("error")

    post_state = _get_state_snapshot(sm)
    _LAST_SNAPSHOT = post_state
    _LAST_SNAPSHOT_SM = sm
    _LAST_SNAPSHOT_TS = time.time()
    result["post_state"] = post_state
    new_flights = [e for e in _FLIGHT_RECORDER if e["seq"] > pre_flight_seq]
    new_scatters = [s for s in _RECENT_SCATTERS if s["seq"] > pre_scatter_seq]
    new_modals = list(_RECENT_MODALS[pre_modal_cnt:])
    err_flights = [e for e in _FLIGHT_RECORDER if e["seq"] > since_flight_err_seq]
    _CONSUMED_FLIGHT_ERR_SEQ = _FLIGHT_SEQ
    new_log_excs = []
    suppressed_log_excs = []
    if _es is not None:
        try:
            seen_exc_sigs = getattr(_es, "_REPORTED_LOG_EXC_SIGS", None)
            if not isinstance(seen_exc_sigs, set):
                seen_exc_sigs = set()
                setattr(_es, "_REPORTED_LOG_EXC_SIGS", seen_exc_sigs)
            max_exc_seq = since_exc_seq
            for e in getattr(_es, "_RECENT_EXCEPTIONS", []):
                eseq = int(e.get("seq", 0) or 0)
                if eseq <= since_exc_seq:
                    continue
                if eseq > max_exc_seq:
                    max_exc_seq = eseq
                tr_txt = str(e.get("trace") or "")
                raw_frames = [
                    ln.strip()
                    for ln in tr_txt.splitlines()
                    if 'File "' in ln or re.search(r"\.py[cwj]?\(\d+\)\s+\S+", ln)
                ]
                game_frames = [
                    ln
                    for ln in raw_frames
                    if "evomu_site.py" not in ln
                    and "evomu_playtester_hook.py" not in ln
                    and "logmodule" not in ln
                    and "CallWrapper" not in ln
                    and "MollycoddledUthread" not in ln
                    and "ExceptionWrapperGPCS.py" not in ln
                    and "ExceptionMappingGPCS.py" not in ln
                    and "ObjectCallGPCS.py" not in ln
                    and "machobase.py" not in ln
                    and "moniker.py" not in ln
                ]
                chosen_frames = game_frames or raw_frames
                sig = "|".join(chosen_frames[-2:]) if chosen_frames else str(e.get("headline") or tr_txt)[:120]
                if sig in seen_exc_sigs:
                    suppressed_log_excs.append({
                        "seq": eseq,
                        "ts": e.get("ts"),
                        "headline": str(e.get("headline") or "")[:160],
                        "sig": sig[:160],
                    })
                    continue
                seen_exc_sigs.add(sig)
                new_log_excs.append(e)
            cur_exc_seq = int(getattr(_es, "_EXC_SEQ", 0) or 0)
            setattr(_es, "_PT_CONSUMED_EXC_SEQ", max(max_exc_seq, cur_exc_seq))
        except Exception:
            new_log_excs = []
            suppressed_log_excs = []

    action_guard_hits = []
    guard_summary = {
        "client_guards_off": False,
        "guard_hits_count": 0,
        "guard_hits_by_guard": {},
        "client_only_guard_hits": 0,
        "client_only_guard_hits_by_guard": {},
        "server_caused_guard_hits": 0,
    }
    if _es is not None:
        try:
            get_hits_fn = getattr(_es, "get_guard_hits", None)
            if callable(get_hits_fn):
                action_guard_hits = list(get_hits_fn(since_seq=since_guard_seq))
            else:
                raw_ghits = list(getattr(_es, "_GUARD_HITS", []) or [])
                action_guard_hits = [
                    dict(gh)
                    for gh in raw_ghits
                    if int(gh.get("seq", 0) or 0) > since_guard_seq
                ]
            max_gseq = since_guard_seq
            for gh in action_guard_hits:
                gseq = int(gh.get("seq", 0) or 0)
                if gseq > max_gseq:
                    max_gseq = gseq
            cur_gseq = int(getattr(_es, "_GUARD_HIT_SEQ", 0) or 0)
            setattr(_es, "_PT_CONSUMED_GUARD_SEQ", max(max_gseq, cur_gseq))
            sum_fn = getattr(_es, "get_guard_hit_summary", None)
            if callable(sum_fn):
                guard_summary = dict(sum_fn(since_seq=since_guard_seq))
            else:
                guard_summary["guard_hits_count"] = len(action_guard_hits)
        except Exception:
            action_guard_hits = []

    sim_info = (
        H.collect_sim_time_telemetry(since_sim_seq)
        if hasattr(H, "collect_sim_time_telemetry")
        else {"sim_time_injected_sec": 0.0, "sim_time_injection_count": 0, "sim_time_injections": []}
    )
    macho_excs = [e for e in err_flights if e.get("status") == "ERR" and e.get("kind") == "macho"]
    quasar_errs = [e for e in err_flights if e.get("status") == "ERR" and e.get("kind") == "quasar"]
    _tgt_id = action.get("item_id") or (raw_target if raw_target.isdigit() else None)
    result["state_diff"] = _compute_state_diff(pre_state, post_state, new_scatters, target_item_id=_tgt_id)
    result["guard_hits"] = action_guard_hits
    result["guard_hit_count"] = len(action_guard_hits)
    result["guard_summary"] = guard_summary
    result["sim_time_injected_sec"] = sim_info.get("sim_time_injected_sec", 0.0)
    result["sim_time_injection_count"] = int(sim_info.get("sim_time_injection_count", 0) or 0)
    result["sim_time_injections"] = list(sim_info.get("sim_time_injections") or [])
    result["flight_recorder"] = {
        "macho_calls": new_flights[-_MAX_STEP_MACHO_CALLS:],
        "macho_exceptions": macho_excs,
        "quasar_errors": quasar_errs,
        "log_exceptions": new_log_excs[-10:],
        "suppressed_log_exceptions": suppressed_log_excs[-5:],
        "scatters_observed": [s.get("event") for s in new_scatters],
        "modals_opened": new_modals,
        "guard_hits": action_guard_hits,
        "guard_summary": guard_summary,
        "sim_time_injected_sec": sim_info.get("sim_time_injected_sec", 0.0),
        "sim_time_injection_count": int(sim_info.get("sim_time_injection_count", 0) or 0),
        "sim_time_injections": list(sim_info.get("sim_time_injections") or []),
    }
    return result


def _collect_hook_guard_telemetry(since_seq=0, advance_cursor=False):
    hits = []
    summary = {
        "client_guards_off": False,
        "guard_hits_count": 0,
        "guard_hits_by_guard": {},
        "client_only_guard_hits": 0,
        "client_only_guard_hits_by_guard": {},
        "server_caused_guard_hits": 0,
    }
    cumulative = dict(summary)
    try:
        import evomu_site as _es
        hits_fn = getattr(_es, "get_guard_hits", None)
        if callable(hits_fn):
            hits = list(hits_fn(since_seq=since_seq))
        else:
            raw_hits = list(getattr(_es, "_GUARD_HITS", []) or [])
            hits = [dict(h) for h in raw_hits if int(h.get("seq", 0) or 0) > int(since_seq or 0)]
        sum_fn = getattr(_es, "get_guard_hit_summary", None)
        if callable(sum_fn):
            summary = dict(sum_fn(since_seq=since_seq))
            cumulative = dict(sum_fn())
        else:
            summary["guard_hits_count"] = len(hits)
            cumulative = dict(summary)
        if advance_cursor:
            max_gseq = int(getattr(_es, "_PT_CONSUMED_GUARD_SEQ", 0) or 0)
            for gh in hits:
                gseq = int(gh.get("seq", 0) or 0)
                if gseq > max_gseq:
                    max_gseq = gseq
            cur_gseq = int(getattr(_es, "_GUARD_HIT_SEQ", 0) or 0)
            setattr(_es, "_PT_CONSUMED_GUARD_SEQ", max(max_gseq, cur_gseq))
    except Exception:
        pass
    return {
        "guard_hits": hits,
        "guard_summary": summary,
        "cumulative_summary": cumulative,
    }


class PlaytesterRpcServer(object):
    def __init__(self, cfg, sm):
        self.cfg = cfg
        self.sm = sm
        self.sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        self.sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        bind_port = int(
            os.environ.get("EVOMU_PLAYTESTER_PORT", 0)
            or cfg.get("playtester_port", 0)
            or cfg.get("hook_port", 0)
            or 26099
        )
        self.sock.bind(("127.0.0.1", bind_port))
        self.sock.listen(8)
        self.sock.setblocking(0)
        self.port = self.sock.getsockname()[1]
        self.running = True
        if hasattr(H, "_configure_host_gm_bridge"):
            H._configure_host_gm_bridge(cfg=cfg)
        try:
            import evomu_site as _es
            if not hasattr(_es, "_PT_CONSUMED_EXC_SEQ"):
                setattr(_es, "_PT_CONSUMED_EXC_SEQ", int(getattr(_es, "_EXC_SEQ", 0) or 0))
            if not hasattr(_es, "_PT_CONSUMED_GUARD_SEQ"):
                setattr(_es, "_PT_CONSUMED_GUARD_SEQ", int(getattr(_es, "_GUARD_HIT_SEQ", 0) or 0))
        except Exception:
            pass

    def serve_forever_on_stackless(self):
        out_dir = self.cfg.get("run_dir") or self.cfg.get("out_dir") or "/tmp"
        ready_path = os.path.join(out_dir, "playtester_hook_ready.json")
        H._atomic_write_json(ready_path, {
            "pid": os.getpid(),
            "hook_port": self.port,
            "ts": time.time(),
        })
        def _enforce_bg_cocoa():
            try:
                import evomu_site as _bg_es
                if hasattr(_bg_es, "_apply_darwin_background_cocoa_state"):
                    _bg_es._apply_darwin_background_cocoa_state()
            except Exception:
                pass

        _enforce_bg_cocoa()
        _idle_bg_ticks = 0
        while self.running:
            try:
                conn, _ = self.sock.accept()
            except socket.error:
                _idle_bg_ticks += 1
                if _idle_bg_ticks >= 4:
                    _idle_bg_ticks = 0
                    _enforce_bg_cocoa()
                H._sleep_ms(40)
                continue
            except Exception:
                H._sleep_ms(80)
                continue
            try:
                conn.setblocking(1)
                conn.settimeout(45.0)
                rfile = conn.makefile("r")
                line = rfile.readline()
                if line:
                    req = json.loads(line)
                    resp = self._dispatch(req)
                    conn.sendall(json.dumps(_json_safe(resp)) + "\n")
                rfile.close()
                _enforce_bg_cocoa()
            except Exception as exc:
                try:
                    conn.sendall(json.dumps(_json_safe({"ok": False, "error": _utf8_trunc(repr(exc), 400), "traceback": _utf8_trunc(traceback.format_exc(), 800)})) + "\n")
                except Exception:
                    pass
            finally:
                try:
                    conn.close()
                except Exception:
                    pass
            H._sleep_ms(20)

    def _dispatch(self, req):
        cmd = req.get("method") or req.get("cmd") or ""
        params = req.get("params") or req
        if cmd == "ping":
            res = {"pong": True, "pid": os.getpid(), "ts": time.time()}
            return {"ok": True, "result": res, "pid": os.getpid(), "ts": time.time()}
        if cmd == "reload_hook":
            import sys
            mod = sys.modules.get(__name__)
            if mod is not None:
                _preserve_keys = (
                    "_STARTED",
                    "_FLIGHT_RECORDER",
                    "_FLIGHT_SEQ",
                    "_CONSUMED_FLIGHT_ERR_SEQ",
                    "_LAST_OBSERVED_SEQ",
                    "_RECENT_MODALS",
                    "_RECENT_SCATTERS",
                    "_SCATTER_SEQ",
                    "_MACHO_CALL_TASKLET_DEPTH",
                    "_HYGIENE_FLIGHT_SUPPRESS_DEPTH",
                    "_BOUND_OID_SERVICE_MAP",
                    "_QUASAR_IN_FLIGHT",
                    "_QUASAR_IN_FLIGHT_SEQ",
                    "_WARP_TELEMETRY",
                    "_HOOK_RELOAD_GEN",
                )
                _saved = {k: globals()[k] for k in _preserve_keys if k in globals()}
                reload(mod)
                for k, v in _saved.items():
                    mod.__dict__[k] = v
                    globals()[k] = v
                _next_gen = int(_saved.get("_HOOK_RELOAD_GEN", 0) or 0) + 1
                mod.__dict__["_HOOK_RELOAD_GEN"] = _next_gen
                globals()["_HOOK_RELOAD_GEN"] = _next_gen
                mod.__dict__["_HOOKED_REMOTESVC"] = False
                globals()["_HOOKED_REMOTESVC"] = False
                for k, v in mod.__dict__.items():
                    if not k.startswith("__") and k not in _saved and k not in ("_HOOK_RELOAD_GEN", "_HOOKED_REMOTESVC"):
                        globals()[k] = v
                if hasattr(mod, "PlaytesterRpcServer"):
                    self.__class__ = mod.PlaytesterRpcServer
                if hasattr(H, "_configure_host_gm_bridge"):
                    H._configure_host_gm_bridge(cfg=self.cfg)
                _install_flight_recorder_hooks(self.sm)
            return {"ok": True, "reloaded": True, "ts": time.time()}
        if cmd in ("bootstrap_session", "ensure_logged_in"):
            _install_flight_recorder_hooks(self.sm)
            _install_warp_telemetry(self.sm)
            defer_sel = bool(params.get("defer_char_select", self.cfg.get("defer_char_select", False)))
            sess = getattr(__builtin__, "session", None)
            cid = getattr(sess, "charid", None) if sess is not None else None
            if not cid:
                timeout_s = float(params.get("timeout_ms", 90000)) / 1000.0 if "timeout_ms" in params else float(params.get("timeout_sec", 90.0))
                cid = H._wait_for_session(
                    self.sm,
                    self.cfg.get("user", "demo"),
                    self.cfg.get("password", "demo-secret"),
                    self.cfg.get("char_id", 90000001),
                    timeout_sec=timeout_s,
                    defer_char_select=defer_sel,
                )
            _ensure_windowed_mode(
                self.sm,
                int(self.cfg.get("window_width") or 0) or None,
                int(self.cfg.get("window_height") or 0) or None,
                self.cfg.get("window_left"),
                self.cfg.get("window_top"),
                self.cfg.get("window_ui_scale"),
            )
            _install_flight_recorder_hooks(self.sm)
            _install_warp_telemetry(self.sm)
            st = _get_state_snapshot(self.sm)
            globals()["_LAST_SNAPSHOT"] = st
            globals()["_LAST_SNAPSHOT_SM"] = self.sm
            globals()["_LAST_SNAPSHOT_TS"] = time.time()
            gt = _collect_hook_guard_telemetry(0, advance_cursor=True)
            boot_fr = {
                "macho_calls": list(_FLIGHT_RECORDER[-_MAX_STEP_MACHO_CALLS:]),
                "scatters_observed": [s.get("event") for s in _RECENT_SCATTERS[-60:]],
                "guard_hits": gt["guard_hits"],
                "guard_summary": gt["cumulative_summary"],
            }
            boot_result = dict(st) if isinstance(st, dict) else {}
            boot_result["char_id"] = int(cid or 0)
            boot_result["guard_hits"] = gt["guard_hits"]
            boot_result["guard_summary"] = gt["cumulative_summary"]
            boot_result["flight_recorder"] = boot_fr
            return {
                "ok": True,
                "result": boot_result,
                "char_id": int(cid or 0),
                "state": st,
                "guard_hits": gt["guard_hits"],
                "guard_summary": gt["cumulative_summary"],
                "flight_recorder": dict(boot_fr),
            }
        if cmd == "get_guard_hits":
            since_seq = int(params.get("since_seq", 0) or 0)
            gt = _collect_hook_guard_telemetry(since_seq)
            return {
                "ok": True,
                "result": gt,
                "guard_hits": gt["guard_hits"],
                "guard_summary": gt["guard_summary"],
                "cumulative_summary": gt["cumulative_summary"],
            }
        if cmd == "get_flight_recorder":
            since_seq = int(params.get("since_seq", 0) or 0)
            since_guard_seq = int(params.get("since_guard_seq", 0) or 0)
            gt = _collect_hook_guard_telemetry(since_guard_seq)
            fr_payload = {
                "macho_calls": [e for e in _FLIGHT_RECORDER if int(e.get("seq", 0) or 0) > since_seq][-_MAX_STEP_MACHO_CALLS:],
                "scatters_observed": [s.get("event") for s in _RECENT_SCATTERS[-60:]],
                "guard_hits": gt["guard_hits"],
                "guard_summary": gt["guard_summary"],
            }
            return {
                "ok": True,
                "result": fr_payload,
                "macho_calls": fr_payload["macho_calls"],
                "scatters_observed": fr_payload["scatters_observed"],
                "guard_hits": gt["guard_hits"],
                "guard_summary": gt["guard_summary"],
            }
        if cmd in ("get_state", "observe"):
            st = _get_state_snapshot(self.sm)
            globals()["_LAST_SNAPSHOT"] = st
            globals()["_LAST_SNAPSHOT_SM"] = self.sm
            globals()["_LAST_SNAPSHOT_TS"] = time.time()
            return {"ok": True, "result": st, "state": st}
        if cmd in ("capture_screenshot", "screenshot"):
            cap_res = _capture_trinity_screenshot(params.get("path", ""))
            return {"ok": bool(cap_res.get("ok")), "result": cap_res}
        if cmd in ("cleanup_utility_windows", "cleanup_windows"):
            keep_chat = bool(params.get("keep_chat", True))
            cln_res = _run_bounded_cleanup_tasklet(
                lambda: _cleanup_utility_windows(self.sm, keep_chat=keep_chat),
                "cleanup_utility_windows",
                {"ok": False, "closed_windows": []},
            )
            return {"ok": bool(cln_res.get("ok")), "result": cln_res, "cleanup_result": cln_res}
        if cmd == "cleanup_persona_hygiene":
            cleanup_contracts = bool(params.get("cleanup_contracts", True))
            stack_hangar = bool(params.get("stack_hangar", True))
            stack_cargo = bool(params.get("stack_cargo", True))
            suppress_flight = bool(params.get("suppress_flight", True))
            cln_cancel = [False]
            cln_res = _run_bounded_cleanup_tasklet(
                lambda: _cleanup_persona_hygiene(
                    self.sm,
                    cleanup_contracts=cleanup_contracts,
                    stack_hangar=stack_hangar,
                    stack_cargo=stack_cargo,
                    suppress_flight=suppress_flight,
                    cancel_check=lambda: cln_cancel[0],
                ),
                "cleanup_persona_hygiene",
                {
                    "ok": False,
                    "deleted_contracts": [],
                    "skipped_contracts": [],
                    "stacked_targets": [],
                    "errors": [],
                },
                cancel_flag=cln_cancel,
            )
            return {"ok": bool(cln_res.get("ok")), "result": cln_res, "hygiene_result": cln_res}
        if cmd in ("execute_action", "act"):
            act_payload = dict(params.get("action") or {})
            if self.cfg.get("scenario_mode") and "scenario_mode" not in act_payload:
                act_payload["scenario_mode"] = True
            act_res = _execute_action(self.sm, act_payload)
            return {"ok": True, "result": act_res, "action_result": act_res}
        if cmd == "shutdown":
            self.running = False
            return {"ok": True, "result": {"shutting_down": True}, "shutting_down": True}
        return {"ok": False, "error": "unknown method/cmd %r" % (cmd,)}


def _disable_background_focus_deferral():
    """Keep @postponeUntilFocus UI callbacks (e.g. AurumStoreContainer.SetPlexBalance)
    active even while the EVE.app window is unfocused during background playtesting."""
    try:
        from eve.client.script.ui.util import focusUtil as _fu
        _fu.registeredToFocusEvent = True
        _fu.isFocused = True
        orig_handle = getattr(_fu, "HandleAppFocus", None)
        if orig_handle is not None and not getattr(orig_handle, "_evomu_pt_wrapped", False):
            def _always_focused_handle(wnd, msgID, vkey):
                try:
                    _fu.isFocused = True
                    _fu.CallPostponedFunctions()
                except Exception:
                    pass
                return 1

            _always_focused_handle._evomu_pt_wrapped = True
            _fu.HandleAppFocus = _always_focused_handle
        orig_reg = getattr(_fu, "RegisterToFocusEvent", None)
        if orig_reg is not None and not getattr(orig_reg, "_evomu_pt_wrapped", False):
            def _noop_reg():
                _fu.registeredToFocusEvent = True
                _fu.isFocused = True

            _noop_reg._evomu_pt_wrapped = True
            _fu.RegisterToFocusEvent = _noop_reg
        if getattr(_fu, "postponedFunctionCalls", None):
            _fu.CallPostponedFunctions()
    except Exception:
        pass


def _disable_trinity_throttling(trinity_mod):
    """Prevent Trinity from dropping to ~0.1 FPS when EVE.app is unfocused or off-Space."""
    _disable_background_focus_deferral()
    dev = getattr(trinity_mod, "device", None)
    if dev is None:
        return False, None
    was_throttled = False
    if hasattr(dev, "allowThrottling"):
        try:
            if getattr(dev, "allowThrottling", False):
                dev.allowThrottling = False
                was_throttled = True
        except Exception:
            pass
    return was_throttled, dev


def _capture_trinity_screenshot(path, skip_sleep=False):
    """Capture the live EVE.app 3D + CarbonUI backbuffer via Trinity (works even on an off-screen Mission Control Space)."""
    if not path:
        return {"ok": False, "error": "empty path"}
    p = str(path)
    try:
        parent = os.path.dirname(p)
        if parent and not os.path.exists(parent):
            os.makedirs(parent)
    except Exception:
        pass
    try:
        import trinity
        was_throttled, dev = _disable_trinity_throttling(trinity)
        if not skip_sleep:
            try:
                # Give the render loop at least 1-2 fresh unthrottled ticks so CarbonUI layout
                # changes (tab switches, newly opened windows, highlights) flush to the backbuffer.
                H._sleep_ms(120 if was_throttled else 50)
            except Exception:
                pass
        throttle_info = {}
        if dev is not None:
            for attr in ("allowThrottling", "throttlingState"):
                if hasattr(dev, attr):
                    try:
                        val = getattr(dev, attr)
                        if isinstance(val, (bool, int, str)):
                            throttle_info[attr] = val
                        elif val is not None:
                            throttle_info[attr] = _safe_str(val, 64)
                    except Exception:
                        pass
        if hasattr(trinity, "SaveRenderTarget"):
            trinity.SaveRenderTarget(p)
            if os.path.exists(p) and os.path.getsize(p) > 0:
                res = {"ok": True, "mode": "trinity_save_render_target", "path": p}
                res.update(throttle_info)
                return res
        if dev is not None and hasattr(dev, "GetRenderContext"):
            rt = dev.GetRenderContext().GetDefaultBackBuffer()
            if rt is not None:
                if not getattr(rt, "isReadable", False):
                    readable = trinity.Tr2RenderTarget(rt.width, rt.height, 1, rt.format)
                    rt.Resolve(readable)
                    bmp = trinity.Tr2HostBitmap(readable)
                else:
                    bmp = trinity.Tr2HostBitmap(rt)
                bmp.Save(p)
                if os.path.exists(p) and os.path.getsize(p) > 0:
                    res = {"ok": True, "mode": "trinity_host_bitmap", "path": p}
                    res.update(throttle_info)
                    return res
    except Exception as exc:
        return {"ok": False, "error": _safe_str(exc, 240)}
    return {"ok": False, "error": "trinity backbuffer save did not create file"}


_CACHED_WINDOW_CFG = None


def _load_window_cfg():
    global _CACHED_WINDOW_CFG
    if _CACHED_WINDOW_CFG is not None:
        return _CACHED_WINDOW_CFG
    out = {
        "width": 1280,
        "height": 800,
        "left": 40,
        "top": 40,
        "ui_scale": 1.0,
    }
    try:
        cfg_path = os.environ.get("EVOMU_PLAYTESTER_CFG", "") or os.environ.get("EVOMU_INCLIENT_CFG", "")
        if cfg_path and os.path.exists(cfg_path):
            with open(cfg_path, "r") as fh:
                raw = json.load(fh)
            if isinstance(raw, dict):
                if raw.get("window_width"):
                    out["width"] = int(raw["window_width"])
                if raw.get("window_height"):
                    out["height"] = int(raw["window_height"])
                if raw.get("window_left") is not None:
                    out["left"] = int(raw["window_left"])
                if raw.get("window_top") is not None:
                    out["top"] = int(raw["window_top"])
                if raw.get("window_ui_scale") is not None:
                    out["ui_scale"] = float(raw["window_ui_scale"])
    except Exception:
        pass
    _CACHED_WINDOW_CFG = out
    return out


def _ensure_windowed_mode(sm, width=None, height=None, left=None, top=None, ui_scale=None):
    """Keep EVE.app in Windowed mode matching configured physical dimensions and UI scale
    via DeviceMgr.SetWindowState (bypassing ForceSize/_SetDevice's 15s confirmation modal)."""
    try:
        cfg_win = _load_window_cfg()
        target_w = int(width if width is not None else cfg_win.get("width", 1280))
        target_h = int(height if height is not None else cfg_win.get("height", 800))
        target_left = int(left if left is not None else cfg_win.get("left", 40))
        target_top = int(top if top is not None else cfg_win.get("top", 40))
        target_scale = float(ui_scale if ui_scale is not None else cfg_win.get("ui_scale", 1.0))

        import trinity
        _disable_trinity_throttling(trinity)
        mw = getattr(trinity, "mainWindow", None)
        if mw is None or not hasattr(mw, "GetWindowState"):
            return
        win_mode = getattr(getattr(trinity, "Tr2WindowMode", None), "WINDOWED", 1)
        ws = mw.GetWindowState()
        cur_mode = getattr(ws, "windowMode", None)
        cur_w = int(getattr(ws, "width", 0) or 0)
        cur_h = int(getattr(ws, "height", 0) or 0)
        need_resize = not (
            cur_mode == win_mode
            and abs(cur_w - target_w) <= 64
            and abs(cur_h - target_h) <= 64
        )
        dev_svc = sm.GetService("device") if sm is not None and hasattr(sm, "GetService") else None
        if need_resize:
            st = ws.CopyTo() if hasattr(ws, "CopyTo") else trinity.Tr2MainWindowState()
            st.windowMode = win_mode
            st.width = target_w
            st.height = target_h
            st.left = target_left
            st.top = target_top
            if dev_svc is not None and hasattr(dev_svc, "SetWindowState"):
                dev_svc.SetWindowState(st)
            elif hasattr(mw, "SetWindowState"):
                mw.SetWindowState(st)
            H._sleep_ms(300)
        if dev_svc is not None and hasattr(dev_svc, "SetUIScaleValue"):
            try:
                cur_scale = None
                if hasattr(dev_svc, "GetUIScaleValue"):
                    cur_scale = float(dev_svc.GetUIScaleValue() or 0.0)
                if cur_scale is None or abs(cur_scale - target_scale) > 0.01:
                    dev_svc.SetUIScaleValue(target_scale)
            except Exception:
                pass
    except Exception:
        pass


def run_playtester_hook():
    cfg_path = os.environ.get("EVOMU_PLAYTESTER_CFG", "") or os.environ.get("EVOMU_INCLIENT_CFG", "")
    if not cfg_path or not os.path.exists(cfg_path):
        return
    cfg = json.load(open(cfg_path, "r"))
    for _ in range(160):
        sm = getattr(__builtin__, "sm", None)
        if sm is not None and hasattr(sm, "IsServiceRunning") and sm.IsServiceRunning("machoNet"):
            break
        H._sleep_ms(250)
    sm = getattr(__builtin__, "sm", None)
    try:
        import evomu_site
        evomu_site._install_logmodule_hook(propagate=True)
        evomu_site._install_fsd_typelist_preload_hook(preload_typelist=True)
    except Exception:
        pass
    _install_flight_recorder_hooks(sm)
    _install_warp_telemetry(sm)
    try:
        H._wait_for_session(
            sm,
            cfg.get("user", "demo"),
            cfg.get("password", "demo-secret"),
            int(cfg.get("char_id", 90000001)),
            timeout_sec=120.0,
            defer_char_select=bool(cfg.get("defer_char_select", False)),
        )
    except Exception:
        pass
    _ensure_windowed_mode(
        sm,
        int(cfg.get("window_width") or 0) or None,
        int(cfg.get("window_height") or 0) or None,
        cfg.get("window_left"),
        cfg.get("window_top"),
        cfg.get("window_ui_scale"),
    )
    try:
        import evomu_site
        if hasattr(evomu_site, "_apply_darwin_background_cocoa_state"):
            evomu_site._apply_darwin_background_cocoa_state()
    except Exception:
        pass
    _install_flight_recorder_hooks(sm)
    _install_warp_telemetry(sm)
    srv = PlaytesterRpcServer(cfg, sm)
    srv.serve_forever_on_stackless()


def schedule_startup():
    global _STARTED
    if _STARTED:
        return
    _STARTED = True
    try:
        import uthread
        uthread.new(run_playtester_hook)
    except Exception:
        t = threading.Thread(target=run_playtester_hook)
        t.setDaemon(True)
        t.start()
