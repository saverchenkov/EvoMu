#!/usr/bin/env python3
"""Unit tests for live multi-worker harness focus, PvE combat, docking, and ESI polish.

Covers:
1. macOS Cocoa background guard (`evomu_site.py`): `[NSApp hide:nil]` guarded by
   `respondsToSelector:` and unified `ctypes.CFUNCTYPE` `NSApplication.setActivationPolicy:`
   swizzle forcing Accessory (1) over Regular (0) with idempotent `atexit` restoration.
2. `pve_combat` rat-seen guard (`evomu_inclient_driver.py`): waits for `rat_id` to
   materialize in `michelle`'s ballpark before firing turrets, ignores transient `None`
   ballparks mid-fight, and fails cleanly with `/despawn` when never observed.
3. `planetary` & `structures` docking perimeter recovery (`evomu_inclient_helpers.py`
   and `evomu_inclient_driver.py`): halts undock drift in `planetary`, approaches/warps
   into docking perimeter, retries on `DockingApproach` / `OutsideDockingPerimeter`,
   and honors `allow_time_control` session-timer clear fallbacks.
4. `esi_external` `?order_type=all` (`evomu_inclient_driver.py`): sends required
   `order_type=all` query parameter to `/latest/markets/10000002/orders`.
"""

import atexit
import base64
import builtins
import ctypes
import hashlib
import http.server
import importlib.util
import json
import os
import sys
import threading
import types
import unittest
import urllib.error
import urllib.parse
import urllib.request
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
if HERE not in sys.path:
    sys.path.insert(0, HERE)
if "__builtin__" not in sys.modules:
    sys.modules["__builtin__"] = builtins

import evomu_inclient_driver as drv
import evomu_inclient_helpers as hlp


def _load_isolated_evomu_site(mod_name):
    spec = importlib.util.spec_from_file_location(mod_name, os.path.join(HERE, "evomu_site.py"))
    mod = importlib.util.module_from_spec(spec)
    with mock.patch.dict(sys.modules, {"__builtin__": builtins}), mock.patch.object(
        sys, "meta_path", list(sys.meta_path)
    ):
        spec.loader.exec_module(mod)
    return mod


class _FakeSession(object):
    def __init__(self, char_id=90000001, ship_id=100001, station_id=60003760, sys_id=30000142, corp_id=98000001):
        self.charid = char_id
        self.shipid = ship_id
        self.stationid = station_id
        self.structureid = None
        self.solarsystemid = None if station_id else sys_id
        self.solarsystemid2 = sys_id
        self.corpid = corp_id
        self.allianceid = None
        self.fleetid = None
        self.warfactionid = None
        self.mutating = 0
        self.changing = None


class _FakeBall(object):
    def __init__(self, bid, x, y, z, radius=100.0, mode=0):
        self.id = bid
        self.x = float(x)
        self.y = float(y)
        self.z = float(z)
        self.radius = float(radius)
        self.mode = int(mode)


class _FakeBallpark(object):
    def __init__(self, ship_id=100001, ship_pos=(0.0, 0.0, 0.0), ship_radius=100.0):
        self.ego = ship_id
        self.balls = {ship_id: _FakeBall(ship_id, ship_pos[0], ship_pos[1], ship_pos[2], radius=ship_radius)}
        self.slimItems = {
            ship_id: types.SimpleNamespace(itemID=ship_id, categoryID=6, groupID=25, typeID=587, ownerID=90000001)
        }

    def add_entity(self, eid, pos, category_id=2, group_id=15, type_id=35832, radius=1000.0, owner_id=0):
        self.balls[eid] = _FakeBall(eid, pos[0], pos[1], pos[2], radius=radius)
        self.slimItems[eid] = types.SimpleNamespace(
            itemID=eid,
            categoryID=category_id,
            groupID=group_id,
            typeID=type_id,
            ownerID=owner_id,
        )

    def remove_entity(self, eid):
        self.balls.pop(eid, None)
        self.slimItems.pop(eid, None)

    def GetBall(self, bid):
        return self.balls.get(bid)

    def GetInvItem(self, bid):
        return self.slimItems.get(bid)

    def GetSurfaceDist(self, a_id, b_id):
        ba = self.balls.get(a_id)
        bb = self.balls.get(b_id)
        if ba is None or bb is None:
            return None
        dx = ba.x - bb.x
        dy = ba.y - bb.y
        dz = ba.z - bb.z
        dist = (dx * dx + dy * dy + dz * dz) ** 0.5
        return max(0.0, dist - ba.radius - bb.radius)


class _FakeSM(object):
    def __init__(self, remote_map=None, local_map=None):
        self._remote = dict(remote_map or {})
        self.services = dict(local_map or {})

    def RemoteSvc(self, name):
        if name not in self._remote:
            raise KeyError("Unmocked RemoteSvc(%r)" % (name,))
        return self._remote[name]

    def GetService(self, name):
        return self.services.get(name)

    def IsServiceRunning(self, name):
        return name in self.services


class _FakeIPC(object):
    def __init__(self):
        self.events = []

    def notify(self, payload):
        self.events.append(("notify", payload))

    def request(self, payload):
        self.events.append(("request", payload))
        return {"ok": True}


class _BaseLivePolishTest(unittest.TestCase):
    def setUp(self):
        self._orig_session = getattr(builtins, "session", None)
        self._orig_sm = getattr(builtins, "sm", None)
        self._sleep_patcher = mock.patch.object(drv, "_sleep_ms", lambda *_a, **_kw: None)
        self._sleep_sim_patcher = mock.patch.object(drv, "_sleep_sim_ms", lambda *_a, **_kw: None)
        self._hlp_sleep_patcher = mock.patch.object(hlp, "_sleep_ms", lambda *_a, **_kw: None)
        self._hlp_sleep_sim_patcher = mock.patch.object(hlp, "_sleep_sim_ms", lambda *_a, **_kw: None)
        self._sleep_patcher.start()
        self._sleep_sim_patcher.start()
        self._hlp_sleep_patcher.start()
        self._hlp_sleep_sim_patcher.start()

    def tearDown(self):
        self._sleep_patcher.stop()
        self._sleep_sim_patcher.stop()
        self._hlp_sleep_patcher.stop()
        self._hlp_sleep_sim_patcher.stop()
        if self._orig_session is None:
            if hasattr(builtins, "session"):
                delattr(builtins, "session")
        else:
            builtins.session = self._orig_session
        if self._orig_sm is None:
            if hasattr(builtins, "sm"):
                delattr(builtins, "sm")
        else:
            builtins.sm = self._orig_sm

    def _install_env(self, sess, sm):
        builtins.session = sess
        builtins.sm = sm


class CocoaBackgroundFocusTests(unittest.TestCase):
    _POLICY_IMP_TYPE = ctypes.CFUNCTYPE(ctypes.c_bool, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_long)

    @classmethod
    def _make_runtime(cls, responds_to_hide=True, include_set_policy_method=True, orig_policy_cb=None):
        classes = {
            b"NSApplication": 1001,
            b"NSWindow": 1002,
            b"NSObject": 1003,
            b"NSThread": 1004,
            b"NSRunningApplication": 1005,
        }
        sel_names = {}
        methods = {
            (1002, b"orderOut:"): [2001, 9001],
            (1002, b"makeKeyAndOrderFront:"): [2002, 8001],
            (1002, b"orderFront:"): [2003, 8002],
            (1002, b"orderFrontRegardless"): [2004, 8003],
            (1002, b"makeKeyWindow"): [2005, 8004],
            (1002, b"makeMainWindow"): [2006, 8005],
            (1002, b"deminiaturize:"): [2007, 8006],
            (1001, b"activateIgnoringOtherApps:"): [2008, 8007],
            (1001, b"activate"): [2009, 8008],
            (1001, b"unhide:"): [2010, 8009],
            (1001, b"unhideWithoutActivation"): [2011, 8010],
            (1001, b"arrangeInFront:"): [2012, 8011],
            (1005, b"activateWithOptions:"): [2013, 8012],
            (1005, b"unhide"): [2014, 8013],
            (1003, b"self"): [2015, 9009],
        }
        retained_orig_cb = None
        orig_policy_ptr = 0
        if include_set_policy_method:
            retained_orig_cb = orig_policy_cb if orig_policy_cb is not None else cls._POLICY_IMP_TYPE(
                lambda _self, _cmd, _policy: True
            )
            orig_policy_ptr = ctypes.cast(retained_orig_cb, ctypes.c_void_p).value
            methods[(1001, b"setActivationPolicy:")] = [2016, orig_policy_ptr]

        set_imp_calls = []

        def _sel(name):
            return sel_names.setdefault(name, 3000 + len(sel_names))

        def _get_m(cls_p, sel_id):
            sname = next((k for k, v in sel_names.items() if v == sel_id), None)
            info = methods.get((cls_p, sname))
            return info[0] if info else 0

        def _get_imp(m_p):
            for info in methods.values():
                if info[0] == m_p:
                    return info[1]
            return 0

        def _set_imp(m_p, new_imp):
            set_imp_calls.append((m_p, new_imp))
            for info in methods.values():
                if info[0] == m_p:
                    old = info[1]
                    info[1] = new_imp
                    return old
            return 0

        msg_calls = []
        wins = [5001]

        def _msg_factory(restype, *argtypes):
            def _fake_msg(recv, sel_id, *extra):
                sname = next((k for k, v in sel_names.items() if v == sel_id), None)
                msg_calls.append((recv, sname, extra, restype))
                if sname == b"isMainThread":
                    return True
                if sname == b"sharedApplication":
                    return 4001
                if sname == b"setActivationPolicy:":
                    return True
                if sname == b"respondsToSelector:":
                    target_sel_name = next((k for k, v in sel_names.items() if v == extra[0]), None)
                    return bool(responds_to_hide) if target_sel_name == b"hide:" else False
                if sname == b"windows":
                    return 4002
                if sname == b"count":
                    return len(wins)
                if sname == b"objectAtIndex:":
                    return wins[extra[0]]
                return None

            return _fake_msg

        fake_libobjc = types.SimpleNamespace(
            objc_getClass=lambda name: classes.get(name, 0),
            sel_registerName=_sel,
            class_getInstanceMethod=_get_m,
            method_getImplementation=_get_imp,
            method_setImplementation=_set_imp,
            objc_autoreleasePoolPush=lambda: 99,
            objc_autoreleasePoolPop=lambda _tok: None,
            objc_msgSend=object(),
        )
        return {
            "libobjc": fake_libobjc,
            "libsystem": types.SimpleNamespace(pthread_main_np=lambda: 1),
            "msg_factory": _msg_factory,
            "methods": methods,
            "msg_calls": msg_calls,
            "sel_names": sel_names,
            "set_imp_calls": set_imp_calls,
            "orig_policy_cb": retained_orig_cb,
            "orig_policy_ptr": orig_policy_ptr,
        }

    def test_apply_darwin_background_cocoa_state_calls_hide_when_responds_and_skips_when_unsupported(self):
        # Positive: respondsToSelector:@selector(hide:) == True -> invokes [NSApp hide:nil]
        site_yes = _load_isolated_evomu_site("evomu_site_focus_hide_yes")
        rt_yes = self._make_runtime(responds_to_hide=True)
        registered_exit = []
        with mock.patch.object(site_yes.sys, "platform", "darwin"), mock.patch.dict(
            os.environ, {"EVOMU_BACKGROUND_MODE": "order_out"}
        ), mock.patch.object(atexit, "register", side_effect=registered_exit.append):
            self.assertTrue(
                site_yes._install_darwin_background_cocoa_guard(
                    libobjc=rt_yes["libobjc"],
                    appkit=object(),
                    msg_factory=rt_yes["msg_factory"],
                    libsystem=rt_yes["libsystem"],
                )
            )
        calls = rt_yes["msg_calls"]
        s_hide = rt_yes["sel_names"][b"hide:"]
        self.assertIn((4001, b"setActivationPolicy:", (1,), ctypes.c_bool), calls)
        self.assertIn((4001, b"deactivate", (), None), calls)
        self.assertIn((4001, b"respondsToSelector:", (s_hide,), ctypes.c_bool), calls)
        self.assertIn((4001, b"hide:", (None,), None), calls)
        self.assertIn((5001, b"orderOut:", (None,), None), calls)
        self.assertLess(
            calls.index((4001, b"respondsToSelector:", (s_hide,), ctypes.c_bool)),
            calls.index((4001, b"hide:", (None,), None)),
        )

        # Negative: respondsToSelector:@selector(hide:) == False -> skips hide: cleanly
        site_no = _load_isolated_evomu_site("evomu_site_focus_hide_no")
        rt_no = self._make_runtime(responds_to_hide=False)
        with mock.patch.object(site_no.sys, "platform", "darwin"), mock.patch.dict(
            os.environ, {"EVOMU_BACKGROUND_MODE": "order_out"}
        ), mock.patch.object(atexit, "register", side_effect=registered_exit.append):
            self.assertTrue(
                site_no._install_darwin_background_cocoa_guard(
                    libobjc=rt_no["libobjc"],
                    appkit=object(),
                    msg_factory=rt_no["msg_factory"],
                    libsystem=rt_no["libsystem"],
                )
            )
        calls_no = rt_no["msg_calls"]
        self.assertIn((4001, b"respondsToSelector:", (rt_no["sel_names"][b"hide:"],), ctypes.c_bool), calls_no)
        self.assertFalse(any(c[1] == b"hide:" for c in calls_no))
        self.assertIn((4001, b"setActivationPolicy:", (1,), ctypes.c_bool), calls_no)
        self.assertIn((4001, b"deactivate", (), None), calls_no)
        self.assertIn((5001, b"orderOut:", (None,), None), calls_no)

    def test_set_activation_policy_cfunctype_swizzle_forces_accessory_and_restores_on_atexit(self):
        forwarded_policies = []
        orig_ret = [True]

        def _orig_policy_py(self_ptr, cmd_sel, policy):
            forwarded_policies.append((int(self_ptr), int(cmd_sel), int(policy)))
            return bool(orig_ret[0])

        orig_cb = self._POLICY_IMP_TYPE(_orig_policy_py)
        site_sw = _load_isolated_evomu_site("evomu_site_focus_policy_swizzle")
        rt = self._make_runtime(
            responds_to_hide=True,
            include_set_policy_method=True,
            orig_policy_cb=orig_cb,
        )
        registered_exit = []
        with mock.patch.object(site_sw.sys, "platform", "darwin"), mock.patch.dict(
            os.environ, {"EVOMU_BACKGROUND_MODE": "order_out"}
        ), mock.patch.object(atexit, "register", side_effect=registered_exit.append):
            self.assertTrue(
                site_sw._install_darwin_background_cocoa_guard(
                    libobjc=rt["libobjc"],
                    appkit=object(),
                    msg_factory=rt["msg_factory"],
                    libsystem=rt["libsystem"],
                )
            )
            swizzled_ptr = rt["methods"][(1001, b"setActivationPolicy:")][1]
            self.assertIsInstance(swizzled_ptr, int)
            self.assertNotEqual(swizzled_ptr, 0)
            self.assertNotEqual(swizzled_ptr, rt["orig_policy_ptr"])
            # Real CFUNCTYPE trampoline is retained in _BG_COCOA_RETAINED_REFS against GC.
            retained_ptrs = [
                ctypes.cast(ref, ctypes.c_void_p).value
                for ref in site_sw._BG_COCOA_RETAINED_REFS
                if isinstance(ref, ctypes._CFuncPtr)
            ]
            self.assertIn(swizzled_ptr, retained_ptrs)

            # Execute the REAL ctypes.CFUNCTYPE C-ABI trampoline directly!
            swizzled_fn = self._POLICY_IMP_TYPE(swizzled_ptr)
            res_reg = swizzled_fn(4001, 999, 0)
            res_neg = swizzled_fn(4001, 999, -1)
            res_acc = swizzled_fn(4001, 999, 1)
            res_proh = swizzled_fn(4001, 999, 2)
            for res in (res_reg, res_neg, res_acc, res_proh):
                self.assertIs(res, True)

            # Underlying IMP returning NO (False) propagates strictly as bool False.
            orig_ret[0] = False
            res_false = swizzled_fn(4001, 999, 0)
            self.assertIs(res_false, False)
            orig_ret[0] = True

        self.assertEqual(
            forwarded_policies,
            [(4001, 999, 1), (4001, 999, 1), (4001, 999, 1), (4001, 999, 2), (4001, 999, 1)],
        )

        # When EVOMU_BACKGROUND_MODE is unset, Regular (0) passes through unchanged.
        forwarded_policies.clear()
        with mock.patch.object(site_sw.sys, "platform", "darwin"), mock.patch.dict(os.environ, {}, clear=True):
            self.assertIs(swizzled_fn(4001, 999, 0), True)
        self.assertEqual(forwarded_policies, [(4001, 999, 0)])

        # Verify atexit restoration callback restores orig_policy_ptr once and is idempotent.
        self.assertEqual(len(registered_exit), 1)
        restore_cb = registered_exit[0]
        set_imp_count_before = len(rt["set_imp_calls"])
        self.assertTrue(restore_cb())
        self.assertEqual(rt["methods"][(1001, b"setActivationPolicy:")][1], rt["orig_policy_ptr"])
        self.assertEqual(len(rt["set_imp_calls"]), set_imp_count_before + 1)
        # Second invocation must be a safe idempotent no-op.
        self.assertFalse(restore_cb())
        self.assertEqual(len(rt["set_imp_calls"]), set_imp_count_before + 1)

        # Missing setActivationPolicy: method on NSApplication must not fail guard installation.
        site_missing = _load_isolated_evomu_site("evomu_site_focus_policy_missing")
        rt_missing = self._make_runtime(include_set_policy_method=False)
        missing_exit = []
        with mock.patch.object(site_missing.sys, "platform", "darwin"), mock.patch.dict(
            os.environ, {"EVOMU_BACKGROUND_MODE": "order_out"}
        ), mock.patch.object(atexit, "register", side_effect=missing_exit.append):
            self.assertTrue(
                site_missing._install_darwin_background_cocoa_guard(
                    libobjc=rt_missing["libobjc"],
                    appkit=object(),
                    msg_factory=rt_missing["msg_factory"],
                    libsystem=rt_missing["libsystem"],
                )
            )
        self.assertEqual(missing_exit, [])


class PveCombatRatSeenGuardTests(_BaseLivePolishTest):
    def _run_pve_scenario(self, mode, slash_out=None):
        """mode in ('delayed_addballs2_one_volley', 'transient_none_bp_midfight', 'never_seen')"""
        sess = _FakeSession(ship_id=100001, station_id=60003760, sys_id=30000142)
        ipc = _FakeIPC()
        bp = _FakeBallpark(100001, ship_pos=(0.0, 0.0, 0.0))
        rat_id = 778001
        wreck_id = 778002
        slash_log = slash_out if slash_out is not None else []
        bal = [1000000.0]
        mat_reads = [0]
        combat_ticks = [0]
        activated_events = []
        rat_materialized = [False]
        next_id = [6100]
        items = {
            778099: {"itemID": 778099, "typeID": 15331, "quantity": 1, "locationID": wreck_id, "flagID": 0},
        }
        bounty_ready = [False]

        class _DynamicMichelle(object):
            @property
            def _Michelle__bp(self):
                if mode == "delayed_addballs2_one_volley":
                    mat_reads[0] += 1
                    # Delayed AddBalls2: rat_id absent on polls #1 & #2, materializes on poll #3.
                    if mat_reads[0] == 3 and not rat_materialized[0]:
                        rat_materialized[0] = True
                        bp.add_entity(rat_id, (1500.0, 0.0, 0.0), category_id=11, group_id=615, type_id=16997)
                    return bp
                if mode == "transient_none_bp_midfight":
                    # On combat round 1 (combat_ticks == 2), return transient None ballpark!
                    if combat_ticks[0] == 2:
                        return None
                    return bp
                return bp

        michelle = _DynamicMichelle()

        def fake_slash(_sm, cmd, **_kw):
            slash_log.append(cmd)
            if cmd.startswith("/createitem"):
                parts = cmd.split()
                next_id[0] += 1
                iid = next_id[0]
                items[iid] = {
                    "itemID": iid,
                    "typeID": int(parts[1]),
                    "quantity": int(parts[2]) if len(parts) > 2 else 1,
                    "locationID": 60003760,
                    "flagID": 4,
                }
                return {"itemID": iid}
            if cmd == "/spawnnpc 16997":
                if mode == "transient_none_bp_midfight":
                    rat_materialized[0] = True
                    bp.add_entity(rat_id, (1500.0, 0.0, 0.0), category_id=11, group_id=615, type_id=16997)
                elif mode == "never_seen":
                    # Even if an unrelated wreck ball exists, rat_id itself never materializes.
                    bp.add_entity(wreck_id, (1500.0, 0.0, 0.0), category_id=2, group_id=186, type_id=26573)
                return {"npcID": rat_id}
            return {"ok": True}

        def fake_activate(gun_id, eff, tgt):
            activated_events.append((gun_id, eff, tgt, rat_materialized[0], rat_id in bp.balls))
            return True

        def fake_advance(_sm, _ipc, secs):
            if secs == 6:
                combat_ticks[0] += 1
                if mode == "delayed_addballs2_one_volley":
                    # Tick 1 = post-AddTarget; Tick 2 = combat round 1 -> 1-volley kill!
                    if combat_ticks[0] == 2:
                        bp.remove_entity(rat_id)
                        bp.add_entity(wreck_id, (1500.0, 0.0, 0.0), category_id=2, group_id=186, type_id=26573)
                        bounty_ready[0] = True
                elif mode == "transient_none_bp_midfight":
                    # Tick 1 = post-AddTarget; Tick 2 = round 1 (bp=None!); Tick 3 = round 2 (rat alive);
                    # Tick 4 = round 3 (rat killed + wreck).
                    if combat_ticks[0] == 4:
                        bp.remove_entity(rat_id)
                        bp.add_entity(wreck_id, (1500.0, 0.0, 0.0), category_id=2, group_id=186, type_id=26573)
                        bounty_ready[0] = True
            elif secs >= 1200 and bounty_ready[0]:
                bal[0] += 4875.0
                bounty_ready[0] = False

        def inv_bind(loc_id, call=None):
            bid_val = int(loc_id)

            def _list():
                return [dict(r) for r in items.values() if r["locationID"] == bid_val]

            def _add(iid, src_loc=None, flag=4):
                rec = items[int(iid)]
                rec["locationID"] = bid_val
                rec["flagID"] = int(flag) if flag is not None else 4
                return True

            bound = types.SimpleNamespace(Add=_add, List=_list)
            if call and call[0] == "List":
                return bound, _list()
            return bound, None

        sm = _FakeSM(
            {
                "invbroker": types.SimpleNamespace(MachoBindObject=inv_bind),
                "dogmaIM": types.SimpleNamespace(
                    AddTarget=lambda *_a: True,
                    MachoBindObject=lambda *_a: (
                        types.SimpleNamespace(
                            SetModuleOnline=lambda *_x: True,
                            TakeModuleOffline=lambda *_x: True,
                            Activate=fake_activate,
                            Deactivate=lambda *_x: True,
                        ),
                        None,
                    ),
                ),
                "account": types.SimpleNamespace(GetCashBalance=lambda *_a: bal[0]),
            },
            local_map={"michelle": michelle},
        )
        self._install_env(sess, sm)
        with mock.patch.object(drv, "_try_slash", side_effect=fake_slash), mock.patch.object(
            drv, "_undock_ship", lambda *_a, **_kw: setattr(sess, "stationid", None)
        ), mock.patch.object(
            drv, "_dock_station", lambda *_a, **_kw: setattr(sess, "stationid", 60003760)
        ), mock.patch.object(
            drv,
            "_get_beyonce",
            lambda *_a, **_kw: types.SimpleNamespace(
                CmdSetSpeedFraction=lambda *_: None,
                CmdFollowBall=lambda *_: None,
                CmdStop=lambda *_: None,
            ),
        ), mock.patch.object(drv, "_advance_clock", side_effect=fake_advance):
            res = drv._journey_pve_combat({"sm": sm, "ipc": ipc, "primary_ship_id": 100001})
        return res, slash_log, activated_events

    def test_pve_combat_waits_for_rat_materialization_handles_transient_none_bp_and_despawns_if_never_seen(self):
        # (a) Delayed AddBalls2 (rat appears on poll #3) followed by 1-volley kill -> PASSES cleanly;
        # turrets MUST NOT be activated before rat_id materializes in balls!
        (passed, metrics), slashes, acts = self._run_pve_scenario("delayed_addballs2_one_volley")
        self.assertTrue(passed, msg="metrics=%r" % (metrics,))
        self.assertTrue(metrics["rat_seen_in_ballpark"])
        self.assertTrue(metrics["rat_destroyed"])
        self.assertEqual(metrics["combat_rounds"], 1)
        self.assertGreaterEqual(len(acts), 1)
        self.assertTrue(all(ev[3] and ev[4] for ev in acts), msg="Turret fired before rat seen: %r" % (acts,))
        self.assertFalse(any(c.startswith("/despawn") for c in slashes))

        # (b) Transient bp_pve = None on round 1 must NOT falsely mark rat_destroyed=True.
        (p_none, m_none), slashes_none, _ = self._run_pve_scenario("transient_none_bp_midfight")
        self.assertTrue(p_none, msg="metrics=%r" % (m_none,))
        self.assertTrue(m_none["rat_seen_in_ballpark"])
        self.assertTrue(m_none["rat_destroyed"])
        self.assertEqual(m_none["combat_rounds"], 3)
        self.assertFalse(any(c.startswith("/despawn") for c in slashes_none))

        # (c) Rat never materializes -> fails cleanly BEFORE firing turrets and despawns server NPC.
        never_slashes = []
        with self.assertRaises(RuntimeError) as ctx_err:
            self._run_pve_scenario("never_seen", slash_out=never_slashes)
        self.assertIn("never appeared in client ballpark", str(ctx_err.exception))
        self.assertIn("/despawn 778001", never_slashes)


class DockingPerimeterRecoveryTests(_BaseLivePolishTest):
    def test_planetary_halts_undock_drift_and_recovers_from_slow_hauler_docking_approach(self):
        sess = _FakeSession(ship_id=100001, station_id=60003760, sys_id=30000142)
        ipc = _FakeIPC()
        hauler_id = 8801
        cc_id = 8802
        bp = _FakeBallpark(hauler_id, ship_pos=(1000.0, 0.0, 0.0), ship_radius=500.0)
        bp.add_entity(60003760, (0.0, 0.0, 0.0), category_id=3, group_id=15, type_id=52678, radius=1000.0)
        michelle = types.SimpleNamespace(GetBallpark=lambda: bp)
        events = []
        dock_calls = [0]
        dock_approach_errors = [0]

        class _FakeBeyonce(object):
            def CmdStop(self):
                events.append("CmdStop")

            def CmdSetSpeedFraction(self, frac):
                events.append(("CmdSetSpeedFraction", frac))

            def CmdFollowBall(self, tgt, dist):
                events.append(("CmdFollowBall", tgt, dist))

        def fake_advance(_sm, _ipc, secs, **_kw):
            events.append(("AdvanceClock", int(secs)))
            if int(secs) == 1800:
                # Simulate residual 25 km coasting even after CmdStop (stress-testing _dock_station recovery!)
                bp.balls[hauler_id].x = 26500.0
            elif ("CmdFollowBall", 60003760, 0.0) in events:
                # Slow Charon (~60 m/s): moves 60 * secs meters closer to station.
                bp.balls[hauler_id].x = max(1500.0, bp.balls[hauler_id].x - 60.0 * float(secs))
            return True

        def fake_station_dock(st_id):
            dock_calls[0] += 1
            dist = bp.GetSurfaceDist(hauler_id, st_id)
            # Trigger an explicit DockingApproach on the first Dock attempt (e.g. server perimeter mismatch)
            # so retry-loop recovery inside _dock_station is genuinely exercised during planetary!
            if dock_calls[0] == 1 or dist > 2500.0:
                dock_approach_errors[0] += 1
                raise RuntimeError("UserError('DockingApproach', {'dist': %.1f})" % max(dist, 4200.0))
            sess.stationid = st_id
            sess.solarsystemid = None
            return True

        sm = _FakeSM(
            {
                "planetMgr": types.SimpleNamespace(
                    UserUpdateNetwork=lambda *_a: {"ok": True},
                    GetPlanetResourceInfo=lambda pid: {"planetID": pid, "resources": [2268]},
                ),
                "invbroker": types.SimpleNamespace(
                    MachoBindObject=lambda *_a: (
                        types.SimpleNamespace(Add=lambda *_x, **_kw: None),
                        [
                            {"itemID": hauler_id, "typeID": 20185, "singleton": 1, "flagID": 4},
                            {"itemID": cc_id, "typeID": 2524, "quantity": 1, "flagID": 4},
                        ],
                    )
                ),
                "stationSvc": types.SimpleNamespace(Dock=fake_station_dock),
            },
            local_map={"michelle": michelle},
        )
        self._install_env(sess, sm)

        def fake_board(_sm, sid, **_kw):
            sess.shipid = sid

        def fake_undock(_sm, **_kw):
            sess.stationid = None
            sess.solarsystemid = 30000142

        with mock.patch.object(drv, "_try_slash", lambda *_a, **_kw: {"ok": True}), mock.patch.object(
            drv, "_board_station_ship", side_effect=fake_board
        ), mock.patch.object(drv, "_undock_ship", side_effect=fake_undock), mock.patch.object(
            drv, "_get_beyonce", lambda *_a, **_kw: _FakeBeyonce()
        ), mock.patch.object(hlp, "_get_beyonce", lambda *_a, **_kw: _FakeBeyonce()), mock.patch.object(
            drv, "_advance_clock", side_effect=fake_advance
        ), mock.patch.object(hlp, "_advance_clock", side_effect=fake_advance), mock.patch.object(
            hlp, "_clear_session_timer", lambda *_a, **_kw: True
        ), mock.patch.object(hlp, "_wait_view_settled", lambda *_a, **_kw: None), mock.patch.object(
            hlp, "_ensure_view", lambda *_a, **_kw: None
        ), mock.patch.object(drv, "_ensure_docked_jita", lambda *_a, **_kw: None), mock.patch.object(
            drv, "_ensure_home_ship", lambda *_a, **_kw: None
        ):
            passed, metrics = drv._journey_planetary({"sm": sm, "ipc": ipc, "primary_ship_id": 100001})

        self.assertTrue(passed, msg="metrics=%r" % (metrics,))
        self.assertEqual(sess.stationid, 60003760)
        self.assertIn("CmdStop", events)
        self.assertLess(events.index("CmdStop"), events.index(("AdvanceClock", 1800)))
        self.assertIn(("CmdFollowBall", 60003760, 0.0), events)
        # Adaptive step sizing used 90s steps when >20 km away so Charon cleared 25 km without exhausting retries.
        self.assertIn(("AdvanceClock", 90), events)
        self.assertEqual(dock_approach_errors[0], 1)
        self.assertGreaterEqual(dock_calls[0], 2)

    def test_structures_recovers_from_docking_approach_after_anchor_and_warps_if_far(self):
        # Case A: Full _journey_structures where anchored Astrahus spawns 35 km surface distance away
        # (matching server's 60 km center offset in structure_anchoring_rules.rs:29-54).
        sess = _FakeSession(ship_id=100001, station_id=60003760, sys_id=30000142, corp_id=98000001)
        ipc = _FakeIPC()
        struct_id = 1040099999
        bp = _FakeBallpark(100001, ship_pos=(0.0, 0.0, 0.0), ship_radius=500.0)
        michelle = types.SimpleNamespace(GetBallpark=lambda: bp, _Michelle__bp=bp)
        nav_ops = []
        dock_calls = []

        class _FakePerimBeyonce(object):
            def CmdWarpToStuff(self, *_a):
                nav_ops.append(("warp", _a))

            def CmdSetSpeedFraction(self, frac):
                nav_ops.append(("speed", frac))

            def CmdFollowBall(self, tgt, dist):
                nav_ops.append(("follow", tgt, dist))

        def fake_anchor(_cit_id, _name):
            # Spawn structure 60 km center-to-center (radius 24.5 km + ship 0.5 km -> 35 km surface distance!)
            bp.add_entity(struct_id, (60000.0, 0.0, 0.0), category_id=65, group_id=1657, type_id=35832, radius=24500.0)
            return {"structureID": struct_id}

        def fake_advance(_sm, _ipc, secs):
            if ("follow", struct_id, 0.0) in nav_ops and struct_id in bp.balls:
                # Slow Charon (~60 m/s) approaches structure along +X.
                b_ship = bp.balls[100001]
                b_ship.x = min(34500.0, b_ship.x + 60.0 * float(secs))
            return True

        def fake_dock_struct(sid):
            dist = bp.GetSurfaceDist(100001, sid)
            dock_calls.append((sid, dist))
            if dist is None or dist > 2500.0:
                raise RuntimeError("UserError('DockingApproach', {'dist': %r})" % (dist,))
            sess.structureid = sid
            sess.solarsystemid = None
            return True

        def fake_slash(_sm, cmd, **_kw):
            if cmd == "/load me 56201 1":
                return [200056201, {"itemID": 200056201, "typeID": 56201}]
            return {"ok": True}

        def fake_inv_bind(_loc, call=None):
            bound = types.SimpleNamespace(Add=lambda *_a, **_kw: True)
            if call and call[0] == "List":
                return bound, [
                    {"itemID": 100001, "typeID": 20185, "quantity": 1, "singleton": 1},
                    {"itemID": 3583200, "typeID": 35832, "quantity": 1},
                ]
            return bound, None

        sm = _FakeSM(
            {
                "invbroker": types.SimpleNamespace(MachoBindObject=fake_inv_bind),
                "beyonce": types.SimpleNamespace(CmdStargateJump=lambda *_a: True),
                "accessGroupBookmarkMgr": types.SimpleNamespace(BookmarkStaticLocation=lambda *_a: [901]),
                "structureDeployment": types.SimpleNamespace(Anchor=fake_anchor),
                "structureDocking": types.SimpleNamespace(
                    Dock=fake_dock_struct,
                    Undock=lambda _sid: setattr(sess, "structureid", None),
                ),
                "structureDirectory": types.SimpleNamespace(
                    GetMyCorporationStructures=lambda: {},
                    GetMyDockableStructures=lambda *_a: [],
                ),
                "structureControl": types.SimpleNamespace(
                    TakeControl=lambda *_a: True,
                    GetStructurePilot=lambda *_a: 90000001,
                    ReleaseControl=lambda *_a: True,
                ),
            },
            local_map={
                "michelle": michelle,
                "invCache": types.SimpleNamespace(
                    GetInventoryFromId=lambda *_a: types.SimpleNamespace(Add=lambda *_x: True)
                ),
            },
        )
        self._install_env(sess, sm)
        with mock.patch.object(drv, "_try_slash", side_effect=fake_slash), mock.patch.object(
            drv, "_undock_ship", lambda *_a, **_kw: setattr(sess, "stationid", None)
        ), mock.patch.object(drv, "_get_beyonce", lambda *_a, **_kw: _FakePerimBeyonce()), mock.patch.object(
            drv, "_warp_full", lambda *_a, **_kw: None
        ), mock.patch.object(drv, "_advance_clock", side_effect=fake_advance), mock.patch.object(
            drv, "_clear_session_timer", lambda *_a, **_kw: True
        ), mock.patch.object(drv, "_wait_session_attr", lambda *_a, **_kw: True), mock.patch.object(
            drv, "_ensure_view", lambda *_a, **_kw: None
        ), mock.patch.object(drv, "_wait_view_settled", lambda *_a, **_kw: None), mock.patch.object(
            drv, "_wait_warp_fx_settled", lambda *_a, **_kw: None
        ), mock.patch.object(drv, "_cleanup_corp_structures", lambda *_a, **_kw: None), mock.patch.object(
            drv, "_ensure_docked_jita", lambda *_a, **_kw: None
        ), mock.patch.object(drv, "_ensure_home_ship", lambda *_a, **_kw: None), mock.patch.object(
            drv, "_resign_player_corp", lambda *_a, **_kw: None
        ):
            passed, metrics = drv._journey_structures(
                {"sm": sm, "ipc": ipc, "primary_ship_id": 100001, "baseline_corp_id": 1000167}
            )

        self.assertTrue(passed, msg="metrics=%r" % (metrics,))
        self.assertIn(("follow", struct_id, 0.0), nav_ops)
        self.assertEqual(len(dock_calls), 1)
        self.assertLessEqual(dock_calls[0][1], 2500.0)

        # Case B: Stale/empty client ballpark hits DockingApproach then OutsideDockingPerimeter, retries and succeeds.
        sess_r = _FakeSession(ship_id=100001, station_id=None, sys_id=30000144)
        retry_attempts = [0]
        retry_nav = []
        retry_adv = []

        class _RetryBeyonce(object):
            def CmdSetSpeedFraction(self, frac):
                retry_nav.append(("speed", frac))

            def CmdFollowBall(self, tgt, dist):
                retry_nav.append(("follow", tgt, dist))

        def flaky_struct_dock(sid):
            retry_attempts[0] += 1
            if retry_attempts[0] == 1:
                raise RuntimeError("UserError('DockingApproach', {})")
            if retry_attempts[0] == 2:
                raise RuntimeError("OutsideDockingPerimeter: surface_dist=4200m")
            sess_r.structureid = sid
            return True

        sm_r = _FakeSM({"structureDocking": types.SimpleNamespace(Dock=flaky_struct_dock)})
        self._install_env(sess_r, sm_r)
        with mock.patch.object(drv, "_get_beyonce", lambda *_a, **_kw: _RetryBeyonce()), mock.patch.object(
            drv, "_advance_clock", lambda _sm, _ipc, secs: retry_adv.append(int(secs)) or True
        ), mock.patch.object(drv, "_clear_session_timer", lambda *_a, **_kw: True), mock.patch.object(
            drv, "_wait_session_attr", lambda *_a, **_kw: True
        ):
            drv._dock_structure(sm_r, struct_id, ipc=ipc, solar_system_id=30000144)
        self.assertEqual(sess_r.structureid, struct_id)
        self.assertEqual(retry_attempts[0], 3)
        self.assertIn(("follow", struct_id, 0.0), retry_nav)
        self.assertEqual(len(retry_adv), 2)

        # Case C: Far structure (>=150 km) warps via _warp_full before docking.
        sess_w = _FakeSession(ship_id=100001, station_id=None, sys_id=30000144)
        bp_w = _FakeBallpark(100001, ship_pos=(0.0, 0.0, 0.0), ship_radius=500.0)
        bp_w.add_entity(struct_id, (300000.0, 0.0, 0.0), radius=1000.0)
        warps = []

        def fake_warp(_sm, _b, dest_id, **_kw):
            warps.append(dest_id)
            bp_w.balls[100001].x = 297500.0

        sm_w = _FakeSM(
            {"structureDocking": types.SimpleNamespace(Dock=lambda sid: setattr(sess_w, "structureid", sid))},
            local_map={"michelle": types.SimpleNamespace(GetBallpark=lambda: bp_w)},
        )
        self._install_env(sess_w, sm_w)
        with mock.patch.object(drv, "_get_beyonce", lambda *_a, **_kw: _RetryBeyonce()), mock.patch.object(
            drv, "_warp_full", side_effect=fake_warp
        ), mock.patch.object(drv, "_clear_session_timer", lambda *_a, **_kw: True), mock.patch.object(
            drv, "_wait_session_attr", lambda *_a, **_kw: True
        ):
            drv._dock_structure(sm_w, struct_id, ipc=ipc, solar_system_id=30000144)
        self.assertEqual(warps, [struct_id])
        self.assertEqual(sess_w.structureid, struct_id)

        # Case D: allow_time_control=False forwards flag to _clear_session_timer and falls back to _wait_session_timer_clear.
        sess_tc = _FakeSession(ship_id=100001, station_id=None, sys_id=30000144)
        clear_kwargs = []
        wait_timer_calls = []
        sm_tc = _FakeSM(
            {"structureDocking": types.SimpleNamespace(Dock=lambda sid: setattr(sess_tc, "structureid", sid))}
        )
        self._install_env(sess_tc, sm_tc)
        with mock.patch.object(
            drv,
            "_clear_session_timer",
            lambda *_a, **kw: clear_kwargs.append(kw) or False,
        ), mock.patch.object(
            drv,
            "_wait_session_timer_clear",
            lambda **kw: wait_timer_calls.append(kw),
        ), mock.patch.object(drv, "_wait_session_attr", lambda *_a, **_kw: True):
            drv._dock_structure(sm_tc, struct_id, allow_time_control=False, ipc=ipc, solar_system_id=30000144)
        self.assertEqual(len(clear_kwargs), 1)
        self.assertIs(clear_kwargs[0].get("allow_time_control"), False)
        self.assertEqual(len(wait_timer_calls), 1)
        self.assertEqual(sess_tc.structureid, struct_id)

        # Case E (negative): Non-perimeter error propagates immediately without retry.
        sess_err = _FakeSession(ship_id=100001, station_id=None, sys_id=30000144)
        err_calls = [0]

        def scrambled_dock(_sid):
            err_calls[0] += 1
            raise RuntimeError("ShipWarpScrambled")

        sm_err = _FakeSM({"structureDocking": types.SimpleNamespace(Dock=scrambled_dock)})
        self._install_env(sess_err, sm_err)
        with mock.patch.object(drv, "_clear_session_timer", lambda *_a, **_kw: True):
            with self.assertRaises(RuntimeError) as ctx_err:
                drv._dock_structure(sm_err, struct_id, ipc=ipc, solar_system_id=30000144)
        self.assertIn("ShipWarpScrambled", str(ctx_err.exception))
        self.assertEqual(err_calls[0], 1)


class EsiExternalOrderTypeTests(_BaseLivePolishTest):
    def test_esi_external_requests_order_type_all_and_fails_if_endpoint_returns_400(self):
        sess = _FakeSession(corp_id=1000167)
        self._install_env(sess, _FakeSM())
        seen_get_paths = []
        valid_token = "live_polish_test_jwt_token"
        pkce_codes = {}
        state = {"force_orders_400": False}

        class _StrictOrdersEsiHandler(http.server.BaseHTTPRequestHandler):
            def log_message(self, _fmt, *_args):
                return

            def _send_json(self, code, obj):
                body = json.dumps(obj).encode("utf-8")
                self.send_response(code)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def do_POST(self):
                ln = int(self.headers.get("Content-Length", "0") or "0")
                raw = self.rfile.read(ln).decode("utf-8")
                form = {k: v[0] for k, v in urllib.parse.parse_qs(raw).items()}
                if self.path == "/v2/oauth/authorize":
                    code = "code_live_polish"
                    pkce_codes[code] = form.get("code_challenge", "")
                    self.send_response(302)
                    self.send_header("Location", "eveauth-evomu://callback?code=%s" % code)
                    self.send_header("Content-Length", "0")
                    self.end_headers()
                    return
                if self.path == "/v2/oauth/token":
                    code = form.get("code", "")
                    verifier = form.get("code_verifier", "")
                    expected = base64.urlsafe_b64encode(
                        hashlib.sha256(verifier.encode("ascii")).digest()
                    ).decode("ascii").rstrip("=")
                    if pkce_codes.get(code) != expected:
                        self._send_json(400, {"error": "invalid_grant"})
                        return
                    self._send_json(200, {"access_token": valid_token, "token_type": "Bearer"})
                    return
                self._send_json(404, {"error": "not found"})

            def do_GET(self):
                auth = self.headers.get("Authorization", "")
                seen_get_paths.append(self.path)
                parsed = urllib.parse.urlparse(self.path)
                qs = urllib.parse.parse_qs(parsed.query)
                if parsed.path == "/latest/status":
                    self._send_json(200, {"players": 1})
                elif parsed.path == "/openapi.json":
                    self._send_json(200, {"openapi": "3.0.3", "paths": {"/latest/status": {}}})
                elif parsed.path == "/latest/characters/90000001":
                    self._send_json(200, {"name": "Pilot", "corporation_id": 1000167})
                elif parsed.path == "/latest/corporations/1000167":
                    self._send_json(200, {"name": "State War Academy"})
                elif parsed.path == "/latest/universe/systems/30000142":
                    self._send_json(200, {"name": "Jita"})
                elif parsed.path == "/latest/universe/types/587":
                    self._send_json(200, {"name": "Rifter"})
                elif parsed.path == "/latest/markets/10000002/orders":
                    # Mirror crates/eve-esi/src/esi/router.rs:823-835: missing order_type -> HTTP 400.
                    if state["force_orders_400"] or qs.get("order_type") != ["all"]:
                        self._send_json(400, {"error": "Missing required query parameter 'order_type'"})
                        return
                    self._send_json(200, [{"order_id": 42, "type_id": 34}])
                elif parsed.path.startswith("/latest/characters/90000001/"):
                    if auth != "Bearer %s" % valid_token:
                        self._send_json(401, {"error": "unauthorized"})
                        return
                    if parsed.path.endswith("/wallet"):
                        self._send_json(200, 5000000.0)
                    elif parsed.path.endswith("/skills"):
                        self._send_json(200, {"skills": [], "total_sp": 1000})
                    elif parsed.path.endswith("/assets"):
                        self._send_json(200, [{"item_id": 100001}])
                    elif parsed.path.endswith("/fittings") or parsed.path.endswith("/orders"):
                        self._send_json(200, [])
                    else:
                        self._send_json(404, {"error": "unknown"})
                else:
                    self._send_json(404, {"error": "not found"})

        srv = http.server.HTTPServer(("127.0.0.1", 0), _StrictOrdersEsiHandler)
        port = srv.server_address[1]
        t = threading.Thread(target=srv.serve_forever, daemon=True)
        t.start()
        self.addCleanup(lambda: (srv.shutdown(), srv.server_close()))

        # Confirm mock server strictly rejects /latest/markets/10000002/orders without ?order_type=all
        with self.assertRaises(urllib.error.HTTPError) as http_err:
            urllib.request.urlopen("http://127.0.0.1:%d/latest/markets/10000002/orders" % port, timeout=3.0)
        self.assertEqual(http_err.exception.code, 400)
        http_err.exception.close()
        seen_get_paths.clear()

        ctx = {
            "esi_port": port,
            "char_id": 90000001,
            "baseline_corp_id": 1000167,
            "user": "demo",
            "password": "demo-secret",
        }
        passed, metrics = drv._journey_esi_external(ctx)
        self.assertTrue(passed, msg="metrics=%r" % (metrics,))
        self.assertTrue(metrics["endpoint_checks"]["market_orders"])
        self.assertIn("/latest/markets/10000002/orders?order_type=all", seen_get_paths)
        self.assertNotIn("/latest/markets/10000002/orders", seen_get_paths)

        # Negative: 400 on market orders fails closed
        state["force_orders_400"] = True
        passed_bad, metrics_bad = drv._journey_esi_external(ctx)
        self.assertFalse(passed_bad)
        self.assertFalse(metrics_bad["endpoint_checks"]["market_orders"])


if __name__ == "__main__":
    unittest.main()
