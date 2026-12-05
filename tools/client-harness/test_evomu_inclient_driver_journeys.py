#!/usr/bin/env python3
"""Unit tests for evomu_inclient_driver.py serializer safety and journey wire-contract fixes (Refs #1201, #1205)."""

import builtins
import json
import os
import sys
import tempfile
import types
import unittest
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
if HERE not in sys.path:
    sys.path.insert(0, HERE)

import evomu_inclient_driver as drv
import evomu_inclient_helpers as helpers


class _KeyVal(object):
    """Simulates EVE utillib.KeyVal (non-JSON-serializable object with public __dict__)."""

    def __init__(self, **kwargs):
        for k, v in kwargs.items():
            setattr(self, k, v)

    def __repr__(self):
        items = ", ".join("%s=%r" % (k, v) for k, v in sorted(self.__dict__.items()))
        return "KeyVal(%s)" % items


class _SlottedToken(object):
    """Simulates a C-extension object with __slots__ and no __dict__."""

    __slots__ = ("label",)

    def __init__(self, label):
        self.label = label

    def __repr__(self):
        return "<SlottedToken %s>" % self.label


class _FakeSession(object):
    def __init__(self, char_id=90000001, ship_id=100001, station_id=60003760, sys_id=30000142, corpid=1000167):
        self.userid = 1
        self.charid = char_id
        self.shipid = ship_id
        self.stationid = station_id
        self.structureid = None
        self.solarsystemid = None if station_id else sys_id
        self.solarsystemid2 = sys_id
        self.corpid = corpid
        self.allianceid = None
        self.fleetid = None
        self.warfactionid = None
        self.mutating = 0
        self.changing = None
        self.nextSessionChange = None


class _FakeIPC(object):
    def __init__(self, handler=None):
        self.requests = []
        self.notifications = []
        self._handler = handler

    def request(self, payload):
        # Verify every outbound IPC payload is strictly JSON-serializable.
        json.dumps(payload)
        self.requests.append(payload)
        if self._handler is not None:
            return self._handler(payload)
        return {"ok": True}

    def notify(self, payload):
        json.dumps(payload)
        self.notifications.append(payload)
        return {"ok": True}


class _FakeBall(object):
    def __init__(self, ball_id, x=0.0, y=0.0, z=0.0, radius=100.0):
        self.id = ball_id
        self.x = x
        self.y = y
        self.z = z
        self.radius = radius


class _FakeSlim(object):
    def __init__(self, item_id, category_id=0, group_id=0, type_id=0):
        self.itemID = item_id
        self.categoryID = category_id
        self.groupID = group_id
        self.typeID = type_id


class _FakeBallpark(object):
    def __init__(self, ship_id, ship_pos=(0.0, 0.0, 0.0), use_get_surface_dist=True):
        self.ship_id = ship_id
        self.balls = {ship_id: _FakeBall(ship_id, *ship_pos, radius=50.0)}
        self.slims = {ship_id: _FakeSlim(ship_id, category_id=6, group_id=25, type_id=32880)}
        self._use_get_surface_dist = use_get_surface_dist

    def add_entity(self, ball_id, pos, category_id=0, group_id=0, type_id=0, radius=100.0):
        self.balls[ball_id] = _FakeBall(ball_id, *pos, radius=radius)
        self.slims[ball_id] = _FakeSlim(ball_id, category_id=category_id, group_id=group_id, type_id=type_id)

    def move_ship(self, pos):
        sb = self.balls[self.ship_id]
        sb.x, sb.y, sb.z = pos

    def GetBall(self, ball_id):
        return self.balls.get(ball_id)

    def GetInvItem(self, ball_id):
        return self.slims.get(ball_id)

    def GetSurfaceDist(self, a, b):
        if not self._use_get_surface_dist:
            raise AttributeError("GetSurfaceDist disabled")
        ba = self.balls.get(a)
        bb = self.balls.get(b)
        if ba is None or bb is None:
            return None
        dx = ba.x - bb.x
        dy = ba.y - bb.y
        dz = ba.z - bb.z
        dist = (dx * dx + dy * dy + dz * dz) ** 0.5
        return max(0.0, dist - ba.radius - bb.radius)


class _SimpleSM(object):
    def __init__(self, remote_map=None, local_map=None):
        self._remote = dict(remote_map or {})
        self._local = dict(local_map or {})

    def RemoteSvc(self, name):
        if name not in self._remote:
            raise KeyError("Unmocked RemoteSvc(%r)" % (name,))
        return self._remote[name]

    def GetService(self, name):
        return self._local.get(name)

    def IsServiceRunning(self, name):
        return name in self._local


class _BaseDriverTest(unittest.TestCase):
    def setUp(self):
        self._had_session = hasattr(builtins, "session")
        self._old_session = getattr(builtins, "session", None)
        self._had_sm = hasattr(builtins, "sm")
        self._old_sm = getattr(builtins, "sm", None)
        self._sleep_patch = mock.patch.object(drv, "_sleep_ms", lambda _ms: None)
        self._sleep_patch.start()
        self._helpers_sleep_patch = mock.patch.object(helpers, "_sleep_ms", lambda _ms: None)
        self._helpers_sleep_patch.start()

    def tearDown(self):
        self._sleep_patch.stop()
        self._helpers_sleep_patch.stop()
        if self._had_session:
            builtins.session = self._old_session
        elif hasattr(builtins, "session"):
            delattr(builtins, "session")
        if self._had_sm:
            builtins.sm = self._old_sm
        elif hasattr(builtins, "sm"):
            delattr(builtins, "sm")

    def _install_env(self, sess, sm):
        builtins.session = sess
        builtins.sm = sm


class DriverSerializerAndHelpersTests(_BaseDriverTest):
    def test_json_safe_and_format_evidence_handle_keyvals_slotted_objects_bytes_and_cycles(self):
        kv = _KeyVal(mailID=42, subject="Hi", nested=_KeyVal(tag=b"abc"), _private="hidden")
        cycle = {}
        cycle["self"] = cycle
        payload = {
            "kv": kv,
            "slotted": _SlottedToken("tok"),
            "set_val": {1, 2},
            "int_key_dict": {10: "ten"},
            "cycle": cycle,
        }
        safe = drv._json_safe(payload)
        encoded = json.dumps(safe, sort_keys=True)
        decoded = json.loads(encoded)
        self.assertEqual(decoded["kv"]["mailID"], 42)
        self.assertEqual(decoded["kv"]["nested"]["tag"], "abc")
        self.assertNotIn("_private", decoded["kv"])
        self.assertEqual(decoded["slotted"], "<SlottedToken tok>")
        self.assertEqual(sorted(decoded["set_val"]), [1, 2])
        self.assertEqual(decoded["int_key_dict"]["10"], "ten")
        self.assertIsInstance(decoded["cycle"], dict)

        ev = drv._format_evidence(
            True,
            [{"service": "mailMgr", "method": "SendMail"}],
            {"raw": kv, "slot": _SlottedToken("x")},
            None,
            "",
        )
        self.assertIn('"mailID": 42', ev)
        self.assertIn("<SlottedToken x>", ev)

    def test_json_safe_handles_non_utf8_bytes_non_ascii_unicode_and_bad_str(self):
        """Regression for F-02: non-UTF-8 bytes, non-ASCII dict keys/values, and raising __str__."""
        class _RaisingStr(object):
            def __str__(self):
                raise UnicodeEncodeError("ascii", "\u2603", 0, 1, "ordinal not in range")

            def __repr__(self):
                return "<RaisingStr \u2603>"

        payload = {
            "raw_bytes": b"\xff\xfe\x80abc",
            "raw_bytearray": bytearray(b"\xffok"),
            "caf\xe9": "\u2603 snowman",
            _KeyVal(label="\u00fc"): b"\x80\xff",
            "bad_str": _RaisingStr(),
        }
        safe = drv._json_safe(payload)
        encoded = json.dumps(safe, sort_keys=True)
        decoded = json.loads(encoded)
        self.assertEqual(decoded["raw_bytes"], "\ufffd\ufffd\ufffdabc")
        self.assertEqual(decoded["raw_bytearray"], "\ufffdok")
        self.assertEqual(decoded["caf\xe9"], "\u2603 snowman")
        self.assertIn("bad_str", decoded)
        self.assertIn("RaisingStr", decoded["bad_str"])
        # Verify _safe_text handles non-UTF-8 bytes even when _TEXT_TYPE is distinct from bytes (Py2.7 simulation).
        self.assertEqual(drv._safe_text(b"\xff\xfe"), "\ufffd\ufffd")
        self.assertEqual(drv._safe_text("\u2603"), "\u2603")

    def test_execute_all_journeys_pre_reset_failure_sanitizes_keyval_telemetry(self):
        """Regression for F-02: pre_reset_tb failure path must also sanitize entry before JSON/IPC."""
        sess = _FakeSession()
        sm = _SimpleSM(
            remote_map={
                "invbroker": types.SimpleNamespace(MachoBindObject=lambda *_a: (None, [])),
            },
            local_map={"publicGatewaySvc": object()},
        )
        self._install_env(sess, sm)
        ipc = _FakeIPC()
        executed = []
        reset_calls = [0]

        def flaky_reset(*_a, **_kw):
            reset_calls[0] += 1
            if reset_calls[0] == 1:
                raise RuntimeError("pre-reset boom")

        def j_first(_ctx):
            executed.append("first")
            return True, {}

        def j_second(_ctx):
            executed.append("second")
            return True, {"ok": True}

        with tempfile.TemporaryDirectory() as tmpdir:
            out_path = os.path.join(tmpdir, "real_client_outcomes.json")
            cfg = {
                "out_dir": tmpdir,
                "silent": True,
                "only_journeys": ["launch_login", "gm_tools"],
            }
            fake_handlers = [
                ("launch_login", j_first),
                ("gm_tools", j_second),
            ]
            with mock.patch.object(drv, "_JOURNEY_HANDLERS", fake_handlers), \
                 mock.patch.object(drv, "_wait_for_session", return_value=90000001), \
                 mock.patch.object(drv, "_sync_quasar_gateway", return_value=None), \
                 mock.patch.object(drv, "_configure_host_gm_bridge", lambda **_kw: None), \
                 mock.patch.object(drv, "_reset_baseline_state", side_effect=flaky_reset), \
                 mock.patch.object(drv, "_install_rpc_recorder", return_value=[None]), \
                 mock.patch.object(
                     drv,
                     "collect_sim_time_telemetry",
                     return_value={"sim_kv": _KeyVal(raw=b"\xff\xfe", slot=_SlottedToken("pre"))},
                 ):
                outcomes = drv._execute_all_journeys(cfg, ipc)

            # First journey failed in pre_reset_tb with KeyVal telemetry; second still ran cleanly!
            self.assertEqual(executed, ["second"])
            self.assertFalse(outcomes["launch_login"]["passed"])
            self.assertTrue(outcomes["launch_login"]["metrics"]["pre_reset_failed"])
            self.assertEqual(outcomes["launch_login"]["sim_kv"]["raw"], "\ufffd\ufffd")
            self.assertEqual(outcomes["launch_login"]["sim_kv"]["slot"], "<SlottedToken pre>")
            self.assertTrue(outcomes["gm_tools"]["passed"])
            with open(out_path, "r") as f:
                persisted = json.load(f)
            self.assertEqual(persisted["launch_login"]["sim_kv"]["raw"], "\ufffd\ufffd")
            self.assertTrue(persisted["gm_tools"]["passed"])

    def test_execute_all_journeys_survives_keyval_metrics_and_continues_to_next_journey(self):
        """Regression for mail_notifications KeyVal crash aborting all subsequent journeys."""
        sess = _FakeSession()
        sm = _SimpleSM(
            remote_map={
                "invbroker": types.SimpleNamespace(MachoBindObject=lambda *_a: (None, [])),
            },
            local_map={"publicGatewaySvc": object()},
        )
        self._install_env(sess, sm)
        ipc = _FakeIPC(
            handler=lambda p: {"ok": True, "char2_id": 90000002} if p.get("cmd") == "ensure_client2_ready" else {"ok": True}
        )
        executed = []

        def j_first(_ctx):
            executed.append("mail_notifications")
            return True, {
                "mail_id": _KeyVal(mailID=9001, extra=_SlottedToken("raw")),
                "calendar_event_id": _KeyVal(eventID=77),
            }

        def j_second(_ctx):
            executed.append("gm_tools")
            return True, {"ok": True}

        with tempfile.TemporaryDirectory() as tmpdir:
            out_path = os.path.join(tmpdir, "real_client_outcomes.json")
            cfg = {
                "out_dir": tmpdir,
                "silent": True,
                "only_journeys": ["mail_notifications", "gm_tools"],
            }
            fake_handlers = [
                ("mail_notifications", j_first),
                ("gm_tools", j_second),
            ]
            with mock.patch.object(drv, "_JOURNEY_HANDLERS", fake_handlers), \
                 mock.patch.object(drv, "_wait_for_session", return_value=90000001), \
                 mock.patch.object(drv, "_sync_quasar_gateway", return_value=None), \
                 mock.patch.object(drv, "_configure_host_gm_bridge", lambda **_kw: None), \
                 mock.patch.object(drv, "_reset_baseline_state", lambda *_a, **_kw: None), \
                 mock.patch.object(drv, "_install_rpc_recorder", return_value=[None]), \
                 mock.patch.object(drv, "collect_sim_time_telemetry", return_value={"sim_raw": _KeyVal(v=1)}):
                outcomes = drv._execute_all_journeys(cfg, ipc)

            self.assertEqual(executed, ["mail_notifications", "gm_tools"])
            self.assertTrue(outcomes["mail_notifications"]["passed"])
            self.assertTrue(outcomes["gm_tools"]["passed"])
            with open(out_path, "r") as f:
                persisted = json.load(f)
            self.assertEqual(persisted["mail_notifications"]["metrics"]["mail_id"]["mailID"], 9001)
            self.assertEqual(persisted["mail_notifications"]["sim_raw"]["v"], 1)
            self.assertTrue(persisted["gm_tools"]["passed"])

    def test_extract_entity_id_variants_and_negatives(self):
        self.assertEqual(drv._extract_entity_id(12345), 12345)
        self.assertEqual(drv._extract_entity_id({"itemID": 200024187}), 200024187)
        self.assertEqual(drv._extract_entity_id(_KeyVal(contractID=88001)), 88001)
        self.assertEqual(drv._extract_entity_id([200024187, {"itemID": 200024187, "typeID": 56201}]), 200024187)
        self.assertEqual(drv._extract_entity_id([{"eventID": 55}]), 55)
        # Negative / malformed values must return 0.
        for bad in (None, False, True, 0, -42, [], {}, _KeyVal(itemID=0), _KeyVal(itemID=True), "not-an-id"):
            self.assertEqual(drv._extract_entity_id(bad), 0, "Expected 0 for %r" % (bad,))


class DriverNineClearBugsTests(_BaseDriverTest):
    def test_bug1_mail_notifications_unpacks_keyval_ids_and_serializes(self):
        sess = _FakeSession()
        ipc = _FakeIPC()
        mail_svc = types.SimpleNamespace(
            SendMail=lambda *_a: _KeyVal(mailID=5001),
            CreateLabel=lambda *_a: _KeyVal(labelID=16),
        )
        cal_svc = types.SimpleNamespace(
            CreatePersonalEvent=lambda *_a: _KeyVal(eventID=9002),
        )
        macho = types.SimpleNamespace(GetTime=lambda: 133000000000000000)
        sm = _SimpleSM({"mailMgr": mail_svc, "calendarMgr": cal_svc, "machoNet": macho})
        self._install_env(sess, sm)

        passed, metrics = drv._journey_mail_notifications({"sm": sm, "ipc": ipc, "char2_id": 90000002})
        self.assertTrue(passed)
        self.assertEqual(metrics["mail_id"], 5001)
        self.assertEqual(metrics["label_id"], 16)
        self.assertEqual(metrics["calendar_event_id"], 9002)
        self.assertEqual(ipc.requests[0], {"cmd": "c2_read_mail", "mail_id": 5001})
        # Strictly JSON-serializable even without default=str.
        json.dumps(metrics)

        # Unkeyed KeyVal on calendar event still serializes safely instead of crashing.
        cal_svc_unkeyed = types.SimpleNamespace(CreatePersonalEvent=lambda *_a: _KeyVal(customCode="EV-7"))
        sm2 = _SimpleSM({"mailMgr": mail_svc, "calendarMgr": cal_svc_unkeyed, "machoNet": macho})
        passed2, metrics2 = drv._journey_mail_notifications({"sm": sm2, "ipc": ipc, "char2_id": 90000002})
        self.assertTrue(passed2)
        self.assertEqual(metrics2["calendar_event_id"], {"customCode": "EV-7"})
        json.dumps(metrics2)

        # Negative (P2-2): invalid/missing mailID from SendMail must fail closed instead of falling back to mail_id=1.
        for bad_mail in (None, 0, False, {"ok": True}, _KeyVal(status="sent")):
            bad_ipc = _FakeIPC()
            bad_mail_svc = types.SimpleNamespace(
                SendMail=lambda *_a, _rep=bad_mail: _rep,
                CreateLabel=lambda *_a: 16,
            )
            sm_bad = _SimpleSM({"mailMgr": bad_mail_svc, "calendarMgr": cal_svc, "machoNet": macho})
            with self.assertRaises(RuntimeError) as ctx_err:
                drv._journey_mail_notifications({"sm": sm_bad, "ipc": bad_ipc, "char2_id": 90000002})
            self.assertIn("invalid mailID", str(ctx_err.exception))
            self.assertEqual(bad_ipc.requests, [])

    def test_bug2_structures_unpacks_two_element_load_list_and_fails_on_empty(self):
        ipc = _FakeIPC()
        installed_cores = []

        def run_with_load_reply(load_reply):
            sess = _FakeSession(corpid=98000001)

            def fake_try_slash(_sm, cmd, **_kw):
                if cmd.startswith("/load me 56201"):
                    return load_reply
                if cmd.startswith("/createitem 35832"):
                    return {"itemID": 300100}
                return {"itemID": 300101}

            inv_bound = types.SimpleNamespace(Add=lambda item_id, *_a, **_kw: installed_cores.append(item_id))
            inv_svc = types.SimpleNamespace(
                MachoBindObject=lambda loc_id, call=None: (
                    (inv_bound, [
                        {"itemID": 100001, "typeID": 20185, "quantity": 1, "singleton": 1},
                        {"itemID": 300100, "typeID": 35832, "quantity": 1},
                    ])
                    if call else (inv_bound, None)
                )
            )
            deploy_svc = types.SimpleNamespace(
                Anchor=lambda cid, _name: {"structureID": 1000005001},
            )
            ctrl_svc = types.SimpleNamespace(
                TakeControl=lambda sid: {"ok": True},
                GetStructurePilot=lambda sid: 90000001,
                ReleaseControl=lambda sid: {"ok": True},
            )
            dock_svc = types.SimpleNamespace(
                Dock=lambda sid: setattr(sess, "structureid", sid),
                Undock=lambda sid: setattr(sess, "structureid", None),
            )
            inv_cache = types.SimpleNamespace(GetInventoryFromId=lambda _id: types.SimpleNamespace(Add=lambda *_a: None))
            b_perim_obj = types.SimpleNamespace(CmdWarpToStuff=lambda *_a: None)
            sm = _SimpleSM(
                remote_map={
                    "invbroker": inv_svc,
                    "beyonce": types.SimpleNamespace(CmdStargateJump=lambda *_a: None),
                    "accessGroupBookmarkMgr": types.SimpleNamespace(BookmarkStaticLocation=lambda *_a: [777001]),
                    "structureDeployment": deploy_svc,
                    "structureControl": ctrl_svc,
                    "structureDocking": dock_svc,
                    "structureDirectory": types.SimpleNamespace(
                        GetMyCorporationStructures=lambda: [],
                        GetMyDockableStructures=lambda _sys: [],
                    ),
                },
                local_map={"invCache": inv_cache},
            )
            self._install_env(sess, sm)
            with mock.patch.object(drv, "_try_slash", side_effect=fake_try_slash), \
                 mock.patch.object(drv, "_undock_ship", lambda *_a, **_kw: setattr(sess, "stationid", None)), \
                 mock.patch.object(drv, "_get_beyonce", lambda *_a, **_kw: b_perim_obj), \
                 mock.patch.object(drv, "_warp_full", lambda *_a, **_kw: None), \
                 mock.patch.object(drv, "_dock_station", lambda *_a, **_kw: setattr(sess, "stationid", 60003760)), \
                 mock.patch.object(drv, "_advance_clock", lambda *_a, **_kw: None), \
                 mock.patch.object(drv, "_sleep_sim_ms", lambda *_a, **_kw: None), \
                 mock.patch.object(drv, "_clear_session_timer", lambda *_a, **_kw: None), \
                 mock.patch.object(drv, "_wait_session_attr", lambda *_a, **_kw: True), \
                 mock.patch.object(drv, "_wait_warp_fx_settled", lambda *_a, **_kw: None), \
                 mock.patch.object(drv, "_ensure_view", lambda *_a, **_kw: None), \
                 mock.patch.object(drv, "_wait_view_settled", lambda *_a, **_kw: None), \
                 mock.patch.object(drv, "_cleanup_corp_structures", lambda *_a, **_kw: None), \
                 mock.patch.object(drv, "_ensure_docked_jita", lambda *_a, **_kw: None), \
                 mock.patch.object(drv, "_ensure_home_ship", lambda *_a, **_kw: None), \
                 mock.patch.object(drv, "_resign_player_corp", lambda *_a, **_kw: None):
                return drv._journey_structures({
                    "sm": sm,
                    "ipc": ipc,
                    "char_id": 90000001,
                    "primary_ship_id": 100001,
                    "baseline_corp_id": 1000167,
                    "cfg": {},
                })

        # Positive: real server returns [itemID, {itemID, ...}].
        passed, _metrics = run_with_load_reply([200024187, {"itemID": 200024187, "typeID": 56201}])
        self.assertTrue(passed)
        self.assertIn(200024187, installed_cores)

        # Negative: empty list must fail loudly instead of continuing with core_id=0.
        with self.assertRaises(RuntimeError) as ctx_err:
            run_with_load_reply([])
        self.assertIn("Failed to spawn Quantum Core", str(ctx_err.exception))

    def test_bug3_mining_loop_skips_3au_jita_rock_warps_to_perimeter_belt_locks_and_mines(self):
        """Regression for #1201 mining_loop: never lock a 3.01 AU rock; jump/warp to belt, lock, then activate."""
        sess = _FakeSession(ship_id=100001, station_id=60003760, sys_id=30000142)
        ipc = _FakeIPC()
        venture_id = 200500
        miner_id = 200501

        bp_jita = _FakeBallpark(venture_id, ship_pos=(0.0, 0.0, 0.0))
        # Distant 3.01 AU asteroid in Jita (0 belts in Jita).
        bp_jita.add_entity(750000001, (449865268257.0, 0.0, 0.0), category_id=25, group_id=462, type_id=1228)

        bp_perim = _FakeBallpark(venture_id, ship_pos=(0.0, 0.0, 0.0))
        belt1_pos = (1.0e11, 0.0, 0.0)
        belt2_pos = (4.0e11, 0.0, 0.0)
        bp_perim.add_entity(40009232, belt1_pos, category_id=2, group_id=9, type_id=15)
        # Belt 2 rock inserted first in dict order so naive iteration would pick a 3e11 m rock!
        bp_perim.add_entity(750009999, (belt2_pos[0] + 200.0, 0.0, 0.0), category_id=25, group_id=462, type_id=1228)
        bp_perim.add_entity(750009001, (belt1_pos[0] + 3500.0, 0.0, 0.0), category_id=25, group_id=462, type_id=1228)
        bp_perim.add_entity(750009002, (belt1_pos[0] + 250.0, -100.0, 150.0), category_id=25, group_id=462, type_id=1228)

        michelle = types.SimpleNamespace(_Michelle__bp=bp_jita)
        events = []
        target_state = {"locked_id": 0, "pending_id": 0}

        def active_bp():
            return michelle._Michelle__bp

        def fake_add_target(tid):
            dist = active_bp().GetSurfaceDist(venture_id, tid)
            events.append(("AddTarget", tid, dist))
            if dist is None or dist > 15000.0:
                raise RuntimeError("TargetTooFar: Target is %.0f m away (max 15000 m)" % (dist or 9e12))
            target_state["pending_id"] = tid

        def fake_advance_clock(_sm, _ipc, secs):
            events.append(("advance_clock", secs))
            if target_state["pending_id"] and secs >= 5:
                target_state["locked_id"] = target_state["pending_id"]

        def fake_activate(mod_id, effect, target_id=None):
            events.append(("Activate", mod_id, effect, target_id))
            if target_state["locked_id"] != target_id:
                raise RuntimeError("TargetNotLocked: target %r not yet locked" % (target_id,))
            dist = active_bp().GetSurfaceDist(venture_id, target_id)
            if dist is None or dist > 10000.0:
                raise RuntimeError("TargetTooFar for Miner I: %.0f m" % (dist or 9e12))
            return {"ok": True}

        dogma_bound = types.SimpleNamespace(
            SetModuleOnline=lambda *_a: {"ok": True},
            Activate=fake_activate,
            Deactivate=lambda *_a: {"ok": True},
        )
        dogma_svc = types.SimpleNamespace(
            AddTarget=fake_add_target,
            MachoBindObject=lambda *_a: (dogma_bound, None),
        )
        inv_bound = types.SimpleNamespace(Add=lambda *_a, **_kw: {"ok": True})
        hangar_items_m1 = [
            {"itemID": venture_id, "typeID": 32880, "quantity": 1, "singleton": 0},
            {"itemID": miner_id, "typeID": 483, "quantity": 1},
            {"itemID": 200599, "typeID": 1228, "quantity": 200},
        ]
        inv_svc = types.SimpleNamespace(
            MachoBindObject=lambda loc_id, call=None: (
                (inv_bound, list(hangar_items_m1)) if call else (inv_bound, None)
            )
        )

        def fake_jump(gate_id):
            events.append(("CmdStargateJump", gate_id))
            if gate_id == 50001249:
                sess.solarsystemid = 30000144
                sess.solarsystemid2 = 30000144
                michelle._Michelle__bp = bp_perim
            else:
                sess.solarsystemid = 30000142
                sess.solarsystemid2 = 30000142
                michelle._Michelle__bp = bp_jita

        def fake_warp(_sm, _b, dest_id, **_kw):
            events.append(("warp", dest_id))
            if dest_id == 40009232:
                bp_perim.move_ship(belt1_pos)

        beyonce_svc = types.SimpleNamespace(CmdStargateJump=fake_jump)
        reproc_svc = types.SimpleNamespace(
            MachoBindObject=lambda *_a: (
                types.SimpleNamespace(
                    GetQuotes=lambda *_x: {"ok": True},
                    Reprocess=lambda *_x: (
                        hangar_items_m1.append({"itemID": 200699, "typeID": 34, "quantity": 415}) or {"ok": True}
                    ),
                ),
                None,
            )
        )
        sm = _SimpleSM(
            remote_map={
                "invbroker": inv_svc,
                "dogmaIM": dogma_svc,
                "beyonce": beyonce_svc,
                "reprocessingSvc": reproc_svc,
                "ship": types.SimpleNamespace(AssembleShip=lambda *_a: None),
            },
            local_map={"michelle": michelle},
        )
        self._install_env(sess, sm)

        def fake_slash(_sm, cmd, **_kw):
            if "/createitem 32880" in cmd:
                return {"itemID": venture_id}
            if "/createitem 483" in cmd:
                return {"itemID": miner_id}
            return {"itemID": 200599}

        with mock.patch.object(drv, "_try_slash", side_effect=fake_slash), \
             mock.patch.object(drv, "_board_station_ship", lambda _sm, sid, **_kw: setattr(sess, "shipid", sid)), \
             mock.patch.object(drv, "_undock_ship", lambda *_a, **_kw: setattr(sess, "stationid", None)), \
             mock.patch.object(drv, "_dock_station", lambda *_a, **_kw: setattr(sess, "stationid", 60003760)), \
             mock.patch.object(drv, "_get_beyonce", lambda *_a, **_kw: types.SimpleNamespace()), \
             mock.patch.object(drv, "_warp_full", side_effect=fake_warp), \
             mock.patch.object(drv, "_advance_clock", side_effect=fake_advance_clock), \
             mock.patch.object(drv, "_clear_session_timer", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_wait_session_attr", lambda *_a, **_kw: True), \
             mock.patch.object(drv, "_ensure_view", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_wait_view_settled", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_ensure_home_ship", lambda *_a, **_kw: None):
            passed, metrics = drv._journey_mining_loop({
                "sm": sm,
                "ipc": ipc,
                "primary_ship_id": 100001,
                "cfg": {},
            })

        self.assertTrue(passed)
        # Picked nearest asteroid 750009002 (NOT 3 AU Jita rock 750000001, NOT Belt 2 rock 750009999, NOT 3.5 km rock).
        add_targets = [e for e in events if e[0] == "AddTarget"]
        self.assertEqual(len(add_targets), 1)
        self.assertEqual(add_targets[0][1], 750009002)
        self.assertLess(add_targets[0][2], 10000.0)
        # Clock advanced AFTER AddTarget and BEFORE Activate.
        idx_add = next(i for i, e in enumerate(events) if e[0] == "AddTarget")
        idx_act = next(i for i, e in enumerate(events) if e[0] == "Activate")
        self.assertTrue(any(e[0] == "advance_clock" for e in events[idx_add + 1:idx_act]))

    def test_bug3_mining_loop_approaches_belt_rock_between_10km_and_150km(self):
        """If the closest asteroid at the Perimeter belt is 28 km away, driver approaches it into Miner I range."""
        sess = _FakeSession(ship_id=100001, station_id=60003760, sys_id=30000142)
        ipc = _FakeIPC()
        venture_id = 200600
        miner_id = 200601

        # Disable GetSurfaceDist to also exercise the balls-dict coordinate fallback in _ball_surface_distance_m.
        bp_jita = _FakeBallpark(venture_id, ship_pos=(0.0, 0.0, 0.0), use_get_surface_dist=False)
        bp_perim = _FakeBallpark(venture_id, ship_pos=(0.0, 0.0, 0.0), use_get_surface_dist=False)
        belt_pos = (5.0e10, 0.0, 0.0)
        bp_perim.add_entity(40009232, belt_pos, category_id=2, group_id=9, type_id=15)
        bp_perim.add_entity(750008001, (belt_pos[0] + 28000.0, 0.0, 0.0), category_id=25, group_id=462, type_id=1228)

        michelle = types.SimpleNamespace(_Michelle__bp=bp_jita)
        nav_ops = []

        class _PerimBeyonce(object):
            def CmdSetSpeedFraction(self, frac):
                nav_ops.append(("speed", frac))

            def CmdFollowBall(self, bid, dist):
                nav_ops.append(("follow", bid, dist))
                # Approach moves ship within 2.5 km of target rock.
                tb = bp_perim.GetBall(bid)
                bp_perim.move_ship((tb.x - 2500.0, tb.y, tb.z))

            def CmdStop(self):
                nav_ops.append(("stop",))

        def fake_add_target(tid):
            dist = drv._ball_surface_distance_m(bp_perim, venture_id, tid)
            self.assertIsNotNone(dist)
            self.assertLessEqual(dist, 10000.0)

        inv_bound = types.SimpleNamespace(Add=lambda *_a, **_kw: {"ok": True})
        hangar_items_m2 = [
            {"itemID": venture_id, "typeID": 32880, "quantity": 1, "singleton": 0},
            {"itemID": miner_id, "typeID": 483, "quantity": 1},
            {"itemID": 200699, "typeID": 1228, "quantity": 200},
        ]
        sm = _SimpleSM(
            remote_map={
                "invbroker": types.SimpleNamespace(
                    MachoBindObject=lambda loc_id, call=None: (
                        (inv_bound, list(hangar_items_m2)) if call else (inv_bound, None)
                    )
                ),
                "dogmaIM": types.SimpleNamespace(
                    AddTarget=fake_add_target,
                    MachoBindObject=lambda *_a: (
                        types.SimpleNamespace(
                            SetModuleOnline=lambda *_x: {"ok": True},
                            Activate=lambda *_x: {"ok": True},
                            Deactivate=lambda *_x: {"ok": True},
                        ),
                        None,
                    ),
                ),
                "beyonce": types.SimpleNamespace(
                    CmdStargateJump=lambda gid: (
                        setattr(sess, "solarsystemid2", 30000144 if gid == 50001249 else 30000142),
                        setattr(michelle, "_Michelle__bp", bp_perim if gid == 50001249 else bp_jita),
                    )
                ),
                "reprocessingSvc": types.SimpleNamespace(
                    MachoBindObject=lambda *_a: (
                        types.SimpleNamespace(
                            GetQuotes=lambda *_x: {"ok": True},
                            Reprocess=lambda *_x: (
                                hangar_items_m2.append({"itemID": 200798, "typeID": 34, "quantity": 415}) or {"ok": True}
                            ),
                        ),
                        None,
                    )
                ),
            },
            local_map={"michelle": michelle},
        )
        self._install_env(sess, sm)

        advance_calls = []

        def fake_slash(_sm, cmd, **_kw):
            if "/createitem 32880" in cmd:
                return {"itemID": venture_id}
            if "/createitem 483" in cmd:
                return {"itemID": miner_id}
            return {"itemID": 200699}

        with mock.patch.object(drv, "_try_slash", side_effect=fake_slash), \
             mock.patch.object(drv, "_board_station_ship", lambda _sm, sid, **_kw: setattr(sess, "shipid", sid)), \
             mock.patch.object(drv, "_undock_ship", lambda *_a, **_kw: setattr(sess, "stationid", None)), \
             mock.patch.object(drv, "_dock_station", lambda *_a, **_kw: setattr(sess, "stationid", 60003760)), \
             mock.patch.object(drv, "_get_beyonce", lambda *_a, **_kw: _PerimBeyonce()), \
             mock.patch.object(drv, "_warp_full", lambda _sm, _b, dest, **_kw: bp_perim.move_ship(belt_pos) if dest == 40009232 else None), \
             mock.patch.object(drv, "_advance_clock", side_effect=lambda _sm, _ipc, secs: advance_calls.append(secs)), \
             mock.patch.object(drv, "_clear_session_timer", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_wait_session_attr", lambda *_a, **_kw: True), \
             mock.patch.object(drv, "_ensure_view", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_wait_view_settled", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_ensure_home_ship", lambda *_a, **_kw: None):
            passed, _ = drv._journey_mining_loop({"sm": sm, "ipc": ipc, "primary_ship_id": 100001, "cfg": {}})

        self.assertTrue(passed)
        self.assertEqual(nav_ops, [("speed", 1.0), ("follow", 750008001, 2500.0), ("stop",)])
        self.assertGreaterEqual(advance_calls[0], 100)

    def test_bug3_mining_loop_warps_to_jita_belt_when_present(self):
        """Regression for F-01: Jita-belt branch warps to belt AND warps back to Jita 4-4 (60003760) before docking."""
        sess = _FakeSession(ship_id=100001, station_id=60003760, sys_id=30000142)
        ipc = _FakeIPC()
        venture_id, miner_id = 200700, 200701
        station_pos = (0.0, 0.0, 0.0)
        belt_pos = (2.0e11, 0.0, 0.0)
        bp_jita = _FakeBallpark(venture_id, ship_pos=station_pos)
        bp_jita.add_entity(60003760, station_pos, category_id=3, group_id=15, type_id=52678, radius=1000.0)
        bp_jita.add_entity(40009999, belt_pos, category_id=2, group_id=9, type_id=15)
        bp_jita.add_entity(750007001, (belt_pos[0] + 500.0, 0.0, 0.0), category_id=25, group_id=462, type_id=1228)
        michelle = types.SimpleNamespace(_Michelle__bp=bp_jita)
        warped = []
        jumped = []
        docked = []

        inv_bound = types.SimpleNamespace(Add=lambda *_a, **_kw: {"ok": True})
        hangar_items_m3 = [
            {"itemID": venture_id, "typeID": 32880, "quantity": 1, "singleton": 0},
            {"itemID": miner_id, "typeID": 483, "quantity": 1},
            {"itemID": 200799, "typeID": 1228, "quantity": 200},
        ]
        sm = _SimpleSM(
            remote_map={
                "invbroker": types.SimpleNamespace(
                    MachoBindObject=lambda loc_id, call=None: (
                        (inv_bound, list(hangar_items_m3)) if call else (inv_bound, None)
                    )
                ),
                "dogmaIM": types.SimpleNamespace(
                    AddTarget=lambda tid: self.assertEqual(tid, 750007001),
                    MachoBindObject=lambda *_a: (
                        types.SimpleNamespace(
                            SetModuleOnline=lambda *_x: {"ok": True},
                            Activate=lambda *_x: {"ok": True},
                            Deactivate=lambda *_x: {"ok": True},
                        ),
                        None,
                    ),
                ),
                "beyonce": types.SimpleNamespace(CmdStargateJump=lambda gid: jumped.append(gid)),
                "reprocessingSvc": types.SimpleNamespace(
                    MachoBindObject=lambda *_a: (
                        types.SimpleNamespace(
                            GetQuotes=lambda *_x: {"ok": True},
                            Reprocess=lambda *_x: (
                                hangar_items_m3.append({"itemID": 200898, "typeID": 34, "quantity": 415}) or {"ok": True}
                            ),
                        ),
                        None,
                    )
                ),
            },
            local_map={"michelle": michelle},
        )
        self._install_env(sess, sm)

        def fake_warp(_sm, _b, dest, **_kw):
            warped.append(dest)
            if dest == 40009999:
                bp_jita.move_ship(belt_pos)
            elif dest == 60003760:
                bp_jita.move_ship(station_pos)

        def fake_dock(_sm, station_id, **_kw):
            dist = bp_jita.GetSurfaceDist(venture_id, station_id)
            if dist is None or dist > 2500.0:
                raise RuntimeError("outside_docking_perimeter: dist=%.0f m" % (dist or 9e12))
            docked.append(station_id)
            sess.stationid = station_id

        with mock.patch.object(drv, "_try_slash", return_value={"itemID": 200799}), \
             mock.patch.object(drv, "_board_station_ship", lambda _sm, sid, **_kw: setattr(sess, "shipid", sid)), \
             mock.patch.object(drv, "_undock_ship", lambda *_a, **_kw: setattr(sess, "stationid", None)), \
             mock.patch.object(drv, "_dock_station", side_effect=fake_dock), \
             mock.patch.object(drv, "_get_beyonce", lambda *_a, **_kw: types.SimpleNamespace()), \
             mock.patch.object(drv, "_warp_full", side_effect=fake_warp), \
             mock.patch.object(drv, "_advance_clock", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_clear_session_timer", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_wait_session_attr", lambda *_a, **_kw: True), \
             mock.patch.object(drv, "_ensure_view", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_wait_view_settled", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_ensure_home_ship", lambda *_a, **_kw: None):
            passed, _ = drv._journey_mining_loop({"sm": sm, "ipc": ipc, "primary_ship_id": 100001, "cfg": {}})

        self.assertTrue(passed)
        self.assertIn(40009999, warped)
        self.assertIn(60003760, warped)
        self.assertLess(warped.index(40009999), warped.index(60003760))
        self.assertEqual(docked, [60003760])
        self.assertEqual(jumped, [])

    def test_bug3_mining_loop_fails_loudly_when_no_asteroids_exist(self):
        sess = _FakeSession(ship_id=100001, station_id=60003760, sys_id=30000142)
        ipc = _FakeIPC()
        bp_empty = _FakeBallpark(100001)
        michelle = types.SimpleNamespace(_Michelle__bp=bp_empty)
        sm = _SimpleSM(
            remote_map={
                "invbroker": types.SimpleNamespace(MachoBindObject=lambda *_a: (types.SimpleNamespace(Add=lambda *_x, **_kw: None), [])),
                "dogmaIM": types.SimpleNamespace(MachoBindObject=lambda *_a: (types.SimpleNamespace(SetModuleOnline=lambda *_x: None), None)),
                "beyonce": types.SimpleNamespace(CmdStargateJump=lambda *_a: None),
            },
            local_map={"michelle": michelle},
        )
        self._install_env(sess, sm)
        with mock.patch.object(drv, "_try_slash", return_value={"itemID": 0}), \
             mock.patch.object(drv, "_undock_ship", lambda *_a, **_kw: setattr(sess, "stationid", None)), \
             mock.patch.object(drv, "_dock_station", lambda *_a, **_kw: setattr(sess, "stationid", 60003760)), \
             mock.patch.object(drv, "_get_beyonce", lambda *_a, **_kw: types.SimpleNamespace()), \
             mock.patch.object(drv, "_warp_full", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_clear_session_timer", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_wait_session_attr", lambda *_a, **_kw: True), \
             mock.patch.object(drv, "_ensure_view", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_wait_view_settled", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_ensure_home_ship", lambda *_a, **_kw: None):
            with self.assertRaises(RuntimeError) as ctx_err:
                drv._journey_mining_loop({"sm": sm, "ipc": ipc, "primary_ship_id": 100001, "cfg": {}})
        self.assertIn("No asteroid rock found", str(ctx_err.exception))

    def test_bug4_skills_training_injects_via_purchase_skills_after_giveskill_zero(self):
        """Regression for #1201/#1137/#1138: /giveskill 3301 0 un-injects; driver must PurchaseSkills before SaveSkillQueue."""
        sess = _FakeSession()
        ipc = _FakeIPC()
        brain = {3300: 5, 3301: 5, 3302: 5}
        order_log = []

        def fake_slash(_sm, cmd, **_kw):
            order_log.append(cmd)
            parts = cmd.split()
            if parts[0] == "/giveskill":
                tid, lvl = int(parts[1]), int(parts[2])
                if lvl == 0:
                    brain.pop(tid, None)  # #1137/#1138 behavior: level 0 un-injects!
                else:
                    brain[tid] = lvl
            return {"ok": True}

        def fake_purchase(tids):
            order_log.append(("PurchaseSkills", list(tids)))
            for tid in tids:
                brain.setdefault(int(tid), 0)
            return list(tids)

        def fake_save_queue(queue):
            order_log.append(("SaveSkillQueue", list(queue)))
            for tid, _lvl in queue:
                if int(tid) not in brain:
                    raise RuntimeError("SkillNotInjected: skill %d not in brain" % int(tid))
            return {"ok": True}

        free_sp = [0]
        attrs = {164: 19, 165: 20, 166: 20, 167: 20, 168: 20}
        implants = []

        def fake_inject_sp(_id):
            free_sp[0] += 50000
            return {"ok": True}

        def fake_respec(cha, intel, mem, per, wil):
            attrs.update({164: cha, 165: intel, 166: mem, 167: per, 168: wil})
            return {"ok": True}

        def fake_advance_skill(_sm, _ipc, _secs):
            if 3301 in brain:
                brain[3301] = 1

        bound_skill = types.SimpleNamespace(
            SaveSkillQueue=fake_save_queue,
            GetSkillQueue=lambda: [(3301, 1), (3302, 1)],
            GetSkills=lambda: {k: {"skillLevel": v} for k, v in brain.items()},
        )
        skill_svc = types.SimpleNamespace(
            PurchaseSkills=fake_purchase,
            MachoBindObject=lambda *_a: (bound_skill, None),
            GetFreeSkillPoints=lambda: free_sp[0],
            InjectSkillpoints=fake_inject_sp,
            GetSkillChangesForISIS=lambda: {"ok": True},
            GetAttributes=lambda: dict(attrs),
            RespecCharacter=fake_respec,
            GetImplants=lambda: list(implants),
        )
        inv_svc = types.SimpleNamespace(
            MachoBindObject=lambda *_a: (
                None,
                [
                    {"itemID": 41001, "typeID": 40520, "quantity": 1},
                    {"itemID": 41002, "typeID": 9899, "quantity": 1},
                ],
            )
        )
        def fake_destroy_implant(iid):
            implants[:] = [r for r in implants if r.get("itemID") != iid and r.get("typeID") != iid]
            return None

        dogma_svc = types.SimpleNamespace(
            InjectImplant=lambda _id: (implants.append({"itemID": _id, "typeID": 9899, "implantness": 1}) or {"ok": True}),
            DestroyImplant=fake_destroy_implant,
        )
        sm = _SimpleSM(
            {"skillMgr2": skill_svc, "invbroker": inv_svc, "dogmaIM": dogma_svc},
            local_map={"shipTree": object()},
        )
        self._install_env(sess, sm)

        with mock.patch.object(drv, "_try_slash", side_effect=fake_slash), \
             mock.patch.object(drv, "_advance_clock", side_effect=fake_advance_skill):
            passed, _ = drv._journey_skills_training({"sm": sm, "ipc": ipc, "char_id": 90000001})

        self.assertTrue(passed)
        self.assertEqual(implants, [])
        idx_reset_3302 = order_log.index("/giveskill 3302 0")
        idx_purchase = order_log.index(("PurchaseSkills", [3301, 3302]))
        idx_save = next(i for i, e in enumerate(order_log) if isinstance(e, tuple) and e[0] == "SaveSkillQueue")
        self.assertLess(idx_reset_3302, idx_purchase)
        self.assertLess(idx_purchase, idx_save)

    def test_bug5_market_trade_queries_get_new_price_history_for_same_day_utc(self):
        """Regression for #1205: GetOldPriceHistory is empty on same-day UTC; driver must call GetNewPriceHistory."""
        sess = _FakeSession()
        ipc = _FakeIPC()
        called = []

        def run_market(new_hist_rows, old_hist_rows):
            called.clear()
            bal = [1000000.0]
            active_orders = [{"orderID": 8801, "typeID": 19658, "bid": False}]

            def fake_place_sell(*_a):
                bal[0] -= 100.0
                return [{"orderID": 8801}]

            def fake_cancel(oid, *_a):
                active_orders[:] = [o for o in active_orders if int(o["orderID"]) != int(oid)]
                return True

            def fake_ipc_mkt(payload):
                if payload.get("cmd") == "c2_buy_tritanium":
                    bal[0] += 254.375
                return {"ok": True}

            ipc_mkt = _FakeIPC(handler=fake_ipc_mkt)
            mkt = types.SimpleNamespace(
                PlaceMultiSellOrder=fake_place_sell,
                GetCharOrders=lambda: list(active_orders),
                ModifyCharOrder=lambda *_a: {"ok": True},
                CancelCharOrder=fake_cancel,
                CharGetTransactions=lambda: [{"typeID": 19658, "quantity": 5}],
                GetOldPriceHistory=lambda tid: (called.append(("GetOldPriceHistory", tid)) or old_hist_rows),
                GetNewPriceHistory=lambda tid: (called.append(("GetNewPriceHistory", tid)) or new_hist_rows),
            )
            sm = _SimpleSM(
                {
                    "marketProxy": mkt,
                    "account": types.SimpleNamespace(GetCashBalance=lambda *_a: bal[0]),
                }
            )
            self._install_env(sess, sm)
            with mock.patch.object(drv, "_try_slash", return_value=[700001, {"itemID": 700001}]), \
                 mock.patch.object(drv, "_advance_clock", lambda *_a, **_kw: None):
                return drv._journey_market_trade({"sm": sm, "ipc": ipc_mkt})

        # Positive: GetOldPriceHistory returns [] (same-day UTC), GetNewPriceHistory returns today's trade row.
        passed, metrics = run_market(new_hist_rows=[{"price": 55.0, "volume": 5}], old_hist_rows=[])
        self.assertTrue(passed)
        self.assertEqual(metrics["history_rows"], 1)
        self.assertIn(("GetNewPriceHistory", 19658), called)
        self.assertNotIn(("GetOldPriceHistory", 19658), called)

        # Negative: empty GetNewPriceHistory fails closed even if GetOldPriceHistory had stale rows.
        passed_empty, metrics_empty = run_market(new_hist_rows=[], old_hist_rows=[{"price": 50.0}])
        self.assertFalse(passed_empty)
        self.assertEqual(metrics_empty["history_rows"], 0)

    def test_bug6_exploration_picks_free_hislot_and_loads_probes_into_same_slot(self):
        """Regression: starter Rifter occupies HiSlot0 (27); fit launcher in 28 and load probes into 28."""
        sess = _FakeSession(ship_id=100001, station_id=60003760)
        ipc = _FakeIPC()
        fitted_modules = {27: 100099}  # Starter 200mm AutoCannon II in HiSlot0
        loaded_probes = {}
        add_calls = []

        def fake_add(item_id, src_loc, flag=None):
            add_calls.append((item_id, src_loc, flag))
            if item_id == 5003:  # Core Scanner Probe I (charge)
                if fitted_modules.get(flag) != 5002:
                    raise RuntimeError("NoLauncherInSlot: flag=%r" % (flag,))
                loaded_probes[flag] = item_id
                return {"ok": True}
            if flag in fitted_modules:
                raise RuntimeError("SlotAlreadyOccupied: flag=%r" % (flag,))
            fitted_modules[flag] = item_id
            return {"ok": True}

        inv_bound = types.SimpleNamespace(Add=fake_add)
        inv_svc = types.SimpleNamespace(
            MachoBindObject=lambda loc_id, call=None: (
                (inv_bound, [{"itemID": 100099, "typeID": 2873, "flagID": 27}])
                if (loc_id == 100001 and call)
                else (inv_bound, None)
            )
        )
        dogma_bound = types.SimpleNamespace(
            SetModuleOnline=lambda *_a: {"ok": True},
            Activate=lambda *_a: {"probeIDs": [901, 902]},
        )
        bp_exp = _FakeBallpark(100001, ship_pos=(0.0, 0.0, 0.0))
        bp_exp.add_entity(88001234, (1500.0, 0.0, 0.0), category_id=2, group_id=538, type_id=21740)
        hacked_targets = []
        sm = _SimpleSM(
            {
                "invbroker": inv_svc,
                "dogmaIM": types.SimpleNamespace(MachoBindObject=lambda *_a: (dogma_bound, None)),
                "scanSvc": types.SimpleNamespace(ConeScan=lambda *_a: [{"id": 1}]),
                "scanMgr": types.SimpleNamespace(RequestScans=lambda *_a: [{"id": "DAT-30000142"}]),
                "hackingMgr": types.SimpleNamespace(
                    StartNewGameInstance=lambda cid: (hacked_targets.append(cid) or {"ok": True}),
                    ClickedOnTile=lambda *_a: {"ok": True},
                ),
            },
            local_map={"michelle": types.SimpleNamespace(_Michelle__bp=bp_exp)},
        )
        self._install_env(sess, sm)

        def fake_slash(_sm, cmd, **_kw):
            if "/createitem 22175" in cmd:
                return {"itemID": 5001}
            if "/createitem 17938" in cmd:
                return {"itemID": 5002}
            if "/createitem 30013" in cmd:
                return {"itemID": 5003}
            return {"ok": True}

        with mock.patch.object(drv, "_try_slash", side_effect=fake_slash), \
             mock.patch.object(drv, "_undock_ship", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_get_beyonce", lambda *_a, **_kw: types.SimpleNamespace()), \
             mock.patch.object(drv, "_warp_full", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_dock_station", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_advance_clock", lambda *_a, **_kw: None):
            passed, metrics = drv._journey_exploration({"sm": sm, "ipc": ipc, "primary_ship_id": 100001})

        self.assertTrue(passed)
        self.assertEqual(metrics["probes_launched"], 2)
        self.assertEqual(hacked_targets, [88001234])
        self.assertEqual(add_calls, [(5001, 60003760, 19), (5002, 60003760, 28), (5003, 60003760, 28)])
        self.assertEqual(loaded_probes, {28: 5003})

    def test_bug7_wormholes_filaments_passes_explicit_cargo_flag_5(self):
        """Regression: inv_ship_fil.Add must pass explicit flag=5 (Cargo) or ActivateRandomJumpFilament fails."""
        sess = _FakeSession(ship_id=100001, station_id=60003760, sys_id=30000142)
        ipc = _FakeIPC()
        cargo_flags = {}

        def fake_add(item_id, _src, flag=None):
            if flag != 5:
                raise RuntimeError("FilamentNotInCargo: expected flag=5 got %r" % (flag,))
            cargo_flags[item_id] = flag
            return {"ok": True}

        inv_bound = types.SimpleNamespace(Add=fake_add)
        aby_svc = types.SimpleNamespace(
            AbyssalEntranceDeployment=lambda aby_id: {"traceBallID": 8801},
            AbyssalEntranceGateActivation=lambda tid: (
                setattr(sess, "solarsystemid2", 32000001) or {"pocketID": 1, "solarSystemID": 32000001, "npcBallIDs": []}
            ),
            ClientIsReady=lambda: {"ok": True},
            AbyssalGateActivation=lambda gid: {"npcBallIDs": []},
            AbyssalEndGateActivation=lambda gid: setattr(sess, "solarsystemid2", 30000142) or {"ok": True},
        )
        fil_svc = types.SimpleNamespace(
            ActivateRandomJumpFilament=lambda fid: (
                self.assertEqual(cargo_flags.get(fid), 5),
                {"solarSystemID": 30002813},
            )[1]
        )
        beyonce_obj = types.SimpleNamespace(
            CmdSetSpeedFraction=lambda *_a: None,
            CmdFollowBall=lambda *_a: None,
        )
        sm = _SimpleSM(
            remote_map={
                "invbroker": types.SimpleNamespace(MachoBindObject=lambda *_a: (inv_bound, None)),
                "fleetMgr": types.SimpleNamespace(CreateFleet=lambda: 77001),
                "fleetObjectHandler": types.SimpleNamespace(MachoBindObject=lambda *_a: (types.SimpleNamespace(), None)),
                "abyssalMgr": aby_svc,
                "randomJumpMgr": fil_svc,
            },
            local_map={"fleet": types.SimpleNamespace(fleet=None)},
        )
        self._install_env(sess, sm)

        def fake_slash(_sm, cmd, **_kw):
            if "/createitem 53977" in cmd:
                return {"itemID": 6001}
            if "/createitem 56131" in cmd:
                return {"itemID": 6002}
            return {"ok": True}

        with mock.patch.object(drv, "_try_slash", side_effect=fake_slash), \
             mock.patch.object(drv, "_undock_ship", lambda *_a, **_kw: setattr(sess, "stationid", None)), \
             mock.patch.object(drv, "_dock_station", lambda *_a, **_kw: setattr(sess, "stationid", 60003760)), \
             mock.patch.object(drv, "_get_beyonce", lambda *_a, **_kw: beyonce_obj), \
             mock.patch.object(drv, "_warp_full", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_advance_clock", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_clear_session_timer", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_wait_session_attr", lambda *_a, **_kw: True), \
             mock.patch.object(drv, "_sync_quasar_gateway", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_wait_view_settled", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_leave_active_fleet", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_ensure_docked_jita", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_ensure_home_ship", lambda *_a, **_kw: None):
            passed, _ = drv._journey_wormholes_filaments({
                "sm": sm,
                "ipc": ipc,
                "cfg": {},
                "char_id": 90000001,
                "primary_ship_id": 100001,
            })

        self.assertTrue(passed)
        self.assertEqual(cargo_flags, {6001: 5, 6002: 5})

    def test_bug8_planetary_grants_remote_sensing_before_get_planet_resource_info(self):
        """Regression: Remote Sensing (13279) must be granted before planetMgr.GetPlanetResourceInfo."""
        sess = _FakeSession()
        ipc = _FakeIPC()
        skills = {}

        def fake_slash(_sm, cmd, **_kw):
            parts = cmd.split()
            if parts[0] == "/giveskill":
                skills[int(parts[1])] = int(parts[2])
            return {"ok": True}

        def fake_get_resource_info(planet_id):
            if skills.get(13279, 0) < 1:
                raise RuntimeError("PISkillRequiredToSurveyPlanetResources: Remote Sensing")
            return {"planetID": planet_id, "resources": [2268]}

        planet_mgr = types.SimpleNamespace(
            UserUpdateNetwork=lambda *_a: {"ok": True},
            GetPlanetResourceInfo=fake_get_resource_info,
        )
        sm = _SimpleSM({
            "planetMgr": planet_mgr,
            "invbroker": types.SimpleNamespace(
                MachoBindObject=lambda *_a: (
                    types.SimpleNamespace(Add=lambda *_x, **_kw: None),
                    [{"itemID": 8001, "typeID": 20185, "singleton": 1, "flagID": 4},
                     {"itemID": 8002, "typeID": 2524, "quantity": 1, "flagID": 4}],
                )
            ),
            "ship": types.SimpleNamespace(AssembleShip=lambda *_a: None),
        })
        self._install_env(sess, sm)

        with mock.patch.object(drv, "_try_slash", side_effect=fake_slash), \
             mock.patch.object(drv, "_board_station_ship", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_undock_ship", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_dock_station", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_ensure_docked_jita", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_advance_clock", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_ensure_home_ship", lambda *_a, **_kw: None):
            passed, _ = drv._journey_planetary({"sm": sm, "ipc": ipc, "primary_ship_id": 100001})

        self.assertTrue(passed)
        self.assertEqual(skills.get(13279), 5)

    def test_bug9_cosmetics_store_activates_license_without_gm_give_skin(self):
        """Regression: Wave F1/F2 locked shipCosmeticsMgr.GiveSkin to GM; driver activates license 34748 instead."""
        sess = _FakeSession(ship_id=100001, station_id=60003760)
        ipc = _FakeIPC()
        hangar_types = set()
        licensed_skins = []
        applied = []

        def fake_slash(_sm, cmd, **_kw):
            if cmd == "/createitem 34748 1":
                hangar_types.add(34748)
            return {"ok": True}

        def forbid_give_skin(*_a):
            raise AssertionError("GM-only shipCosmeticsMgr.GiveSkin must NOT be called")

        def activate_license(lic_tid):
            self.assertEqual(lic_tid, 34748)
            self.assertIn(34748, hangar_types)
            hangar_types.remove(34748)
            licensed_skins.append(170)
            return _KeyVal(skinID=170, licensed=True)

        def apply_skin(ship_id, skin_id):
            self.assertIn(skin_id, licensed_skins)
            applied.append((ship_id, skin_id))
            return {"ok": True}

        sm = _SimpleSM({
            "FastCheckoutService": types.SimpleNamespace(
                GetOffersForUser=lambda: {"offers": [{"offerId": 10, "price": 0.0}]},
                BuyOffer=lambda *_a: {"status": "COMPLETED", "newPlexBalance": 50500},
            ),
            "storeManager": types.SimpleNamespace(
                get_offers=lambda: [{"offerID": 20, "price": 100, "products": [{"typeID": 34}]}],
                can_purchase_offer=lambda *_a: True,
                buy_offer=lambda *_a: {"deliveredItemID": 99001, "plexRemaining": 50400},
            ),
            "invbroker": types.SimpleNamespace(
                MachoBindObject=lambda *_a: (None, [{"itemID": 100001, "typeID": 587, "flagID": 4, "singleton": 1}])
            ),
            "shipCosmeticsMgr": types.SimpleNamespace(
                GiveSkin=forbid_give_skin,
                ActivateSkinLicense=activate_license,
                ApplySkinToShip=apply_skin,
                GetLicencedSkins=lambda: list(licensed_skins),
            ),
        })
        self._install_env(sess, sm)

        with mock.patch.object(drv, "_try_slash", side_effect=fake_slash):
            passed, metrics = drv._journey_cosmetics_store({"sm": sm, "ipc": ipc, "primary_ship_id": 100001})

        self.assertTrue(passed)
        self.assertEqual(applied, [(100001, 170)])
        self.assertEqual(metrics["skins_count"], 1)


class DriverTriagedContractFixesTests(_BaseDriverTest):
    def test_triage10_contracts_unpacks_v24_list_and_fails_on_empty_list(self):
        """#10 contracts: V24 CreateContract returns [cid] and escrows whole stacks; driver mints 5-unit stacks."""
        sess = _FakeSession()
        c1_bal = [1000000.0]
        c1_stacks = {}  # itemID -> qty (models real server whole-stack escrow)
        escrowed_by_cid = {}
        slash_cmds = []
        next_iid = [10]

        def fake_slash(_sm, cmd, **_kw):
            slash_cmds.append(cmd)
            parts = cmd.split()
            if parts[0] == "/createitem" and int(parts[1]) == 34:
                next_iid[0] += 1
                c1_stacks[next_iid[0]] = int(parts[2])
                return {"itemID": next_iid[0]}
            return {"ok": True}

        def fake_c2_contracts(payload):
            if payload.get("cmd") == "c2_process_contracts":
                ex_qty = escrowed_by_cid.get(payload["c_ex"], 0)
                cour_qty = escrowed_by_cid.get(payload["c_cour"], 0)
                c1_bal[0] += 25000.0
                next_iid[0] += 1
                c1_stacks[next_iid[0]] = cour_qty
                return {
                    "ok": True,
                    "c2_bal_before": 500000.0,
                    "c2_bal_after": 475000.0,
                    "c2_trit_before": 0,
                    "c2_trit_after": ex_qty,
                }
            return {"ok": True}

        ipc = _FakeIPC(handler=fake_c2_contracts)
        created = iter([[701], [702], [703]])

        def fake_create_contract(ctype, *args):
            # Real server parse_item_ids takes ONLY itemID and escrows the entire stack.
            items_arg = args[-1]
            cid_list = next(created)
            total_escrowed = 0
            for item_id, _ignored_qty in items_arg:
                total_escrowed += c1_stacks.pop(int(item_id), 0)
            escrowed_by_cid[cid_list[0]] = total_escrowed
            if ctype == 1:
                c1_bal[0] -= 10000.0
            elif ctype == 2:
                c1_bal[0] -= 110000.0
            elif ctype == 3:
                c1_bal[0] -= 25000.0
            return cid_list

        contract_svc = types.SimpleNamespace(
            CreateContract=fake_create_contract,
            GetItemsInStation=lambda *_a: [],
        )
        inv_svc = types.SimpleNamespace(
            MachoBindObject=lambda *_a: (
                None,
                [{"itemID": iid, "typeID": 34, "quantity": qty} for iid, qty in c1_stacks.items()],
            )
        )
        acct_svc = types.SimpleNamespace(GetCashBalance=lambda *_a: c1_bal[0])
        sm = _SimpleSM({"contractProxy": contract_svc, "invbroker": inv_svc, "account": acct_svc})
        self._install_env(sess, sm)

        with mock.patch.object(drv, "_try_slash", side_effect=fake_slash):
            passed, metrics = drv._journey_contracts({"sm": sm, "ipc": ipc, "char_id": 90000001, "char2_id": 90000002})

        self.assertTrue(passed, msg="metrics=%r" % (metrics,))
        self.assertEqual(slash_cmds, ["/createitem 34 5", "/createitem 34 5", "/createitem 34 5"])
        self.assertEqual(metrics["exchange_contract_id"], 701)
        self.assertEqual(metrics["auction_contract_id"], 702)
        self.assertEqual(metrics["courier_contract_id"], 703)
        self.assertEqual(metrics["items_escrowed"], 15)
        self.assertEqual(metrics["c1_courier_returned_qty"], 5)
        self.assertEqual(metrics["c2_trit_delta"], 5)
        self.assertTrue(metrics["c2_conservation_ok"])
        self.assertEqual(ipc.requests[0]["c_ex"], 701)
        self.assertEqual(ipc.requests[0]["c_auc"], 702)
        self.assertEqual(ipc.requests[0]["c_cour"], 703)

        # Negative: empty list [] raises RuntimeError instead of sending 0 to Client 2.
        contract_empty = types.SimpleNamespace(CreateContract=lambda *_a: [])
        sm_bad = _SimpleSM({"contractProxy": contract_empty, "invbroker": inv_svc, "account": acct_svc})
        with mock.patch.object(drv, "_try_slash", side_effect=[{"itemID": 11}, {"itemID": 12}, {"itemID": 13}]):
            with self.assertRaises(RuntimeError) as ctx_err:
                drv._journey_contracts({"sm": sm_bad, "ipc": _FakeIPC(), "char_id": 90000001, "char2_id": 90000002})
        self.assertIn("missing contractID", str(ctx_err.exception))

    def test_triage11_local_chat_consumes_v24_bare_string_channel_id_and_none_password(self):
        """#11 local_chat: CreatePlayerOwnedChannel returns bare wire string ID and takes password=None."""
        sess = _FakeSession()
        ipc = _FakeIPC()
        create_args = []
        added = []

        def fake_create(*args):
            create_args.append(args)
            return "player_squadchannel"

        xmpp = types.SimpleNamespace(
            ResyncSystemChannelAccess=lambda sys_id: ["local_%d" % sys_id],
            CreatePlayerOwnedChannel=fake_create,
            AddCharacterToChannel=lambda cid, char_id, role: added.append((cid, char_id, role)),
        )
        sm = _SimpleSM({"XmppChatMgr": xmpp})
        self._install_env(sess, sm)

        passed, metrics = drv._journey_local_chat({"sm": sm, "ipc": ipc, "char2_id": 90000002})
        self.assertTrue(passed)
        self.assertEqual(create_args, [("SquadChannel", None, "Tactical Channel")])
        self.assertEqual(added, [("player_squadchannel", 90000002, 1)])
        self.assertEqual(metrics["channel_id"], "player_squadchannel")
        self.assertEqual(ipc.requests[0]["channel_id"], "player_squadchannel")

        # Negative: empty string or dict without channelID raises RuntimeError (never falls back to "1").
        for bad_rep in ("", {}, _KeyVal()):
            xmpp_bad = types.SimpleNamespace(
                ResyncSystemChannelAccess=lambda _s: [],
                CreatePlayerOwnedChannel=lambda *_a: bad_rep,
                AddCharacterToChannel=lambda *_a: None,
            )
            with self.assertRaises(RuntimeError):
                drv._journey_local_chat({"sm": _SimpleSM({"XmppChatMgr": xmpp_bad}), "ipc": _FakeIPC(), "char2_id": 90000002})

    def test_triage12_multiplayer_presence_uses_bound_trade_session_list_and_methods(self):
        """#12 multiplayer_presence: V24 InitiateTrade returns bound tradeSession proxy with List()."""
        sess = _FakeSession()
        ipc = _FakeIPC(
            handler=lambda p: {"ok": True, "saw_ship": True, "updates": 2}
            if p.get("cmd") == "c2_check_ball_and_dock"
            else {"ok": True}
        )
        bound_ops = []

        class _BoundTradeSession(object):
            def List(self):
                bound_ops.append("List")
                return _KeyVal(tradeContainerID=88123)

            def AddItem(self, item_id):
                bound_ops.append(("AddItem", item_id))

            def OfferMoney(self, amt):
                bound_ops.append(("OfferMoney", amt))

            def MakeOffer(self):
                bound_ops.append("MakeOffer")

        def forbid_unbound(*_a):
            raise AssertionError("Unbound trademgr method must not be called when bound tradeSession is returned")

        beyonce_bound = types.SimpleNamespace(
            CmdSetSpeedFraction=lambda *_a: None,
            CmdStop=lambda *_a: None,
        )
        sm = _SimpleSM({
            "beyonce": types.SimpleNamespace(MachoBindObject=lambda *_a: (beyonce_bound, None)),
            "trademgr": types.SimpleNamespace(
                InitiateTrade=lambda *_a: _BoundTradeSession(),
                AddItem=forbid_unbound,
                OfferMoney=forbid_unbound,
                MakeOffer=forbid_unbound,
            ),
            "invbroker": types.SimpleNamespace(
                MachoBindObject=lambda *_a: (None, [{"itemID": 4401, "typeID": 34, "quantity": 10}])
            ),
        })
        self._install_env(sess, sm)

        with mock.patch.object(drv, "_try_slash", return_value={"itemID": 4401}), \
             mock.patch.object(drv, "_undock_ship", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_dock_station", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_advance_clock", lambda *_a, **_kw: None):
            passed, metrics = drv._journey_multiplayer_presence({
                "sm": sm,
                "ipc": ipc,
                "char_id": 90000001,
                "char2_id": 90000002,
                "primary_ship_id": 100001,
            })

        self.assertTrue(passed)
        self.assertTrue(metrics["trade_ok"])
        self.assertEqual(bound_ops, ["List", ("AddItem", 4401), ("OfferMoney", 5000.0), "MakeOffer"])
        trade_reqs = [r for r in ipc.requests if r.get("cmd") == "c2_complete_trade"]
        self.assertEqual(len(trade_reqs), 1)
        self.assertEqual(trade_reqs[0]["trade_id"], 88123)

        # Fallback path: dict reply without .List() still extracts tradeContainerID cleanly.
        unbound_ops = []
        ipc2 = _FakeIPC(
            handler=lambda p: {"ok": True, "saw_ship": True, "updates": 1}
            if p.get("cmd") == "c2_check_ball_and_dock"
            else {"ok": True}
        )
        sm2 = _SimpleSM({
            "beyonce": types.SimpleNamespace(MachoBindObject=lambda *_a: (beyonce_bound, None)),
            "trademgr": types.SimpleNamespace(
                InitiateTrade=lambda *_a: {"tradeContainerID": 77002},
                AddItem=lambda tid, iid: unbound_ops.append(("AddItem", tid, iid)),
                OfferMoney=lambda tid, amt: unbound_ops.append(("OfferMoney", tid, amt)),
                MakeOffer=lambda tid: unbound_ops.append(("MakeOffer", tid)),
            ),
            "invbroker": types.SimpleNamespace(
                MachoBindObject=lambda *_a: (None, [{"itemID": 4401, "typeID": 34, "quantity": 10}])
            ),
        })
        self._install_env(sess, sm2)
        with mock.patch.object(drv, "_try_slash", return_value={"itemID": 4401}), \
             mock.patch.object(drv, "_undock_ship", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_dock_station", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_advance_clock", lambda *_a, **_kw: None):
            passed2, _ = drv._journey_multiplayer_presence({
                "sm": sm2,
                "ipc": ipc2,
                "char_id": 90000001,
                "char2_id": 90000002,
                "primary_ship_id": 100001,
            })
        self.assertTrue(passed2)
        self.assertEqual(unbound_ops, [("AddItem", 77002, 4401), ("OfferMoney", 77002, 5000.0), ("MakeOffer", 77002)])
        trade_reqs2 = [r for r in ipc2.requests if r.get("cmd") == "c2_complete_trade"]
        self.assertEqual(trade_reqs2[0]["trade_id"], 77002)

    def test_triage13_fleet_clears_client2_session_timer_before_c2_accept_fleet(self):
        """#13 fleet: driver must clear Client 2's login session-change timer before c2_accept_fleet."""
        sess = _FakeSession()
        c2_timer_cleared = [False]
        events = []

        def fake_clear_timer(_sm, ipc=None, target_char_id=0, raise_on_error=True):
            events.append(("clear_timer", target_char_id))
            if target_char_id == 90000002:
                c2_timer_cleared[0] = True

        def ipc_handler(payload):
            events.append(("ipc", payload.get("cmd")))
            if payload.get("cmd") == "c2_accept_fleet" and not c2_timer_cleared[0]:
                raise RuntimeError("SessionChangeTimerActive on Client 2")
            return {"ok": True}

        ipc = _FakeIPC(handler=ipc_handler)
        fl_handler = types.SimpleNamespace(
            Init=lambda *_a: None,
            SetMotdEx=lambda *_a: None,
            GetMotd=lambda: "Fleet Operations",
            LeaveFleet=lambda: None,
        )
        fleet_local = types.SimpleNamespace(
            fleet=None,
            GetMyShipTypeID=lambda: 587,
            InitFleet=lambda: None,
        )
        sm = _SimpleSM(
            remote_map={
                "fleetMgr": types.SimpleNamespace(
                    CreateFleet=lambda: setattr(sess, "fleetid", 55001) or 55001,
                    Invite=lambda *_a: events.append(("Invite", _a[0])),
                    SendBroadcast=lambda *_a: None,
                ),
                "fleetObjectHandler": types.SimpleNamespace(MachoBindObject=lambda *_a: (fl_handler, None)),
            },
            local_map={"fleet": fleet_local},
        )
        self._install_env(sess, sm)

        with mock.patch.object(drv, "_clear_session_timer", side_effect=fake_clear_timer), \
             mock.patch.object(drv, "_undock_ship", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_advance_clock", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_dock_station", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_ensure_docked_jita", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_leave_active_fleet", lambda *_a, **_kw: None):
            passed, metrics = drv._journey_fleet({"sm": sm, "ipc": ipc, "char2_id": 90000002})

        self.assertTrue(passed)
        self.assertEqual(metrics["fleet_id"], 55001)
        idx_inv = events.index(("Invite", 90000002))
        idx_clr = events.index(("clear_timer", 90000002))
        idx_acc = events.index(("ipc", "c2_accept_fleet"))
        self.assertLess(idx_inv, idx_clr)
        self.assertLess(idx_clr, idx_acc)

    def test_triage14_missions_reads_lowercase_solarsystem_id_and_skips_non_requestable_types(self):
        """#14 missions: V24 agentMgr.GetAgents uses lowercase solarsystemID; skip agentTypeID 6/7/11."""
        sess = _FakeSession(station_id=60003760, sys_id=30000142)
        ipc = _FakeIPC()
        docked_stations = []
        bound_agents = []

        agents_rows = [
            # Non-Jita agent first (previously selected by fallback when camelCase solarSystemID missed!)
            _KeyVal(agentID=3008416, level=1, agentTypeID=2, solarsystemID=30000145, stationID=60003754),
            # Jita Research (4), Storyline (6), Event (7), FW (9), and Aura (11) must all be skipped
            _KeyVal(agentID=3010000, level=1, agentTypeID=4, solarsystemID=30000142, stationID=60003760),
            _KeyVal(agentID=3010001, level=1, agentTypeID=6, solarsystemID=30000142, stationID=60003760),
            _KeyVal(agentID=3010003, level=1, agentTypeID=7, solarsystemID=30000142, stationID=60003760),
            _KeyVal(agentID=3010004, level=1, agentTypeID=9, solarsystemID=30000142, stationID=60003760),
            _KeyVal(agentID=3010002, level=1, agentTypeID=11, solarsystemID=30000142, stationID=60003760),
            # Valid Jita L1 Heraldry agent at 60015169
            _KeyVal(agentID=3020034, level=1, agentTypeID=13, solarsystemID=30000142, stationID=60015169),
        ]

        def fake_do_action(action_id):
            if sess.stationid != 60015169:
                raise RuntimeError("AgentNotCoLocated: docked at %r, expected 60015169" % (sess.stationid,))
            return {"action": action_id, "missionID": 1}

        def fake_bind_agent(ag_id, _call):
            bound_agents.append(ag_id)
            return types.SimpleNamespace(DoAction=fake_do_action), None

        sm = _SimpleSM({
            "agentMgr": types.SimpleNamespace(
                GetAgents=lambda: agents_rows,
                MachoBindObject=fake_bind_agent,
            ),
            "LPStoreMgr": types.SimpleNamespace(
                GetAvailableOffersFromCorp=lambda *_a: [{"offerID": 1}],
            ),
        })
        self._install_env(sess, sm)

        def fake_dock(_sm, station_id, **_kw):
            docked_stations.append(station_id)
            sess.stationid = station_id

        with mock.patch.object(drv, "_undock_ship", lambda *_a, **_kw: setattr(sess, "stationid", None)), \
             mock.patch.object(drv, "_get_beyonce", lambda *_a, **_kw: types.SimpleNamespace()), \
             mock.patch.object(drv, "_warp_full", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_dock_station", side_effect=fake_dock), \
             mock.patch.object(drv, "_ensure_home_ship", lambda *_a, **_kw: None):
            passed, metrics = drv._journey_missions({"sm": sm, "ipc": ipc, "primary_ship_id": 100001})

        self.assertTrue(passed)
        self.assertEqual(bound_agents, [3020034])
        self.assertEqual(metrics["agent_id"], 3020034)
        self.assertEqual(docked_stations, [60015169, 60003760])

    def test_triage14_missions_fallback_skips_non_requestable_agent_types(self):
        """P2-1: fallback selection when no Jita L1 agent matches still skips agentTypeID in (4, 6, 7, 9, 11)."""
        sess = _FakeSession(station_id=60003760, sys_id=30000142)
        ipc = _FakeIPC()
        bound_agents = []
        fallback_rows = [
            _KeyVal(agentID=3011001, level=2, agentTypeID=4, solarsystemID=30000142, stationID=60003760),
            _KeyVal(agentID=3011002, level=2, agentTypeID=9, solarsystemID=30000142, stationID=60003760),
            _KeyVal(agentID=3011003, level=2, agentTypeID=2, solarsystemID=30000142, stationID=60003760),
        ]
        sm = _SimpleSM({
            "agentMgr": types.SimpleNamespace(
                GetAgents=lambda: fallback_rows,
                MachoBindObject=lambda ag_id, _c: (
                    bound_agents.append(ag_id) or types.SimpleNamespace(DoAction=lambda a: {"action": a}),
                    None,
                ),
            ),
            "LPStoreMgr": types.SimpleNamespace(GetAvailableOffersFromCorp=lambda *_a: [{"offerID": 1}]),
        })
        self._install_env(sess, sm)
        with mock.patch.object(drv, "_ensure_home_ship", lambda *_a, **_kw: None):
            passed, metrics = drv._journey_missions({"sm": sm, "ipc": ipc, "primary_ship_id": 100001})
        self.assertTrue(passed)
        self.assertEqual(bound_agents, [3011003])
        self.assertEqual(metrics["agent_id"], 3011003)


if __name__ == "__main__":
    unittest.main()
