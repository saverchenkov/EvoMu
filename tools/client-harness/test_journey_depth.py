# -*- coding: utf-8 -*-
"""Comprehensive unit tests for Step 3 deepened journeys, live-benchmark fixes,
real eve-server restart orchestration, and Python 2.7 / 3.9 syntax safety."""

import ast
import base64
import builtins
import hashlib
import http.server
import importlib.machinery
import importlib.util
import json
import os
import shutil
import sys
import tempfile
import threading
import types
import unittest
import urllib.parse
import uuid
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
if HERE not in sys.path:
    sys.path.insert(0, HERE)

import evomu_inclient_driver as drv  # noqa: E402
import evomu_inclient_helpers as hlp  # noqa: E402


def _load_run_journeys():
    path = os.path.join(HERE, "run_journeys")
    loader = importlib.machinery.SourceFileLoader("run_journeys_depth_mod", path)
    spec = importlib.util.spec_from_loader("run_journeys_depth_mod", loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


class _FakeSession(object):
    def __init__(self, char_id=90000001, ship_id=100001, station_id=60003760, sys_id=30000142):
        self.userid = 1
        self.charid = char_id
        self.shipid = ship_id
        self.stationid = station_id
        self.structureid = None
        self.solarsystemid = None if station_id else sys_id
        self.solarsystemid2 = sys_id
        self.corpid = 1000167
        self.allianceid = None
        self.fleetid = None
        self.warfactionid = None
        self.mutating = 0
        self.changing = None
        self.nextSessionChange = None


class _SimpleSM(object):
    def __init__(self, remote_map=None, local_map=None):
        self._remote = dict(remote_map or {})
        self.services = dict(local_map or {})

    def IsServiceRunning(self, _name):
        return True

    def RemoteSvc(self, name):
        if name not in self._remote:
            raise KeyError("Unmocked RemoteSvc(%r)" % (name,))
        return self._remote[name]

    def GetService(self, name):
        return self.services.get(name, types.SimpleNamespace())


class _FakeIPC(object):
    def __init__(self, handler=None):
        self.requests = []
        self.notifications = []
        self._handler = handler

    def request(self, payload):
        self.requests.append(dict(payload))
        if self._handler is not None:
            return self._handler(payload)
        return {"ok": True}

    def notify(self, payload):
        self.notifications.append(dict(payload))
        return {"ok": True}

    def close(self):
        return None


class _FakeBallpark(object):
    def __init__(self, ship_id, ship_pos=(0.0, 0.0, 0.0)):
        self.ship_id = int(ship_id)
        self.balls = {}
        self._items = {}
        self.balls[self.ship_id] = types.SimpleNamespace(
            x=float(ship_pos[0]), y=float(ship_pos[1]), z=float(ship_pos[2]), radius=40.0, mode=0
        )
        self._items[self.ship_id] = types.SimpleNamespace(
            itemID=self.ship_id, categoryID=6, groupID=25, typeID=587
        )

    def add_entity(self, bid, pos, category_id=0, group_id=0, type_id=0, radius=100.0):
        bid_i = int(bid)
        self.balls[bid_i] = types.SimpleNamespace(
            x=float(pos[0]), y=float(pos[1]), z=float(pos[2]), radius=float(radius), mode=0
        )
        self._items[bid_i] = types.SimpleNamespace(
            itemID=bid_i, categoryID=category_id, groupID=group_id, typeID=type_id
        )

    def remove_entity(self, bid):
        self.balls.pop(int(bid), None)
        self._items.pop(int(bid), None)

    def move_ship(self, pos):
        b = self.balls[self.ship_id]
        b.x, b.y, b.z = float(pos[0]), float(pos[1]), float(pos[2])

    def GetBall(self, bid):
        return self.balls.get(int(bid))

    def GetInvItem(self, bid):
        return self._items.get(int(bid))

    def GetSurfaceDist(self, a_id, b_id):
        ba = self.balls.get(int(a_id))
        bb = self.balls.get(int(b_id))
        if ba is None or bb is None:
            return None
        d = ((ba.x - bb.x) ** 2 + (ba.y - bb.y) ** 2 + (ba.z - bb.z) ** 2) ** 0.5
        return max(0.0, d - ba.radius - bb.radius)


class _BaseDepthTest(unittest.TestCase):
    def setUp(self):
        self._patches = []

    def tearDown(self):
        for p in reversed(self._patches):
            p.stop()

    def _install_env(self, sess, sm):
        for target in (
            mock.patch.object(drv.__builtin__, "session", sess, create=True),
            mock.patch.object(drv.__builtin__, "sm", sm, create=True),
            mock.patch.object(hlp.__builtin__, "session", sess, create=True),
            mock.patch.object(hlp.__builtin__, "sm", sm, create=True),
            mock.patch.object(drv, "_sleep_ms", lambda *_a, **_kw: None),
            mock.patch.object(hlp, "_sleep_ms", lambda *_a, **_kw: None),
            mock.patch.object(hlp, "_sleep_sim_ms", lambda *_a, **_kw: None),
        ):
            target.start()
            self._patches.append(target)


class MiningAndDowntimeDepthTests(_BaseDepthTest):
    def test_mining_loop_fails_loudly_on_zero_ore_and_never_calls_createitem_1228_cheat(self):
        sess = _FakeSession(ship_id=100001, station_id=60003760, sys_id=30000142)
        ipc = _FakeIPC()
        venture_id, miner_id = 300100, 300101
        bp = _FakeBallpark(venture_id, ship_pos=(0.0, 0.0, 0.0))
        bp.add_entity(750001, (2000.0, 0.0, 0.0), category_id=25, group_id=462, type_id=1228)
        michelle = types.SimpleNamespace(_Michelle__bp=bp)
        slash_cmds = []

        hangar = [
            {"itemID": venture_id, "typeID": 32880, "quantity": 1, "singleton": 0},
            {"itemID": miner_id, "typeID": 483, "quantity": 1},
        ]
        ship_hold = []  # Mining laser yields 0 ore!

        def fake_inv_bind(loc_id, call=None):
            bound = types.SimpleNamespace(Add=lambda *_a, **_kw: {"ok": True})
            if not call:
                return bound, None
            return bound, (list(hangar) if int(loc_id) == 60003760 else list(ship_hold))

        sm = _SimpleSM(
            {
                "invbroker": types.SimpleNamespace(MachoBindObject=fake_inv_bind),
                "dogmaIM": types.SimpleNamespace(
                    AddTarget=lambda *_a: True,
                    MachoBindObject=lambda *_a: (
                        types.SimpleNamespace(
                            SetModuleOnline=lambda *_x: True,
                            Activate=lambda *_x: {"ok": True},
                            Deactivate=lambda *_x: True,
                        ),
                        None,
                    ),
                ),
                "reprocessingSvc": types.SimpleNamespace(
                    MachoBindObject=lambda *_a: (
                        types.SimpleNamespace(GetQuotes=lambda *_x: {}, Reprocess=lambda *_x: {}),
                        None,
                    )
                ),
            },
            local_map={"michelle": michelle},
        )
        self._install_env(sess, sm)

        def fake_slash(_sm, cmd, **_kw):
            slash_cmds.append(cmd)
            return {"ok": True}

        with mock.patch.object(drv, "_try_slash", side_effect=fake_slash), \
             mock.patch.object(drv, "_board_station_ship", lambda _sm, sid, **_kw: setattr(sess, "shipid", sid)), \
             mock.patch.object(drv, "_undock_ship", lambda *_a, **_kw: setattr(sess, "stationid", None)), \
             mock.patch.object(drv, "_dock_station", lambda *_a, **_kw: setattr(sess, "stationid", 60003760)), \
             mock.patch.object(drv, "_get_beyonce", lambda *_a, **_kw: types.SimpleNamespace()), \
             mock.patch.object(drv, "_warp_full", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_advance_clock", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_ensure_docked_jita", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_ensure_home_ship", lambda *_a, **_kw: None):
            with self.assertRaises(RuntimeError) as err:
                drv._journey_mining_loop({"sm": sm, "ipc": ipc, "primary_ship_id": 100001, "cfg": {}})

        self.assertIn("yielded 0 ore", str(err.exception))
        self.assertFalse(any("/createitem 1228" in c for c in slash_cmds))

    def test_mining_loop_fails_when_reprocessing_produces_zero_mineral_delta(self):
        sess = _FakeSession(ship_id=100001, station_id=60003760, sys_id=30000142)
        ipc = _FakeIPC()
        venture_id, miner_id = 300200, 300201
        bp = _FakeBallpark(venture_id, ship_pos=(0.0, 0.0, 0.0))
        bp.add_entity(750002, (2000.0, 0.0, 0.0), category_id=25, group_id=462, type_id=1228)
        michelle = types.SimpleNamespace(_Michelle__bp=bp)

        hangar = [
            {"itemID": venture_id, "typeID": 32880, "quantity": 1, "singleton": 0},
            {"itemID": miner_id, "typeID": 483, "quantity": 1},
        ]
        ship_hold = [{"itemID": 300299, "typeID": 1228, "quantity": 200, "flagID": 134}]

        def fake_add(iid, _src, flag=None):
            for idx, it in enumerate(ship_hold):
                if it["itemID"] == iid:
                    hangar.append(ship_hold.pop(idx))
                    break
            return True

        def fake_inv_bind(loc_id, call=None):
            bound = types.SimpleNamespace(Add=fake_add)
            if not call:
                return bound, None
            return bound, (list(hangar) if int(loc_id) == 60003760 else list(ship_hold))

        sm = _SimpleSM(
            {
                "invbroker": types.SimpleNamespace(MachoBindObject=fake_inv_bind),
                "dogmaIM": types.SimpleNamespace(
                    AddTarget=lambda *_a: True,
                    MachoBindObject=lambda *_a: (
                        types.SimpleNamespace(
                            SetModuleOnline=lambda *_x: True,
                            Activate=lambda *_x: {"ok": True},
                            Deactivate=lambda *_x: True,
                        ),
                        None,
                    ),
                ),
                "reprocessingSvc": types.SimpleNamespace(
                    MachoBindObject=lambda *_a: (
                        types.SimpleNamespace(
                            GetQuotes=lambda *_x: {"ok": True},
                            Reprocess=lambda *_x: {"ok": True},  # No minerals minted!
                        ),
                        None,
                    )
                ),
            },
            local_map={"michelle": michelle},
        )
        self._install_env(sess, sm)
        with mock.patch.object(drv, "_try_slash", return_value={"ok": True}), \
             mock.patch.object(drv, "_board_station_ship", lambda _sm, sid, **_kw: setattr(sess, "shipid", sid)), \
             mock.patch.object(drv, "_undock_ship", lambda *_a, **_kw: setattr(sess, "stationid", None)), \
             mock.patch.object(drv, "_dock_station", lambda *_a, **_kw: setattr(sess, "stationid", 60003760)), \
             mock.patch.object(drv, "_get_beyonce", lambda *_a, **_kw: types.SimpleNamespace()), \
             mock.patch.object(drv, "_warp_full", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_advance_clock", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_ensure_docked_jita", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_ensure_home_ship", lambda *_a, **_kw: None):
            passed, metrics = drv._journey_mining_loop({"sm": sm, "ipc": ipc, "primary_ship_id": 100001, "cfg": {}})

        self.assertFalse(passed)
        self.assertEqual(metrics["mined_ore_qty"], 200)
        self.assertEqual(metrics["minerals_delta"], 0)

    def test_downtime_persistence_real_server_restart_preserves_db_and_changes_pid(self):
        rj = _load_run_journeys()
        tmp = tempfile.mkdtemp(prefix="evomu_dt_restart_")
        self.addCleanup(lambda: shutil.rmtree(tmp, ignore_errors=True))
        db_path = os.path.join(tmp, "harness_world.sqlite")
        cfg_path = os.path.join(tmp, "evomu_harness.toml")
        srv_log = os.path.join(tmp, "server.log")
        with open(db_path, "wb") as df:
            df.write(b"SQLite format 3\x00test-state")
        with open(cfg_path, "w", encoding="utf-8") as cf:
            cf.write('world_db_path = "%s"\n' % db_path)
        with open(srv_log, "w", encoding="utf-8") as sf:
            sf.write("[harness] initial server\n")

        events = []

        class _FakeProc(object):
            def __init__(self, pid, exit_rc=0):
                self.pid = pid
                self._rc = None
                self._exit_rc = exit_rc
                self.terminated = False

            def poll(self):
                return self._rc

            def terminate(self):
                self.terminated = True
                events.append(("terminate", self.pid))
                self._rc = self._exit_rc

            def wait(self, timeout=None):
                if self._rc is None:
                    self._rc = self._exit_rc
                return self._rc

            def kill(self):
                self._rc = -9

        old_proc = _FakeProc(pid=41001, exit_rc=0)
        new_proc = _FakeProc(pid=41002, exit_rc=0)
        spawned_envs = []

        def fake_popen(cmd, cwd=None, env=None, stdout=None, stderr=None):
            spawned_envs.append((list(cmd), dict(env or {})))
            return new_proc

        fake_ipc = types.SimpleNamespace(
            _gm_slash_cmd=lambda c: (events.append(("gm_slash", c)) or {"ok": True}),
            reset_connections=lambda: events.append(("reset_connections",)),
        )

        respawned, meta = rj.restart_eve_server(
            server_proc=old_proc,
            srv_bin="/fake/eve-server",
            cfg_path=cfg_path,
            db_path=db_path,
            sde_path="/fake/sde.sqlite",
            qdesc_path="/fake/qdesc.sqlite",
            xmpp_port=5222,
            server_log_path=srv_log,
            host="127.0.0.1",
            bridge_port=26001,
            macho_port=26000,
            ipc=fake_ipc,
            run_downtime_slash=True,
            popen_fn=fake_popen,
            wait_tcp_fn=lambda *_a, **_kw: True,
        )
        if new_proc in rj._SPAWNED:
            rj._SPAWNED.remove(new_proc)

        self.assertIs(respawned, new_proc)
        self.assertTrue(meta["restarted"])
        self.assertEqual(meta["old_server_pid"], 41001)
        self.assertEqual(meta["new_server_pid"], 41002)
        self.assertEqual(meta["stop_returncode"], 0)
        self.assertEqual(meta["db_path"], db_path)
        self.assertTrue(os.path.exists(db_path))
        with open(db_path, "rb") as df:
            self.assertEqual(df.read(), b"SQLite format 3\x00test-state")
        self.assertEqual(spawned_envs[0][1]["EVOMU_CONFIG_PATH"], cfg_path)
        self.assertEqual(
            events,
            [("gm_slash", "/downtime"), ("reset_connections",), ("terminate", 41001)],
        )

        # Negative: non-zero SIGTERM exit code fails closed.
        bad_proc = _FakeProc(pid=42001, exit_rc=1)
        with self.assertRaises(RuntimeError) as err_rc:
            rj.restart_eve_server(
                server_proc=bad_proc,
                srv_bin="/fake/eve-server",
                cfg_path=cfg_path,
                db_path=db_path,
                sde_path="/fake/sde.sqlite",
                qdesc_path="/fake/qdesc.sqlite",
                xmpp_port=5222,
                server_log_path=srv_log,
                host="127.0.0.1",
                bridge_port=26001,
                macho_port=26000,
                ipc=None,
                run_downtime_slash=False,
                popen_fn=fake_popen,
                wait_tcp_fn=lambda *_a, **_kw: True,
            )
        self.assertIn("did not exit cleanly", str(err_rc.exception))

        # Negative: unmanaged external server fails closed in IpcCoordinator.
        ipc_ext = rj.IpcCoordinator(
            "127.0.0.1",
            26001,
            os.path.join(tmp, "c2.log"),
            {},
            server_log_path=srv_log,
            out_dir=tmp,
            can_restart_server=False,
        )
        try:
            reply = ipc_ext._handle_cmd({"cmd": "downtime_phase1_ready", "checkpoint": {}})
            self.assertFalse(reply["ok"])
            self.assertIn("unmanaged external", reply["error"])
        finally:
            ipc_ext.close()

    def test_downtime_persistence_two_phase_verification_and_lost_state_detection(self):
        sess = _FakeSession(char_id=90000001, ship_id=100001, station_id=60003760, sys_id=30000142)
        world = {
            "balance": 1000000.0,
            "hangar": [{"itemID": 100001, "typeID": 587, "quantity": 1, "singleton": 1}],
            "queue": [],
            "skills": {3300: {"skillLevel": 5}},
            "orders": [],
            "next_id": 5000,
        }

        def fake_slash(_sm, cmd, **_kw):
            parts = cmd.split()
            if parts[0] == "/giveisk":
                world["balance"] += float(parts[1])
                return {"ok": True}
            if parts[0] == "/createitem":
                world["next_id"] += 1
                iid = world["next_id"]
                world["hangar"].append({"itemID": iid, "typeID": int(parts[1]), "quantity": int(parts[2])})
                return {"itemID": iid}
            return {"ok": True}

        def fake_place_buy(_st, tid, price, qty, *_a):
            world["next_id"] += 1
            oid = world["next_id"]
            world["orders"].append({"orderID": oid, "typeID": tid, "price": price, "quantity": qty, "bid": True})
            return {"orderID": oid}

        def fake_cancel(oid, *_a):
            world["orders"] = [o for o in world["orders"] if o["orderID"] != oid]
            return True

        bound_skill = types.SimpleNamespace(
            SaveSkillQueue=lambda q: world["queue"].__setitem__(
                slice(None),
                [
                    types.SimpleNamespace(
                        trainingTypeID=int(entry[0]),
                        trainingToLevel=int(entry[1]),
                        queuePosition=idx,
                    )
                    for idx, entry in enumerate(q)
                ],
            ) or True,
            GetSkillQueue=lambda: list(world["queue"]),
        )
        sm = _SimpleSM(
            {
                "account": types.SimpleNamespace(GetCashBalance=lambda *_a: world["balance"]),
                "invbroker": types.SimpleNamespace(MachoBindObject=lambda *_a: (None, list(world["hangar"]))),
                "skillMgr2": types.SimpleNamespace(
                    PurchaseSkills=lambda *_a: [3301],
                    MachoBindObject=lambda *_a: (bound_skill, None),
                    GetSkills=lambda: dict(world["skills"]),
                ),
                "marketProxy": types.SimpleNamespace(
                    PlaceBuyOrder=fake_place_buy,
                    GetCharOrders=lambda: list(world["orders"]),
                    CancelCharOrder=fake_cancel,
                ),
            }
        )
        self._install_env(sess, sm)

        captured_cp = {}

        def fake_ipc_phase1(payload):
            if payload.get("cmd") == "downtime_phase1_ready":
                captured_cp.update(payload["checkpoint"])
                return {"ok": True, "defer_phase2": True}
            return {"ok": True}

        ipc = _FakeIPC(handler=fake_ipc_phase1)
        ctx = {
            "sm": sm,
            "ipc": ipc,
            "cfg": {},
            "char_id": 90000001,
            "primary_ship_id": 100001,
            "remaining_journeys_after_current": ["gm_tools"],
            "current_journey_rpcs": [{"service": "marketProxy", "method": "PlaceBuyOrder"}],
        }
        with mock.patch.object(drv, "_try_slash", side_effect=fake_slash), \
             mock.patch.object(drv, "_ensure_docked_jita", lambda *_a, **_kw: None):
            p1_passed, p1_metrics = drv._journey_downtime_persistence(ctx)

        self.assertFalse(p1_passed)
        self.assertTrue(ctx["downtime_restart_deferred"])
        self.assertTrue(p1_metrics["awaiting_server_restart"])
        self.assertGreater(captured_cp["isk_delta"], 0.0)

        # Phase 2 positive: all 5 deltas survived + distinct PID
        cp_ok = dict(captured_cp)
        cp_ok.update({"restarted": True, "old_server_pid": 9001, "new_server_pid": 9002, "db_path": "/tmp/w.sqlite"})
        p2_passed, p2_metrics = drv._journey_downtime_persistence(
            {"sm": sm, "ipc": ipc, "cfg": {"downtime_verify_checkpoint": cp_ok}, "char_id": 90000001}
        )
        self.assertTrue(p2_passed, msg="Phase 2 metrics=%r" % (p2_metrics,))
        self.assertTrue(p2_metrics["pid_changed"])
        self.assertTrue(p2_metrics["balance_survived"])
        self.assertTrue(p2_metrics["item_survived"])
        self.assertTrue(p2_metrics["skill_queue_survived"])
        self.assertTrue(p2_metrics["market_order_survived"])
        self.assertTrue(p2_metrics["location_survived"])

        # Phase 2 negative checks: each lost state / unchanged PID fails closed!
        # Re-add the cancelled order first for isolated negative mutation tests.
        world["orders"].append({"orderID": captured_cp["order_id"], "typeID": 34, "bid": True})

        cp_same_pid = dict(cp_ok)
        cp_same_pid["new_server_pid"] = cp_same_pid["old_server_pid"]
        passed_pid, _ = drv._journey_downtime_persistence(
            {"sm": sm, "ipc": ipc, "cfg": {"downtime_verify_checkpoint": cp_same_pid}, "char_id": 90000001}
        )
        self.assertFalse(passed_pid)

        world["orders"].append({"orderID": captured_cp["order_id"], "typeID": 34, "bid": True})
        saved_bal = world["balance"]
        world["balance"] = 1000000.0  # Lost ISK delta
        passed_bal, m_bal = drv._journey_downtime_persistence(
            {"sm": sm, "ipc": ipc, "cfg": {"downtime_verify_checkpoint": cp_ok}, "char_id": 90000001}
        )
        self.assertFalse(passed_bal)
        self.assertFalse(m_bal["balance_survived"])
        world["balance"] = saved_bal

        world["orders"].append({"orderID": captured_cp["order_id"], "typeID": 34, "bid": True})
        saved_hangar = list(world["hangar"])
        world["hangar"] = [{"itemID": 100001, "typeID": 587, "quantity": 1}]  # Lost item
        passed_it, m_it = drv._journey_downtime_persistence(
            {"sm": sm, "ipc": ipc, "cfg": {"downtime_verify_checkpoint": cp_ok}, "char_id": 90000001}
        )
        self.assertFalse(passed_it)
        self.assertFalse(m_it["item_survived"])
        world["hangar"] = saved_hangar

        world["orders"] = []  # Lost market order
        passed_ord, m_ord = drv._journey_downtime_persistence(
            {"sm": sm, "ipc": ipc, "cfg": {"downtime_verify_checkpoint": cp_ok}, "char_id": 90000001}
        )
        self.assertFalse(passed_ord)
        self.assertFalse(m_ord["market_order_survived"])

    def test_downtime_persistence_parallel_workers_isolate_db_path_per_shard(self):
        rj = _load_run_journeys()
        tmp = tempfile.mkdtemp(prefix="evomu_dt_par_")
        self.addCleanup(lambda: shutil.rmtree(tmp, ignore_errors=True))
        jlist = [{"id": jid, "title": jid} for jid in ("launch_login", "station_ui", "downtime_persistence", "gm_tools")]
        specs = rj.build_worker_plan(out_dir=tmp, journey_list=jlist, workers=3, host="127.0.0.1")
        dt_workers = [s for s in specs if "downtime_persistence" in s["journey_ids"]]
        self.assertEqual(len(dt_workers), 1)
        db_paths = [s["db_path"] for s in specs]
        self.assertEqual(len(db_paths), len(set(db_paths)))

    def test_execute_all_journeys_two_phase_downtime_handoff_preserves_prior_and_remaining_journeys(self):
        tmp = tempfile.mkdtemp(prefix="evomu_dt_exec_")
        self.addCleanup(lambda: shutil.rmtree(tmp, ignore_errors=True))
        sess = _FakeSession(char_id=90000001, ship_id=100001, station_id=60003760, sys_id=30000142)
        sm = _SimpleSM({})
        self._install_env(sess, sm)
        reset_events = []
        phase1_calls = []

        def fake_launch(_ctx):
            return True, {"ok": True}

        def fake_dt(ctx):
            cp = (ctx.get("cfg") or {}).get("downtime_verify_checkpoint")
            if cp:
                return True, {"phase": 2, "old_server_pid": cp["old_server_pid"], "new_server_pid": cp["new_server_pid"]}
            ctx["downtime_restart_deferred"] = True
            phase1_calls.append(list(ctx.get("remaining_journeys_after_current") or []))
            return False, {"phase": 1, "awaiting_server_restart": True}

        def fake_gm(_ctx):
            return True, {"gm_ran": True}

        handlers = [
            ("launch_login", fake_launch),
            ("downtime_persistence", fake_dt),
            ("gm_tools", fake_gm),
        ]
        pgw = types.SimpleNamespace(is_available=lambda: True)
        with mock.patch.object(drv, "_JOURNEY_HANDLERS", handlers), \
             mock.patch.object(drv, "_wait_for_session", return_value=90000001), \
             mock.patch.object(drv, "_sync_quasar_gateway", return_value=pgw), \
             mock.patch.object(drv, "_snapshot_ship_fitted_item_ids", return_value=[]), \
             mock.patch.object(drv, "_reset_baseline_state", side_effect=lambda *_a, **_kw: reset_events.append("reset")):
            out_p1 = drv._execute_all_journeys(
                {
                    "out_dir": tmp,
                    "user": "demo",
                    "password": "pw",
                    "char_id": 90000001,
                    "only_journeys": ["launch_login", "downtime_persistence", "gm_tools"],
                    "silent": True,
                },
                _FakeIPC(),
            )
            self.assertIn("launch_login", out_p1)
            self.assertTrue(out_p1["launch_login"]["passed"])
            self.assertFalse(out_p1["downtime_persistence"]["passed"])
            self.assertNotIn("gm_tools", out_p1)
            self.assertEqual(phase1_calls, [["gm_tools"]])
            # 2 resets for launch_login (pre+post) + 1 pre-reset for downtime Phase 1 (NO post-reset!)
            self.assertEqual(len(reset_events), 3)

            reset_events.clear()
            out_p2 = drv._execute_all_journeys(
                {
                    "out_dir": tmp,
                    "user": "demo",
                    "password": "pw",
                    "char_id": 90000001,
                    "only_journeys": ["downtime_persistence", "gm_tools"],
                    "downtime_verify_checkpoint": {"restarted": True, "old_server_pid": 11, "new_server_pid": 22},
                    "downtime_phase1_rpcs": [{"service": "marketProxy", "method": "PlaceBuyOrder"}],
                    "silent": True,
                },
                _FakeIPC(),
            )
            # Phase 2 skipped pre-reset before downtime_persistence (only post-reset + pre/post for gm_tools = 3)
            self.assertEqual(len(reset_events), 3)
            self.assertTrue(out_p2["launch_login"]["passed"])
            self.assertTrue(out_p2["downtime_persistence"]["passed"])
            self.assertTrue(out_p2["gm_tools"]["passed"])
            self.assertEqual(len(out_p2["downtime_persistence"]["rpcs_sent"]), 1)


class Tier1HollowJourneysDepthTests(_BaseDepthTest):
    def test_launch_login_fails_when_public_gateway_unavailable(self):
        sess = _FakeSession()
        sm = _SimpleSM(
            {
                "charUnboundMgr": types.SimpleNamespace(
                    GetCharactersToSelect=lambda: [{"characterID": 90000001}]
                ),
                "machoNet": types.SimpleNamespace(GetTime=lambda: 133000000000000000),
            }
        )
        self._install_env(sess, sm)
        pgw_down = types.SimpleNamespace(is_available=lambda: False)
        with mock.patch.object(drv, "_sync_quasar_gateway", return_value=pgw_down):
            passed_down, m_down = drv._journey_launch_login(
                {"sm": sm, "user": "demo", "char_id": 90000001, "primary_ship_id": 100001}
            )
        self.assertFalse(passed_down)
        self.assertFalse(m_down["public_gateway_available"])

        pgw_up = types.SimpleNamespace(is_available=lambda: True)
        with mock.patch.object(drv, "_sync_quasar_gateway", return_value=pgw_up):
            passed_up, m_up = drv._journey_launch_login(
                {"sm": sm, "user": "demo", "char_id": 90000001, "primary_ship_id": 100001}
            )
        self.assertTrue(passed_up)
        self.assertTrue(m_up["public_gateway_available"])

    def test_station_ui_verifies_all_13_getters_and_fails_if_any_single_getter_is_empty(self):
        sess = _FakeSession()
        base_responses = {
            "hangar_items": [{"itemID": 100001, "typeID": 587}],
            "ship_dogma": {49: 5.0, 263: 450.0},
            "market_groups": [1, 2],
            "facilities": [{"facilityID": 60003760}],
            "public_info": {"characterID": 90000001, "characterName": "Demo Pilot"},
            "skills": {3300: {"skillLevel": 5}},
            "wallet_balance": 1000000.0,
            "journal_details": ([], []),
            "corp_info": {"corporationName": "State War Academy"},
            "mail_labels": {1: "Inbox"},
            "notifications": [],
            "calendar_events": [],
            "nes_offers": [{"offerID": 1}],
        }

        def run_with_override(key=None, bad_val=None):
            data = dict(base_responses)
            if key is not None:
                data[key] = bad_val
            sm = _SimpleSM(
                {
                    "invbroker": types.SimpleNamespace(MachoBindObject=lambda *_a: (None, data["hangar_items"])),
                    "dogmaIM": types.SimpleNamespace(MachoBindObject=lambda *_a: (None, data["ship_dogma"])),
                    "marketProxy": types.SimpleNamespace(GetMarketGroups=lambda: data["market_groups"]),
                    "facilityManager": types.SimpleNamespace(GetFacilities=lambda: data["facilities"]),
                    "charMgr": types.SimpleNamespace(GetPublicInfo3=lambda *_a: data["public_info"]),
                    "skillMgr2": types.SimpleNamespace(GetSkills=lambda: data["skills"]),
                    "account": types.SimpleNamespace(GetCashBalance=lambda *_a: data["wallet_balance"]),
                    "agentMgr": types.SimpleNamespace(GetMyJournalDetails=lambda: data["journal_details"]),
                    "corpRegistry": types.SimpleNamespace(GetCorporation=lambda *_a: data["corp_info"]),
                    "mailMgr": types.SimpleNamespace(GetLabels=lambda: data["mail_labels"]),
                    "notificationMgr": types.SimpleNamespace(GetUnprocessed=lambda: data["notifications"]),
                    "calendarMgr": types.SimpleNamespace(GetEventList=lambda *_a: data["calendar_events"]),
                    "storeManager": types.SimpleNamespace(get_offers=lambda: data["nes_offers"]),
                }
            )
            self._install_env(sess, sm)
            with mock.patch.object(drv, "_ensure_docked_jita", lambda *_a, **_kw: None), \
                 mock.patch.object(drv, "_assert_ui_rendered", lambda *_a, **_kw: None):
                return drv._journey_station_ui(
                    {"sm": sm, "ipc": _FakeIPC(), "char_id": 90000001, "primary_ship_id": 100001, "baseline_corp_id": 1000167}
                )

        passed_all, m_all = run_with_override()
        self.assertTrue(passed_all)
        self.assertEqual(m_all["getters_passed"], 13)
        self.assertEqual(m_all["getters_total"], 13)

        bad_cases = [
            ("hangar_items", []),
            ("ship_dogma", {}),
            ("market_groups", []),
            ("facilities", []),
            ("public_info", None),
            ("skills", {}),
            ("wallet_balance", None),
            ("journal_details", None),
            ("corp_info", {}),
            ("mail_labels", {}),
            ("notifications", None),
            ("calendar_events", None),
            ("nes_offers", []),
        ]
        for key, bad_val in bad_cases:
            passed_bad, m_bad = run_with_override(key, bad_val)
            self.assertFalse(passed_bad, msg="station_ui must fail when %s=%r" % (key, bad_val))
            self.assertFalse(m_bad["getter_checks"][key])

    def test_fit_ship_verifies_dogma_delta_and_unfit_restoration(self):
        sess = _FakeSession()

        def run_fit(change_dogma=True, restore_on_unfit=True):
            items = {
                9099: {"itemID": 9099, "typeID": 587, "quantity": 1, "singleton": 0, "locationID": 60003760, "flagID": 4},
            }
            online = set()
            add_calls = []
            next_id = [8000]

            def fitted_on_ship():
                return {
                    iid: rec["flagID"]
                    for iid, rec in items.items()
                    if rec["locationID"] == 100001 and 11 <= rec["flagID"] <= 34
                }

            def current_attrs():
                if not change_dogma:
                    return {49: 0.0, 15: 0.0, 263: 450.0}
                fitted = fitted_on_ship()
                active_mods = len(online) if restore_on_unfit else max(len(online), len(fitted))
                cpu = 61.0 if (online or (not restore_on_unfit and fitted)) else 0.0
                pg = 30.0 if (online or (not restore_on_unfit and fitted)) else 0.0
                sh = 1350.0 if (online or (not restore_on_unfit and fitted)) else 450.0
                if not restore_on_unfit and active_mods == 0:
                    return {49: 61.0, 15: 30.0, 263: 1350.0}
                return {49: cpu, 15: pg, 263: sh}

            def fake_slash(_sm, cmd, **_kw):
                parts = cmd.split()
                if parts[0] == "/createitem":
                    next_id[0] += 1
                    iid = next_id[0]
                    items[iid] = {
                        "itemID": iid,
                        "typeID": int(parts[1]),
                        "quantity": int(parts[2]),
                        "locationID": 60003760,
                        "flagID": 4,
                    }
                    return {"itemID": iid}
                return {"ok": True}

            def inv_bind(loc_id, call=None):
                bid_val = int(loc_id)

                def _list():
                    return [dict(rec) for rec in items.values() if rec["locationID"] == bid_val]

                def _add(iid, a1_src_loc=None, flag=4):
                    iid_i = int(iid)
                    rec = items[iid_i]
                    old_loc = rec["locationID"]
                    old_flag = rec["flagID"]
                    add_calls.append((bid_val, iid_i, a1_src_loc, flag, old_loc, old_flag))
                    # Mirror resolve_inv_target_location (inventory_bound.rs:2175-2206):
                    # Ship bound (bound_is_item) moves onto ship; station bound checks
                    # a1_opt == src_loc_opt && a1_opt != bid_val, else falls back to a1_opt!
                    if bid_val == 100001:
                        target_loc = 100001
                    elif a1_src_loc is not None and int(a1_src_loc) == old_loc and int(a1_src_loc) != bid_val:
                        target_loc = bid_val
                    elif a1_src_loc is not None:
                        target_loc = int(a1_src_loc)
                    else:
                        target_loc = bid_val
                    if target_loc == 60003760 and not restore_on_unfit:
                        return True
                    new_flag = int(flag) if flag is not None else 4
                    rec["locationID"] = target_loc
                    rec["flagID"] = new_flag
                    # Mirror relocate_fitted_slot_charges_in_snap (inventory_fitting.rs:2047-2065):
                    # Unfitting a module from a ship slot auto-relocates loaded charges to target_loc/new_flag.
                    if rec["typeID"] != 178 and old_loc == 100001 and 11 <= old_flag <= 34 and (old_loc != target_loc or old_flag != new_flag):
                        for other in items.values():
                            if other["typeID"] == 178 and other["locationID"] == old_loc and other["flagID"] == old_flag:
                                other["locationID"] = target_loc
                                other["flagID"] = new_flag
                    return True

                bound = types.SimpleNamespace(Add=_add, List=_list)
                if call and call[0] == "List":
                    return bound, _list()
                return bound, None

            def dogma_bind(_sid, call=None):
                if call and call[0] == "GetShipAttributes":
                    return None, current_attrs()
                return (
                    types.SimpleNamespace(
                        SetModuleOnline=lambda _s, mid: online.add(mid) or True,
                        TakeModuleOffline=lambda _s, mid: online.discard(mid) or True,
                    ),
                    None,
                )

            sm = _SimpleSM(
                {
                    "marketProxy": types.SimpleNamespace(PlaceBuyOrder=lambda *_a: {"orderID": 1}),
                    "invbroker": types.SimpleNamespace(MachoBindObject=inv_bind),
                    "dogmaIM": types.SimpleNamespace(MachoBindObject=dogma_bind),
                    "charFittingMgr": types.SimpleNamespace(
                        SaveFitting=lambda *_a: 1,
                        GetFittings=lambda *_a: [{"name": "Rifter Fit"}],
                    ),
                    "ship": types.SimpleNamespace(AssembleShip=lambda *_a: True),
                    "repackagingSvc": types.SimpleNamespace(RepackageItems=lambda *_a: True),
                }
            )
            self._install_env(sess, sm)
            with mock.patch.object(drv, "_try_slash", side_effect=fake_slash):
                res = drv._journey_fit_ship({"sm": sm, "char_id": 90000001, "primary_ship_id": 100001})
            return res, items, add_calls

        (p_ok, m_ok), items_ok, add_calls_ok = run_fit(change_dogma=True, restore_on_unfit=True)
        self.assertTrue(p_ok, msg="metrics=%r" % (m_ok,))
        self.assertTrue(m_ok["dogma_increased"])
        self.assertTrue(m_ok["unfit_restored"])
        # BF-02: ammo_id must end in station hangar (60003760, flag=4), NEVER re-injected onto ship_id (100001, flag=4).
        ammo_rec = items_ok[m_ok["ammo_id"]]
        self.assertEqual((ammo_rec["locationID"], ammo_rec["flagID"]), (60003760, 4))
        for mk in ("hi_mod_id", "med_mod_id", "low_mod_id"):
            mrec = items_ok[m_ok[mk]]
            self.assertEqual((mrec["locationID"], mrec["flagID"]), (60003760, 4))
        self.assertEqual([iid for iid, r in items_ok.items() if r["locationID"] == 100001], [])
        # Charge unload occurred before hi_mod unfit.
        hangar_adds = [c[1] for c in add_calls_ok if c[0] == 60003760]
        self.assertLess(hangar_adds.index(m_ok["ammo_id"]), hangar_adds.index(m_ok["hi_mod_id"]))

        (p_noop, m_noop), _, _ = run_fit(change_dogma=False, restore_on_unfit=True)
        self.assertFalse(p_noop)
        self.assertFalse(m_noop["dogma_increased"])

        (p_stuck, m_stuck), _, _ = run_fit(change_dogma=True, restore_on_unfit=False)
        self.assertFalse(p_stuck)
        self.assertFalse(m_stuck["unfit_restored"])

    def test_pve_combat_fires_turrets_without_despawn_verifies_wreck_loot_and_bounty(self):
        sess = _FakeSession(ship_id=100001, station_id=60003760)
        ipc = _FakeIPC()

        def run_pve(kill_on_fire=True, drop_wreck=True, bounty_mode="delayed_1hz"):
            bp = _FakeBallpark(100001, ship_pos=(0.0, 0.0, 0.0))
            michelle = types.SimpleNamespace(_Michelle__bp=bp)
            slash_log = []
            activated = []
            looted = []
            bal = [1000000.0]
            rat_id = 777001
            wreck_id = 777002
            rat_hp = [2]
            bounty_pending = [0.0]
            bounty_next_flush_unix = [None]
            sim_now = [1000]
            advances_1205 = [0]
            polls_since_advance = [0]
            items = {
                777099: {"itemID": 777099, "typeID": 15331, "quantity": 1, "locationID": wreck_id, "flagID": 0},
            }
            minted_mods = []
            minted_charges = []
            next_id = [6000]

            def fake_slash(_sm, cmd, **_kw):
                slash_log.append(cmd)
                if cmd.startswith("/createitem"):
                    parts = cmd.split()
                    next_id[0] += 1
                    iid = next_id[0]
                    tid = int(parts[1])
                    qty = int(parts[2]) if len(parts) > 2 else 1
                    items[iid] = {"itemID": iid, "typeID": tid, "quantity": qty, "locationID": 60003760, "flagID": 4}
                    if tid == 484:
                        minted_mods.append(iid)
                    elif tid == 178:
                        minted_charges.append(iid)
                    return {"itemID": iid}
                if cmd == "/spawnnpc 16997":
                    bp.add_entity(rat_id, (1500.0, 0.0, 0.0), category_id=11, group_id=615, type_id=16997)
                    return {"npcID": rat_id}
                return {"ok": True}

            def fake_activate(gun_id, eff, tgt):
                activated.append((gun_id, eff, tgt))
                return {"ok": True}

            def fake_advance(_sm, _ipc, secs):
                sim_now[0] += int(secs)
                if secs == 6 and activated and rat_id in bp.balls and kill_on_fire:
                    rat_hp[0] -= 1
                    if rat_hp[0] <= 0:
                        bp.remove_entity(rat_id)
                        if drop_wreck:
                            bp.add_entity(wreck_id, (1500.0, 0.0, 0.0), category_id=2, group_id=186, type_id=26573)
                        if bounty_mode != "never":
                            bounty_pending[0] += 4875.0
                            if bounty_mode == "delayed_1hz":
                                bounty_next_flush_unix[0] = sim_now[0] + 1200
                            elif bounty_mode == "uninit_two_advances":
                                # Mirrors cluster_tick.rs:2515-2532 when next_flush was not yet initialized.
                                bounty_next_flush_unix[0] = None
                if secs >= 1200:
                    # Mirrors time_control.rs:13-75: handle_advance_clock does NOT flush bounties synchronously!
                    advances_1205[0] += 1
                    polls_since_advance[0] = 0

            def fake_get_balance(*_a):
                if advances_1205[0] > 0 and bounty_pending[0] > 0.0:
                    polls_since_advance[0] += 1
                    # Simulate 1 Hz background cluster_tick firing on the 3rd 200ms poll (~600ms).
                    if polls_since_advance[0] >= 3:
                        if bounty_next_flush_unix[0] is None:
                            bounty_next_flush_unix[0] = sim_now[0] + 1200
                        elif sim_now[0] >= bounty_next_flush_unix[0]:
                            bal[0] += bounty_pending[0]
                            bounty_pending[0] = 0.0
                            bounty_next_flush_unix[0] = None
                return bal[0]

            def inv_bind(loc_id, call=None):
                bid_val = int(loc_id)

                def _list():
                    return [dict(rec) for rec in items.values() if rec["locationID"] == bid_val]

                def _add(iid, a1_src_loc=None, flag=4):
                    iid_i = int(iid)
                    rec = items[iid_i]
                    old_loc = rec["locationID"]
                    old_flag = rec["flagID"]
                    if a1_src_loc is not None and int(a1_src_loc) == wreck_id:
                        looted.append(iid_i)
                    # Mirror resolve_inv_target_location (inventory_bound.rs:2175-2206)
                    if bid_val == 100001:
                        target_loc = 100001
                    elif a1_src_loc is not None and int(a1_src_loc) == old_loc and int(a1_src_loc) != bid_val:
                        target_loc = bid_val
                    elif a1_src_loc is not None:
                        target_loc = int(a1_src_loc)
                    else:
                        target_loc = bid_val
                    new_flag = int(flag) if flag is not None else 4
                    rec["locationID"] = target_loc
                    rec["flagID"] = new_flag
                    # Mirror relocate_fitted_slot_charges_in_snap (inventory_fitting.rs:2047-2065)
                    if rec["typeID"] != 178 and old_loc == 100001 and 11 <= old_flag <= 34 and (old_loc != target_loc or old_flag != new_flag):
                        for other in items.values():
                            if other["typeID"] == 178 and other["locationID"] == old_loc and other["flagID"] == old_flag:
                                other["locationID"] = target_loc
                                other["flagID"] = new_flag
                    return True

                bound = types.SimpleNamespace(Add=_add, List=_list)
                if call and call[0] == "List":
                    return bound, _list()
                return bound, None

            sm = _SimpleSM(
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
                    "account": types.SimpleNamespace(GetCashBalance=fake_get_balance),
                },
                local_map={"michelle": michelle},
            )
            self._install_env(sess, sm)
            with mock.patch.object(drv, "_try_slash", side_effect=fake_slash), \
                 mock.patch.object(drv, "_undock_ship", lambda *_a, **_kw: setattr(sess, "stationid", None)), \
                 mock.patch.object(drv, "_dock_station", lambda *_a, **_kw: setattr(sess, "stationid", 60003760)), \
                 mock.patch.object(drv, "_get_beyonce", lambda *_a, **_kw: types.SimpleNamespace(CmdSetSpeedFraction=lambda *_: None, CmdFollowBall=lambda *_: None, CmdStop=lambda *_: None)), \
                 mock.patch.object(drv, "_advance_clock", side_effect=fake_advance):
                res = drv._journey_pve_combat({"sm": sm, "ipc": ipc, "primary_ship_id": 100001})
            return res, slash_log, activated, items, minted_mods, minted_charges, advances_1205[0]

        # 1. BF-03 (delayed 1 Hz cluster_tick flush after multiple 200ms polls) + BF-02 (clean turret/ammo teardown).
        (p_ok, m_ok), slashes_ok, acts_ok, items_ok, mods_ok, charges_ok, adv_1hz = run_pve(True, True, "delayed_1hz")
        self.assertTrue(p_ok, msg="metrics=%r" % (m_ok,))
        self.assertEqual(m_ok["bounty_delta_isk"], 4875.0)
        self.assertEqual(m_ok["looted_items"], 1)
        self.assertEqual(adv_1hz, 1)
        self.assertTrue(any(e[1] == "projectileFired" for e in acts_ok))
        # Normal combat path MUST NOT call /despawn to skip killing the rat!
        self.assertFalse(any(c.startswith("/despawn") for c in slashes_ok))
        # BF-02: every temporary turret and ammo stack must end in hangar (60003760, flag=4), never re-injected onto ship_id.
        for iid in mods_ok + charges_ok:
            self.assertEqual((items_ok[iid]["locationID"], items_ok[iid]["flagID"]), (60003760, 4))

        # 2. BF-03 (uninitialized bounty_tick_next_flush_unix: first 1 Hz tick schedules +1200, second +1205s advance flushes).
        (p_two, m_two), _, _, items_two, mods_two, charges_two, adv_two = run_pve(True, True, "uninit_two_advances")
        self.assertTrue(p_two, msg="two-advance metrics=%r" % (m_two,))
        self.assertEqual(m_two["bounty_delta_isk"], 4875.0)
        self.assertEqual(adv_two, 2)
        for iid in mods_two + charges_two:
            self.assertEqual((items_two[iid]["locationID"], items_two[iid]["flagID"]), (60003760, 4))

        # Negative: missing bounty fails closed
        (p_nobounty, _), _, _, _, _, _, _ = run_pve(True, True, "never")
        self.assertFalse(p_nobounty)

        # Negative: missing wreck fails closed
        (p_nowreck, _), _, _, _, _, _, _ = run_pve(True, False, "delayed_1hz")
        self.assertFalse(p_nowreck)

        # Negative: rat survives -> raises RuntimeError
        with self.assertRaises(RuntimeError):
            run_pve(False, True, "delayed_1hz")

    def test_clones_verifies_jump_implant_persistence_cooldown_and_destroy(self):
        ipc = _FakeIPC()
        slot_by_type = {9899: 1, 9941: 2}

        def run_clones(
            persist_implants=True,
            enforce_cooldown=True,
            actually_destroy=True,
            cooldown_exc_msg="CloneJumpCooldownActive",
            pre_active_implants=None,
        ):
            sess = _FakeSession(ship_id=100001, station_id=60003760)
            # Track per-station ship hangar locations so boarding a ship left in another station raises ShipNotBoardable.
            ship_locations = {100001: 60003760, 100999: 60003760}
            active_implants = dict(pre_active_implants or {})  # slot -> {"itemID", "typeID", "implantness"}
            clones = {}  # jc_id -> {"station_id": int, "implants": dict(slot -> row)}
            time_last_jump = [None]
            next_id = [9100]
            destroyed_implant_ids = []

            item_types = {}

            def fake_slash_track(_sm, cmd, **_kw):
                if cmd.startswith("/createitem"):
                    next_id[0] += 1
                    tid = int(cmd.split()[1])
                    item_types[next_id[0]] = tid
                    return {"itemID": next_id[0], "typeID": tid}
                return {"ok": True}

            def inject_implant(iid):
                tid = item_types[iid]
                slot = slot_by_type[tid]
                if slot in active_implants:
                    raise RuntimeError("ImplantSlotOccupied: slot %d already occupied" % slot)
                active_implants[slot] = {"itemID": iid, "typeID": tid, "implantness": slot}
                return True

            def destroy_implant(iid):
                for slot_k, row in list(active_implants.items()):
                    row_iid = row["itemID"] if isinstance(row, dict) else getattr(row, "itemID", None)
                    row_tid = row["typeID"] if isinstance(row, dict) else getattr(row, "typeID", None)
                    if row_iid == iid or row_tid == iid:
                        active_implants.pop(slot_k, None)
                        destroyed_implant_ids.append(iid)
                        return None
                raise RuntimeError("ImplantNotFound: %r" % (iid,))

            def install_clone():
                next_id[0] += 1
                jcid = next_id[0]
                clones[jcid] = {"station_id": sess.stationid, "implants": {}}
                return {"jumpCloneID": jcid}

            def clone_jump(jcid):
                if sess.shipid != 100999:
                    raise RuntimeError("MustBeInCapsule")
                jc = clones[jcid]
                same_station = jc["station_id"] == sess.stationid
                if not same_station and time_last_jump[0] is not None and enforce_cooldown:
                    raise RuntimeError(cooldown_exc_msg)
                old_station = sess.stationid
                dest_station = jc["station_id"]
                if persist_implants:
                    old_active = dict(active_implants)
                    active_implants.clear()
                    active_implants.update(jc["implants"])
                    jc["implants"] = old_active
                jc["station_id"] = old_station
                sess.stationid = dest_station
                ship_locations[100999] = dest_station
                if not same_station:
                    time_last_jump[0] = 133000000000000000
                return True

            def destroy_clone(jcid):
                if actually_destroy:
                    clones.pop(jcid, None)
                return True

            def get_clone_state():
                return {
                    "clones": [{"jumpCloneID": cid, "locationID": info["station_id"]} for cid, info in clones.items()],
                    "implants": {cid: list(info["implants"].values()) for cid, info in clones.items()},
                    "timeLastJump": time_last_jump[0],
                }

            def fake_ensure_home_ship(_sm, sid, **_kw):
                if ship_locations.get(sid) != sess.stationid:
                    raise RuntimeError(
                        "ShipNotBoardable: ship %d is at %r, character is at %r"
                        % (sid, ship_locations.get(sid), sess.stationid)
                    )
                sess.shipid = sid

            def fake_undock(*_a, **_kw):
                sess.stationid = None

            def fake_dock(_sm, st_id, **_kw):
                sess.stationid = st_id
                ship_locations[sess.shipid] = st_id

            def fake_leave_ship():
                if sess.shipid == 100999:
                    raise RuntimeError("CannotEjectFromCapsule")
                ship_locations[sess.shipid] = sess.stationid
                sess.shipid = 100999
                ship_locations[100999] = sess.stationid
                return True

            sm = _SimpleSM(
                {
                    "dogmaIM": types.SimpleNamespace(
                        InjectImplant=inject_implant,
                        DestroyImplant=destroy_implant,
                    ),
                    "skillMgr2": types.SimpleNamespace(
                        GetImplants=lambda: dict(active_implants)
                    ),
                    "jumpCloneSvc": types.SimpleNamespace(
                        InstallCloneInStation=install_clone,
                        GetCloneState=get_clone_state,
                        CloneJump=clone_jump,
                        DestroyInstalledClone=destroy_clone,
                    ),
                    "ship": types.SimpleNamespace(LeaveShip=fake_leave_ship),
                    "home_station": types.SimpleNamespace(set_home_station=lambda *_a: True),
                }
            )
            self._install_env(sess, sm)
            with mock.patch.object(drv, "_try_slash", side_effect=fake_slash_track), \
                 mock.patch.object(drv, "_ensure_home_ship", side_effect=fake_ensure_home_ship), \
                 mock.patch.object(drv, "_undock_ship", side_effect=fake_undock), \
                 mock.patch.object(drv, "_dock_station", side_effect=fake_dock), \
                 mock.patch.object(drv, "_ensure_docked_jita", lambda *_a, **_kw: fake_dock(None, 60003760)), \
                 mock.patch.object(drv, "_get_beyonce", lambda *_a, **_kw: types.SimpleNamespace()), \
                 mock.patch.object(drv, "_warp_full", lambda *_a, **_kw: None), \
                 mock.patch.object(drv, "_clear_session_timer", lambda *_a, **_kw: True), \
                 mock.patch.object(drv, "_wait_session_attr", lambda *_a, **_kw: True):
                res = drv._journey_clones({"sm": sm, "ipc": ipc, "primary_ship_id": 100001})
            return res, ship_locations, active_implants, destroyed_implant_ids, sess

        (p_ok, m_ok), ship_locs, active_end, _destroyed, sess_end = run_clones(True, True, True)
        self.assertTrue(p_ok, msg="metrics=%r" % (m_ok,))
        self.assertTrue(m_ok["implant_a_persisted"])
        self.assertTrue(m_ok["implant_b_persisted"])
        self.assertTrue(m_ok["cross_station_jumped"])
        self.assertTrue(m_ok["cooldown_enforced"])
        self.assertTrue(m_ok["clone_destroyed"])
        # F-02: primary_ship_id must stay parked at 60003760 (never stranded at 60003757) and be re-boarded.
        self.assertEqual(ship_locs[100001], 60003760)
        self.assertEqual(sess_end.stationid, 60003760)
        self.assertEqual(sess_end.shipid, 100001)
        # F-03: active implants cleaned up at journey end.
        self.assertEqual(active_end, {})

        # F-03: pre-occupied slot 1 and slot 2 implants (even unrelated typeIDs in KeyVal rows) are cleared via DestroyImplant.
        pre_occ = {
            1: types.SimpleNamespace(itemID=77001, typeID=10208, implantness=1),
            2: types.SimpleNamespace(itemID=77002, typeID=10212, implantness=2),
        }
        (p_occ, _m_occ), _, active_end_occ, destroyed_occ, _ = run_clones(pre_active_implants=pre_occ)
        self.assertTrue(p_occ)
        self.assertIn(77001, destroyed_occ)
        self.assertIn(77002, destroyed_occ)
        self.assertEqual(active_end_occ, {})

        # F-04: unrelated exception during cooldown check fails closed (cooldown_enforced=False).
        (p_noncd, m_noncd), _, _, _, _ = run_clones(cooldown_exc_msg="RuntimeError: network timeout")
        self.assertFalse(p_noncd)
        self.assertFalse(m_noncd["cooldown_enforced"])

        self.assertFalse(run_clones(False, True, True)[0][0])
        self.assertFalse(run_clones(True, False, True)[0][0])
        self.assertFalse(run_clones(True, True, False)[0][0])

    def test_esi_external_exercises_public_openapi_401_pkce_oauth_and_authenticated_routes(self):
        sess = _FakeSession()
        self._install_env(sess, _SimpleSM())
        config = {"enforce_401": True, "openapi_valid": True, "skills_status": 200}
        seen_paths = []
        valid_token = "evomu_test_jwt_token_xyz"
        pkce_codes = {}

        class _MockEsiHandler(http.server.BaseHTTPRequestHandler):
            def log_message(self, _fmt, *_args):
                return

            def _send_json(self, code, obj, extra_headers=None):
                body = json.dumps(obj).encode("utf-8")
                self.send_response(code)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                for k, v in (extra_headers or {}).items():
                    self.send_header(k, v)
                self.end_headers()
                self.wfile.write(body)

            def do_POST(self):
                ln = int(self.headers.get("Content-Length", "0") or "0")
                raw = self.rfile.read(ln).decode("utf-8")
                form = {k: v[0] for k, v in urllib.parse.parse_qs(raw).items()}
                seen_paths.append(("POST", self.path))
                if self.path == "/v2/oauth/authorize":
                    code = "authcode_12345"
                    pkce_codes[code] = form.get("code_challenge", "")
                    # Real eve-server returns 302 Location redirect with ?code=...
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
                seen_paths.append(("GET", self.path, bool(auth)))
                if self.path == "/latest/status":
                    self._send_json(200, {"players": 2, "server_version": "24.02"})
                elif self.path == "/openapi.json":
                    self._send_json(
                        200,
                        {"openapi": "3.0.3", "paths": {"/latest/status": {}}}
                        if config["openapi_valid"]
                        else {"empty": True},
                    )
                elif self.path == "/latest/characters/90000001":
                    self._send_json(200, {"name": "Demo Pilot", "corporation_id": 1000167})
                elif self.path == "/latest/corporations/1000167":
                    self._send_json(200, {"name": "State War Academy", "ticker": "SWA"})
                elif self.path == "/latest/universe/systems/30000142":
                    self._send_json(200, {"system_id": 30000142, "name": "Jita"})
                elif self.path == "/latest/universe/types/587":
                    self._send_json(200, {"type_id": 587, "name": "Rifter"})
                elif self.path == "/latest/markets/10000002/orders?order_type=all":
                    self._send_json(200, [{"order_id": 1, "type_id": 34}])
                elif self.path.startswith("/latest/markets/10000002/orders"):
                    self._send_json(400, {"error": "Missing required query parameter 'order_type'"})
                elif self.path.startswith("/latest/characters/90000001/"):
                    if auth != "Bearer %s" % valid_token:
                        if config["enforce_401"]:
                            self._send_json(401, {"error": "unauthorized"})
                            return
                    if self.path.endswith("/wallet"):
                        self._send_json(200, 1000000000.0)
                    elif self.path.endswith("/skills"):
                        self._send_json(config["skills_status"], {"skills": [{"skill_id": 3300}], "total_sp": 50000})
                    elif self.path.endswith("/assets"):
                        self._send_json(200, [{"item_id": 100001, "type_id": 587}])
                    elif self.path.endswith("/fittings"):
                        self._send_json(200, [])
                    elif self.path.endswith("/orders"):
                        self._send_json(200, [])
                    else:
                        self._send_json(404, {"error": "unknown"})
                else:
                    self._send_json(404, {"error": "not found"})

        srv = http.server.HTTPServer(("127.0.0.1", 0), _MockEsiHandler)
        port = srv.server_address[1]
        t = threading.Thread(target=srv.serve_forever, daemon=True)
        t.start()
        self.addCleanup(lambda: (srv.shutdown(), srv.server_close()))

        ctx = {
            "esi_port": port,
            "char_id": 90000001,
            "baseline_corp_id": 1000167,
            "user": "demo",
            "password": "demo-secret",
        }
        p_ok, m_ok = drv._journey_esi_external(ctx)
        self.assertTrue(p_ok, msg="metrics=%r" % (m_ok,))
        self.assertEqual(m_ok["endpoints_passed"], 13)
        self.assertTrue(m_ok["authenticated_token_minted"])

        # Negative: missing 401 enforcement fails closed
        config["enforce_401"] = False
        p_no401, m_no401 = drv._journey_esi_external(ctx)
        self.assertFalse(p_no401)
        self.assertFalse(m_no401["endpoint_checks"]["wallet_unauth_401"])
        config["enforce_401"] = True

        # Negative: invalid OpenAPI schema fails closed
        config["openapi_valid"] = False
        p_nooa, m_nooa = drv._journey_esi_external(ctx)
        self.assertFalse(p_nooa)
        self.assertFalse(m_nooa["endpoint_checks"]["openapi"])
        config["openapi_valid"] = True

        # Negative: failing authenticated endpoint fails closed
        config["skills_status"] = 500
        p_badsk, m_badsk = drv._journey_esi_external(ctx)
        self.assertFalse(p_badsk)
        self.assertFalse(m_badsk["endpoint_checks"]["skills"])

    def test_sovereignty_fw_verifies_enlistment_sov_rpcs_and_resignation_transition(self):
        def run_fw(clear_on_resign=True, ihub_ok=True):
            sess = _FakeSession()

            def join_fw(fid):
                sess.warfactionid = int(fid)
                return True

            def leave_fw():
                if clear_on_resign:
                    sess.warfactionid = None
                return True

            sm = _SimpleSM(
                {
                    "fwCharacterEnlistmentMgr": types.SimpleNamespace(
                        GetMyEnlistment=lambda: (sess.warfactionid, sess.warfactionid, None),
                        RemoveMyDirectEnlistment=leave_fw,
                    ),
                    "facWarMgr": types.SimpleNamespace(
                        JoinFactionAsCharacter=join_fw,
                        GetStats_Character=lambda: {"killsYesterday": 0},
                        GetMyCharacterRankInfo=lambda: {"factionID": 500001, "currentRank": 1},
                        CheckForRankChange=lambda: False,
                    ),
                    "fwWarzoneSolarsystem": types.SimpleNamespace(
                        GetLocalOccupationState=lambda _s: {"state": 0},
                        GetAllWarzones=lambda: [10, 11],
                        GetAllWarzonesOccupationStates=lambda: {10: {}},
                    ),
                    "fwVictoryPointMgr": types.SimpleNamespace(GetAllVictoryPointStates=lambda: {}),
                    "sovMgr": types.SimpleNamespace(
                        GetSystemSovereigntyInfo=lambda _s: {"solarSystemID": 30000142},
                        GetInfrastructureHubInfo=lambda _s: ({"solarSystemID": 30000142} if ihub_ok else None),
                        GetSovStructuresInfoForSolarSystem=lambda _s: [],
                    ),
                    "devIndexManager": types.SimpleNamespace(
                        GetDevelopmentIndicesForSystem=lambda _s: {1: 1.0},
                        GetAllDevelopmentIndices=lambda: {},
                    ),
                    "map": types.SimpleNamespace(GetCurrentSovData=lambda: []),
                    "dynamicResourceCacheMgr": types.SimpleNamespace(GetDBSMapData=lambda: {30000142: 1.0}),
                }
            )
            self._install_env(sess, sm)
            with mock.patch.object(drv, "_wait_session_attr", lambda *_a, **_kw: True):
                return drv._journey_sovereignty_fw({"sm": sm})

        p_ok, m_ok = run_fw(True, True)
        self.assertTrue(p_ok)
        self.assertTrue(m_ok["enlisted_ok"])
        self.assertTrue(m_ok["resigned_ok"])
        self.assertTrue(m_ok["ihub_info_ok"])

        p_no_resign, m_no_resign = run_fw(False, True)
        self.assertFalse(p_no_resign)
        self.assertFalse(m_no_resign["resigned_ok"])

        p_no_ihub, _ = run_fw(True, False)
        self.assertFalse(p_no_ihub)

    def test_daily_goals_events_advances_goal_redeems_payout_and_claims_login_reward(self):
        sj_uuid = uuid.UUID(bytes=b"SDEDG\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x04")

        def run_daily(initial_prog=0, tick_on_jump=True, pay_on_redeem=True, login_claim_ok=True):
            sess = _FakeSession(station_id=60003760, sys_id=30000142)
            ipc = _FakeIPC()
            state = {"prog": initial_prog, "bal": 1000000.0, "login_claimed": 0}

            class _FakeMessenger(object):
                @classmethod
                def get_instance(cls, _pgw):
                    return cls()

                def get_current_goals(self):
                    return [
                        {
                            "goal_id": sj_uuid,
                            "goal_progress": state["prog"],
                            "goal_attributes": types.SimpleNamespace(desired_progress=3),
                        }
                    ]

                def redeem_reward(self, gid, _cur_loc=True):
                    if gid == sj_uuid and pay_on_redeem:
                        state["bal"] += 500000.0
                    return True

            def fake_jump(gate_id):
                sess.solarsystemid2 = 30000144 if gate_id == 50001249 else 30000142
                if tick_on_jump:
                    state["prog"] = min(3, state["prog"] + 1)
                return True

            def fake_advance(_sm, _ipc, secs):
                if secs >= 86400:
                    state["prog"] = 0

            def fake_login_claim():
                if not login_claim_ok:
                    return ({"delivered_item_ids": []}, {"num_claimed_rewards": state["login_claimed"]}, None, {})
                state["login_claimed"] += 1
                return (
                    {"delivered_item_ids": [99001]},
                    {"num_claimed_rewards": state["login_claimed"]},
                    None,
                    {"progress": state["login_claimed"]},
                )

            sm = _SimpleSM(
                {
                    "account": types.SimpleNamespace(GetCashBalance=lambda *_a: state["bal"]),
                    "beyonce": types.SimpleNamespace(CmdStargateJump=fake_jump),
                    "loginCampaignManager": types.SimpleNamespace(
                        get_client_campaign_state=lambda: {
                            "item_progress": {"num_claimed_rewards": state["login_claimed"]}
                        },
                        claim_reward=fake_login_claim,
                    ),
                    "seasonManager": types.SimpleNamespace(
                        get_character_progress_by_character_id=lambda _id: {"goalID": 2}
                    ),
                    "operationsManager": types.SimpleNamespace(can_character_play_the_tutorial=lambda: True),
                }
            )
            pgw = types.SimpleNamespace(
                is_available=lambda: True,
                publicGateway=types.SimpleNamespace(get_request_broker_details=lambda: {"connected": True}),
            )
            self._install_env(sess, sm)
            fake_mod = types.ModuleType("dailygoals.client.goalMessenger")
            fake_mod.DailyGoalMessenger = _FakeMessenger
            fake_pkgs = {
                "dailygoals": types.ModuleType("dailygoals"),
                "dailygoals.client": types.ModuleType("dailygoals.client"),
                "dailygoals.client.goalMessenger": fake_mod,
            }
            with mock.patch.dict(sys.modules, fake_pkgs), \
                 mock.patch.object(drv, "_sync_quasar_gateway", return_value=pgw), \
                 mock.patch.object(drv, "_undock_ship", lambda *_a, **_kw: setattr(sess, "stationid", None)), \
                 mock.patch.object(drv, "_dock_station", lambda *_a, **_kw: setattr(sess, "stationid", 60003760)), \
                 mock.patch.object(drv, "_get_beyonce", lambda *_a, **_kw: types.SimpleNamespace()), \
                 mock.patch.object(drv, "_warp_full", lambda *_a, **_kw: None), \
                 mock.patch.object(drv, "_clear_session_timer", lambda *_a, **_kw: True), \
                 mock.patch.object(drv, "_wait_session_attr", lambda *_a, **_kw: True), \
                 mock.patch.object(drv, "_wait_view_settled", lambda *_a, **_kw: None), \
                 mock.patch.object(drv, "_advance_clock", side_effect=fake_advance):
                return drv._journey_daily_goals_events({"sm": sm, "ipc": ipc, "char_id": 90000001, "pgw": pgw})

        p_ok, m_ok = run_daily(initial_prog=0)
        self.assertTrue(p_ok, msg="metrics=%r" % (m_ok,))
        self.assertEqual(m_ok["progress_before"], 0)
        self.assertEqual(m_ok["progress_after"], 3)
        self.assertEqual(m_ok["reward_payout_delta_isk"], 500000.0)
        self.assertTrue(m_ok["login_claim_ok"])

        # Already-completed goal rotates cleanly via +1 day clock advance and re-proves tick + payout
        p_rot, m_rot = run_daily(initial_prog=3)
        self.assertTrue(p_rot)
        self.assertEqual(m_rot["progress_before"], 0)
        self.assertEqual(m_rot["progress_after"], 3)

        # Negatives: no progress tick, 0 payout, or failed login claim all fail closed
        self.assertFalse(run_daily(tick_on_jump=False)[0])
        self.assertFalse(run_daily(pay_on_redeem=False)[0])
        self.assertFalse(run_daily(login_claim_ok=False)[0])

    def test_gm_tools_verifies_heal_clears_damage_and_setattr_164_equals_25(self):
        sess = _FakeSession(ship_id=100001, station_id=60003760)
        ipc = _FakeIPC()

        def run_gm(heal_works=True, setattr_works=True):
            dyn_attrs = {3: 0.0, 266: 0.0, 164: 0.0}

            def fake_slash(_sm, cmd, **_kw):
                parts = cmd.split()
                if parts[0] == "/tr":
                    sess.stationid = None
                    return {"solarSystemID": 30000142}
                if parts[0] == "/setattr":
                    aid, val = int(parts[2]), float(parts[3])
                    if aid == 164 and not setattr_works:
                        return {"ok": True}  # No-op bug!
                    dyn_attrs[aid] = val
                    return {"ok": True, "attributeID": aid, "value": val}
                if parts[0] == "/getattr":
                    aid = int(parts[2])
                    return {"attributeID": aid, "value": dyn_attrs.get(aid, 0.0)}
                if parts[0] == "/heal":
                    if heal_works:
                        dyn_attrs[3] = 0.0
                        dyn_attrs[266] = 0.0
                    return {"healed": heal_works, "shieldHP": 450.0, "armorHP": 450.0, "hullHP": 450.0}
                return {"ok": True}

            sm = _SimpleSM(
                {
                    "dogmaIM": types.SimpleNamespace(
                        MachoBindObject=lambda *_a: (None, dict(dyn_attrs))
                    )
                }
            )
            self._install_env(sess, sm)
            with mock.patch.object(drv, "_try_slash", side_effect=fake_slash), \
                 mock.patch.object(drv, "_wait_session_attr", lambda *_a, **_kw: True), \
                 mock.patch.object(drv, "_wait_view_settled", lambda *_a, **_kw: None), \
                 mock.patch.object(drv, "_ensure_docked_jita", lambda *_a, **_kw: setattr(sess, "stationid", 60003760)):
                return drv._journey_gm_tools({"sm": sm, "ipc": ipc, "primary_ship_id": 100001})

        p_ok, m_ok = run_gm(True, True)
        self.assertTrue(p_ok)
        self.assertTrue(m_ok["damage_set_ok"])
        self.assertTrue(m_ok["heal_cleared_damage"])
        self.assertTrue(m_ok["setattr_verified"])
        self.assertEqual(m_ok["attr_164_value"], 25.0)

        p_noheal, m_noheal = run_gm(False, True)
        self.assertFalse(p_noheal)
        self.assertFalse(m_noheal["heal_cleared_damage"])

        p_noset, m_noset = run_gm(True, False)
        self.assertFalse(p_noset)
        self.assertFalse(m_noset["setattr_verified"])


class Tier2TightenedAssertionsTests(_BaseDepthTest):
    def test_industry_asserts_minerals_deducted_and_rifter_delivered(self):
        sess = _FakeSession()
        ipc = _FakeIPC()

        def run_ind(deduct_minerals=True, deliver_rifter=True):
            hangar = [
                {"itemID": 101, "typeID": 691, "quantity": 1},
                {"itemID": 102, "typeID": 34, "quantity": 50000},
                {"itemID": 103, "typeID": 35, "quantity": 20000},
                {"itemID": 104, "typeID": 36, "quantity": 10000},
                {"itemID": 105, "typeID": 37, "quantity": 5000},
            ]

            def install_job(_spec):
                if deduct_minerals:
                    for it in hangar:
                        if it["typeID"] in (34, 35, 36, 37):
                            it["quantity"] -= 500
                return {"jobID": 771, "duration": 600}

            def complete_job(_jid):
                if deliver_rifter:
                    hangar.append({"itemID": 999, "typeID": 587, "quantity": 1})
                return True

            sm = _SimpleSM(
                {
                    "invbroker": types.SimpleNamespace(MachoBindObject=lambda *_a: (None, list(hangar))),
                    "industryManager": types.SimpleNamespace(
                        InstallJob=install_job,
                        CompleteJob=complete_job,
                    ),
                }
            )
            self._install_env(sess, sm)
            with mock.patch.object(drv, "_try_slash", return_value={"ok": True}), \
                 mock.patch.object(drv, "_advance_clock", lambda *_a, **_kw: None):
                return drv._journey_industry({"sm": sm, "ipc": ipc})

        p_ok, m_ok = run_ind(True, True)
        self.assertTrue(p_ok)
        self.assertTrue(m_ok["minerals_deducted"])
        self.assertEqual(m_ok["rifters_delivered"], 1)

        self.assertFalse(run_ind(False, True)[0])
        self.assertFalse(run_ind(True, False)[0])

    def test_ship_loss_asserts_insurance_premium_and_self_destruct_no_payout(self):
        """BF-01: real EVE / eve-server enforces no_payout=True (0.0 ISK) on SelfDestruct."""
        ipc = _FakeIPC()
        _UNSET = object()

        def run_loss(
            debit_premium=True,
            quote_payout=350000.0,
            actual_destruct_payout=0.0,
            post_destruct_bal_override=_UNSET,
        ):
            sess = _FakeSession(ship_id=100001, station_id=60003760)
            bal = [1000000.0]
            destructed = [False]

            def insure(_sid, _frac):
                if debit_premium:
                    bal[0] -= 100000.0
                return {"costISK": 100000.0, "payoutISK": quote_payout}

            def self_destruct():
                # Mirrors death_pipeline.rs:1104, 2900 + combat_wrecks_killmails.rs:245-253:
                # is_self_destruct=true sets no_payout=true -> 0.0 ISK credited unless fault injected.
                sess.shipid = 100999
                destructed[0] = True
                bal[0] += float(actual_destruct_payout)
                return True

            def get_balance(*_a):
                if destructed[0] and post_destruct_bal_override is not _UNSET:
                    return post_destruct_bal_override
                return bal[0]

            sm = _SimpleSM(
                {
                    "account": types.SimpleNamespace(GetCashBalance=get_balance),
                    "insuranceSvc": types.SimpleNamespace(
                        InsureShip=insure,
                        GetContracts=lambda: [],
                    ),
                    "ship": types.SimpleNamespace(SelfDestruct=self_destruct),
                    "charMgr": types.SimpleNamespace(GetRecentShipKillsAndLosses=lambda *_a: [{"killID": 1}]),
                    "invbroker": types.SimpleNamespace(
                        MachoBindObject=lambda *_a: (None, [{"itemID": 200587, "typeID": 587, "quantity": 1}])
                    ),
                }
            )
            self._install_env(sess, sm)
            with mock.patch.object(drv, "_try_slash", return_value={"ok": True}), \
                 mock.patch.object(drv, "_board_station_ship", lambda _sm, sid, **_kw: setattr(sess, "shipid", sid)), \
                 mock.patch.object(drv, "_undock_ship", lambda *_a, **_kw: setattr(sess, "stationid", None)), \
                 mock.patch.object(drv, "_dock_station", lambda *_a, **_kw: setattr(sess, "stationid", 60003760)), \
                 mock.patch.object(drv, "_ensure_docked_jita", lambda *_a, **_kw: setattr(sess, "stationid", 60003760)), \
                 mock.patch.object(drv, "_ensure_home_ship", lambda _sm, sid, **_kw: setattr(sess, "shipid", sid) or sid), \
                 mock.patch.object(drv, "_advance_clock", lambda *_a, **_kw: None), \
                 mock.patch.object(drv, "_wait_view_settled", lambda *_a, **_kw: None):
                return drv._journey_ship_loss(
                    {"sm": sm, "ipc": ipc, "primary_ship_id": 100001, "baseline": {"ship_id": 100001}}
                )

        # Positive: premium debited, positive contract quote, ship lost, and 0.0 ISK payout on SelfDestruct.
        p_ok, m_ok = run_loss(debit_premium=True, quote_payout=350000.0, actual_destruct_payout=0.0)
        self.assertTrue(p_ok, msg="metrics=%r" % (m_ok,))
        self.assertTrue(m_ok["ship_lost"])
        self.assertEqual(m_ok["premium_paid_isk"], 100000.0)
        self.assertEqual(m_ok["expected_payout_isk"], 350000.0)
        self.assertEqual(m_ok["insurance_payout_delta_isk"], 0.0)
        self.assertTrue(m_ok["self_destruct_no_payout_ok"])

        # Negative (BF-01): bogus positive payout on SelfDestruct MUST fail!
        p_fraud, m_fraud = run_loss(debit_premium=True, quote_payout=350000.0, actual_destruct_payout=350000.0)
        self.assertFalse(p_fraud)
        self.assertFalse(m_fraud["self_destruct_no_payout_ok"])

        p_partial, m_partial = run_loss(debit_premium=True, quote_payout=350000.0, actual_destruct_payout=12345.0)
        self.assertFalse(p_partial)
        self.assertFalse(m_partial["self_destruct_no_payout_ok"])

        # Negative: premium not debited, zero quote, or non-numeric post-destruct balance fail closed.
        self.assertFalse(run_loss(debit_premium=False, quote_payout=350000.0, actual_destruct_payout=0.0)[0])
        self.assertFalse(run_loss(debit_premium=True, quote_payout=0.0, actual_destruct_payout=0.0)[0])
        self.assertFalse(run_loss(debit_premium=True, quote_payout=350000.0, actual_destruct_payout=0.0, post_destruct_bal_override=None)[0])

    def test_skills_training_and_market_trade_and_contracts_negative_checks(self):
        # 1. skills_training fails if SP delta is 0, respec no-ops, or implant missing
        sess = _FakeSession()
        for bad_mode in ("no_lvl", "no_sp", "no_respec", "no_implant"):
            brain = {3300: 5}
            free_sp = [100]
            attrs = {164: 19, 165: 20, 166: 20, 167: 20, 168: 20}
            implants = []

            def adv(_sm, _ipc, _s, mode=bad_mode, b=brain):
                if mode != "no_lvl":
                    b[3301] = 1

            def inj(_id, mode=bad_mode, sp=free_sp):
                if mode != "no_sp":
                    sp[0] += 50000

            def respec(c, i, m, p, w, mode=bad_mode, a=attrs):
                if mode != "no_respec":
                    a.update({164: c, 165: i, 166: m, 167: p, 168: w})

            def plug(_id, mode=bad_mode, imp=implants):
                if mode != "no_implant":
                    imp.append({"itemID": _id, "typeID": 9899, "implantness": 1})

            def destroy_imp(iid, imp=implants):
                imp[:] = [r for r in imp if r.get("itemID") != iid and r.get("typeID") != iid]

            bound_sk = types.SimpleNamespace(
                SaveSkillQueue=lambda *_a: True,
                GetSkillQueue=lambda: [(3301, 1)],
                GetSkills=lambda b=brain: {k: {"skillLevel": v} for k, v in b.items()},
            )
            sm = _SimpleSM(
                {
                    "skillMgr2": types.SimpleNamespace(
                        PurchaseSkills=lambda *_a: [3301, 3302],
                        MachoBindObject=lambda *_a: (bound_sk, None),
                        GetFreeSkillPoints=lambda sp=free_sp: sp[0],
                        InjectSkillpoints=inj,
                        GetSkillChangesForISIS=lambda: {"ok": True},
                        GetAttributes=lambda a=attrs: dict(a),
                        RespecCharacter=respec,
                        GetImplants=lambda imp=implants: list(imp),
                    ),
                    "invbroker": types.SimpleNamespace(
                        MachoBindObject=lambda *_a: (
                            None,
                            [{"itemID": 41, "typeID": 40520, "quantity": 1}, {"itemID": 42, "typeID": 9899, "quantity": 1}],
                        )
                    ),
                    "dogmaIM": types.SimpleNamespace(InjectImplant=plug, DestroyImplant=destroy_imp),
                },
                local_map={"shipTree": object()},
            )
            self._install_env(sess, sm)
            with mock.patch.object(drv, "_try_slash", return_value={"ok": True}), \
                 mock.patch.object(drv, "_advance_clock", side_effect=adv):
                passed_sk, _ = drv._journey_skills_training({"sm": sm, "ipc": _FakeIPC(), "char_id": 90000001})
            self.assertFalse(passed_sk, msg="skills_training must fail under %s" % bad_mode)

        # 2. market_trade fails if order is not removed by CancelCharOrder or broker fee is 0
        for bad_mkt in ("no_broker_fee", "cancel_noop"):
            bal = [1000000.0]
            orders = [{"orderID": 8801, "typeID": 19658, "bid": False}]

            def place_sell(*_a, mode=bad_mkt, b=bal):
                if mode != "no_broker_fee":
                    b[0] -= 100.0
                return [{"orderID": 8801}]

            def cancel_ord(oid, *_a, mode=bad_mkt, o=orders):
                if mode != "cancel_noop":
                    o[:] = [x for x in o if x["orderID"] != oid]
                return True

            ipc_m = _FakeIPC(
                handler=lambda p, b=bal: (b.__setitem__(0, b[0] + 254.375) or {"ok": True})
                if p.get("cmd") == "c2_buy_tritanium"
                else {"ok": True}
            )
            sm_m = _SimpleSM(
                {
                    "account": types.SimpleNamespace(GetCashBalance=lambda *_a, b=bal: b[0]),
                    "marketProxy": types.SimpleNamespace(
                        PlaceMultiSellOrder=place_sell,
                        GetCharOrders=lambda o=orders: list(o),
                        ModifyCharOrder=lambda *_a: True,
                        CancelCharOrder=cancel_ord,
                        CharGetTransactions=lambda: [{"typeID": 19658, "quantity": 5}],
                        GetNewPriceHistory=lambda *_a: [{"price": 55.0}],
                    ),
                }
            )
            self._install_env(sess, sm_m)
            with mock.patch.object(drv, "_try_slash", return_value={"itemID": 99}), \
                 mock.patch.object(drv, "_advance_clock", lambda *_a, **_kw: None):
                passed_m, _ = drv._journey_market_trade({"sm": sm_m, "ipc": ipc_m})
            self.assertFalse(passed_m, msg="market_trade must fail under %s" % bad_mkt)

        # 3. contracts fails if escrow items are not deducted
        sm_c = _SimpleSM(
            {
                "account": types.SimpleNamespace(GetCashBalance=lambda *_a: 1000000.0),
                "invbroker": types.SimpleNamespace(
                    MachoBindObject=lambda *_a: (None, [{"itemID": 11, "typeID": 34, "quantity": 60}])
                ),
                "contractProxy": types.SimpleNamespace(CreateContract=lambda *_a: [701]),
            }
        )
        self._install_env(sess, sm_c)
        with mock.patch.object(drv, "_try_slash", side_effect=[{"itemID": 11}, {"itemID": 12}, {"itemID": 13}]):
            passed_c, m_c = drv._journey_contracts(
                {"sm": sm_c, "ipc": _FakeIPC(), "char_id": 90000001, "char2_id": 90000002}
            )
        self.assertFalse(passed_c)
        self.assertFalse(m_c["escrow_conserved"])


class LiveBenchmarkFiveFixesTests(_BaseDepthTest):
    def test_focus_steal_fix_inclient_driver_and_site_swizzles_running_app_activation(self):
        # 1. evomu_inclient_driver._enforce_darwin_background_cocoa calls evomu_site._apply_darwin_background_cocoa_state
        applied = []
        fake_site = types.ModuleType("evomu_site")
        fake_site._BG_COCOA_GUARD_INSTALLED = True
        fake_site._apply_darwin_background_cocoa_state = lambda: applied.append(True) or True
        with mock.patch.dict(sys.modules, {"evomu_site": fake_site}):
            self.assertTrue(drv._enforce_darwin_background_cocoa())
        self.assertEqual(len(applied), 1)

        # 2. _execute_all_journeys invokes _enforce_darwin_background_cocoa around journeys
        sess = _FakeSession()
        sm = _SimpleSM(
            {
                "charUnboundMgr": types.SimpleNamespace(GetCharactersToSelect=lambda: [{"characterID": 90000001}]),
                "machoNet": types.SimpleNamespace(GetTime=lambda: 133000000000000000),
            }
        )
        self._install_env(sess, sm)
        pgw = types.SimpleNamespace(is_available=lambda: True)
        applied.clear()
        with mock.patch.dict(sys.modules, {"evomu_site": fake_site}), \
             mock.patch.object(drv, "_wait_for_session", return_value=90000001), \
             mock.patch.object(drv, "_sync_quasar_gateway", return_value=pgw), \
             mock.patch.object(drv, "_snapshot_ship_fitted_item_ids", return_value=[]), \
             mock.patch.object(drv, "_reset_baseline_state", lambda *_a, **_kw: None):
            outcomes = drv._execute_all_journeys(
                {"user": "demo", "password": "pw", "char_id": 90000001, "only_journeys": ["launch_login"], "silent": True},
                _FakeIPC(),
            )
        self.assertTrue(outcomes["launch_login"]["passed"])
        self.assertGreaterEqual(len(applied), 3)

        # 3. evomu_site._install_darwin_background_cocoa_guard swizzles NSRunningApplication.activateWithOptions:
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
        classes = {
            b"NSApplication": 1001,
            b"NSWindow": 1002,
            b"NSObject": 1003,
            b"NSThread": 1004,
            b"NSRunningApplication": 1005,
        }
        sels = {}

        def _sel(name):
            return sels.setdefault(name, 3000 + len(sels))

        def _get_m(cls_p, sel_id):
            sname = next((k for k, v in sels.items() if v == sel_id), None)
            info = methods.get((cls_p, sname))
            return info[0] if info else 0

        def _get_imp(m_p):
            for info in methods.values():
                if info[0] == m_p:
                    return info[1]
            return 0

        def _set_imp(m_p, new_imp):
            for info in methods.values():
                if info[0] == m_p:
                    old = info[1]
                    info[1] = new_imp
                    return old
            return 0

        fake_libobjc = types.SimpleNamespace(
            objc_getClass=lambda n: classes.get(n, 0),
            sel_registerName=_sel,
            class_getInstanceMethod=_get_m,
            method_getImplementation=_get_imp,
            method_setImplementation=_set_imp,
            objc_msgSend=object(),
        )
        spec = importlib.util.spec_from_file_location("evomu_site_focus_test", os.path.join(HERE, "evomu_site.py"))
        site_iso = importlib.util.module_from_spec(spec)
        with mock.patch.dict(sys.modules, {"__builtin__": builtins}), \
             mock.patch.object(sys, "meta_path", list(sys.meta_path)):
            spec.loader.exec_module(site_iso)
        with mock.patch.object(site_iso.sys, "platform", "darwin"), \
             mock.patch.dict(os.environ, {"EVOMU_BACKGROUND_MODE": "order_out"}):
            ok = site_iso._install_darwin_background_cocoa_guard(
                libobjc=fake_libobjc,
                appkit=object(),
                msg_factory=lambda _rt, *_at: (lambda *_args: 0),
                libsystem=types.SimpleNamespace(pthread_main_np=lambda: 0),
            )
        self.assertTrue(ok)
        self.assertEqual(methods[(1005, b"activateWithOptions:")][1], 9009)
        self.assertEqual(methods[(1005, b"unhide")][1], 9009)
        self.assertEqual(methods[(1001, b"unhide:")][1], 9009)
        self.assertEqual(methods[(1002, b"deminiaturize:")][1], 9009)

    def test_dock_station_recovers_from_undock_drift_docking_approach_and_warps_if_far(self):
        sess = _FakeSession(ship_id=100001, station_id=None, sys_id=30000142)
        bp = _FakeBallpark(100001, ship_pos=(4500.0, 0.0, 0.0))
        bp.add_entity(60003760, (0.0, 0.0, 0.0), category_id=3, group_id=15, type_id=52678, radius=1000.0)
        michelle = types.SimpleNamespace(GetBallpark=lambda: bp)
        nav_ops = []
        dock_attempts = [0]

        class _FakeBeyonce(object):
            def CmdSetSpeedFraction(self, frac):
                nav_ops.append(("speed", frac))

            def CmdFollowBall(self, tgt, dist):
                nav_ops.append(("follow", tgt, dist))

        def fake_advance(_sm, _ipc, secs, **_kw):
            # Each 12s tick moves ship 1500m closer to station
            b = bp.GetBall(100001)
            b.x = max(1000.0, b.x - 1500.0)
            return True

        def fake_dock(st_id):
            dock_attempts[0] += 1
            dist = bp.GetSurfaceDist(100001, st_id)
            if dist > 2500.0:
                raise RuntimeError("UserError('DockingApproach', {})")
            sess.stationid = st_id
            sess.solarsystemid = None
            return True

        sm = _SimpleSM(
            {"stationSvc": types.SimpleNamespace(Dock=fake_dock)},
            local_map={"michelle": michelle},
        )
        self._install_env(sess, sm)
        with mock.patch.object(hlp, "_get_beyonce", lambda *_a, **_kw: _FakeBeyonce()), \
             mock.patch.object(hlp, "_advance_clock", side_effect=fake_advance), \
             mock.patch.object(hlp, "_clear_session_timer", lambda *_a, **_kw: True), \
             mock.patch.object(hlp, "_wait_view_settled", lambda *_a, **_kw: None), \
             mock.patch.object(hlp, "_ensure_view", lambda *_a, **_kw: None):
            hlp._dock_station(sm, 60003760, ipc=_FakeIPC())

        self.assertEqual(sess.stationid, 60003760)
        self.assertIn(("follow", 60003760, 0.0), nav_ops)

        # Also test stale client GetSurfaceDist <= 2400m when server still throws DockingApproach once!
        sess2 = _FakeSession(ship_id=100001, station_id=None, sys_id=30000142)
        bp2 = _FakeBallpark(100001, ship_pos=(1500.0, 0.0, 0.0))
        bp2.add_entity(60003760, (0.0, 0.0, 0.0), radius=1000.0)
        tries = [0]

        def flaky_dock(st_id):
            tries[0] += 1
            if tries[0] == 1:
                raise RuntimeError("UserError('DockingApproach', {})")
            sess2.stationid = st_id
            return True

        sm2 = _SimpleSM(
            {"stationSvc": types.SimpleNamespace(Dock=flaky_dock)},
            local_map={"michelle": types.SimpleNamespace(GetBallpark=lambda: bp2)},
        )
        self._install_env(sess2, sm2)
        with mock.patch.object(hlp, "_get_beyonce", lambda *_a, **_kw: _FakeBeyonce()), \
             mock.patch.object(hlp, "_advance_clock", lambda *_a, **_kw: True), \
             mock.patch.object(hlp, "_clear_session_timer", lambda *_a, **_kw: True), \
             mock.patch.object(hlp, "_wait_view_settled", lambda *_a, **_kw: None), \
             mock.patch.object(hlp, "_ensure_view", lambda *_a, **_kw: None):
            hlp._dock_station(sm2, 60003760, ipc=_FakeIPC())
        self.assertEqual(sess2.stationid, 60003760)
        self.assertEqual(tries[0], 2)

        # Non-perimeter error must propagate immediately without retrying!
        sess3 = _FakeSession(ship_id=100001, station_id=None, sys_id=30000142)
        err_calls = [0]

        def weapons_dock(_st_id):
            err_calls[0] += 1
            raise RuntimeError("WeaponsTimerActive")

        sm3 = _SimpleSM({"stationSvc": types.SimpleNamespace(Dock=weapons_dock)})
        self._install_env(sess3, sm3)
        with mock.patch.object(hlp, "_clear_session_timer", lambda *_a, **_kw: True), \
             mock.patch.object(hlp, "_wait_view_settled", lambda *_a, **_kw: None):
            with self.assertRaises(RuntimeError) as w_err:
                hlp._dock_station(sm3, 60003760, ipc=_FakeIPC())
        self.assertIn("WeaponsTimerActive", str(w_err.exception))
        self.assertEqual(err_calls[0], 1)

        # Far distance (>=150 km) warps via _warp_full before docking!
        sess4 = _FakeSession(ship_id=100001, station_id=None, sys_id=30000142)
        bp4 = _FakeBallpark(100001, ship_pos=(500000.0, 0.0, 0.0))
        bp4.add_entity(60003760, (0.0, 0.0, 0.0), radius=1000.0)
        warped_to = []

        # BF-R3-01: match _warp_full's exact signature (no **_kw) so unexpected kwargs fail loudly.
        def fake_warp4(_sm, _b, dest_id, stuff_type="item", distance=0.0, ipc=None, allow_time_control=True):
            warped_to.append((dest_id, stuff_type, distance, allow_time_control))
            bp4.move_ship((1500.0, 0.0, 0.0))

        def far_dock(st_id):
            self.assertLessEqual(bp4.GetSurfaceDist(100001, st_id), 2500.0)
            sess4.stationid = st_id
            return True

        sm4 = _SimpleSM(
            {"stationSvc": types.SimpleNamespace(Dock=far_dock)},
            local_map={"michelle": types.SimpleNamespace(GetBallpark=lambda: bp4)},
        )
        self._install_env(sess4, sm4)
        with mock.patch.object(hlp, "_get_beyonce", lambda *_a, **_kw: _FakeBeyonce()), \
             mock.patch.object(hlp, "_warp_full", side_effect=fake_warp4), \
             mock.patch.object(hlp, "_clear_session_timer", lambda *_a, **_kw: True), \
             mock.patch.object(hlp, "_wait_view_settled", lambda *_a, **_kw: None), \
             mock.patch.object(hlp, "_ensure_view", lambda *_a, **_kw: None):
            hlp._dock_station(sm4, 60003760, ipc=_FakeIPC())
        self.assertEqual(warped_to, [(60003760, "item", 0.0, True)])
        self.assertEqual(sess4.stationid, 60003760)

        # BF-R3-01: Retry-branch warp (>=150 km after DockingApproach) calling REAL hlp._warp_full
        # with both allow_time_control=True and allow_time_control=False.
        for allow_tc in (True, False):
            sess5 = _FakeSession(ship_id=100001, station_id=None, sys_id=30000142)
            bp5 = _FakeBallpark(100001, ship_pos=(500000.0, 0.0, 0.0))
            bp5.add_entity(60003760, (0.0, 0.0, 0.0), radius=1000.0)
            bp_reads = [0]
            warp_cmds = []
            adv_calls = []
            settled_flags = []

            def get_bp5():
                bp_reads[0] += 1
                # First read returns None so pre-dock approach is skipped and Dock() hits the L1585 retry warp branch.
                return None if bp_reads[0] == 1 else bp5

            class _RetryWarpBeyonce(object):
                def CmdWarpToStuff(self, stuff_type, tid, dist):
                    warp_cmds.append((stuff_type, tid, dist))
                    bp5.move_ship((1500.0, 0.0, 0.0))

                def CmdSetSpeedFraction(self, _frac):
                    return None

                def CmdFollowBall(self, _tid, _d):
                    return None

            def retry_warp_dock(st_id):
                if bp5.GetSurfaceDist(100001, st_id) > 2500.0:
                    raise RuntimeError("UserError('DockingApproach', {})")
                sess5.stationid = st_id
                return True

            sm5 = _SimpleSM(
                {"stationSvc": types.SimpleNamespace(Dock=retry_warp_dock)},
                local_map={"michelle": types.SimpleNamespace(GetBallpark=get_bp5)},
            )
            self._install_env(sess5, sm5)
            with mock.patch.object(hlp, "_get_beyonce", lambda *_a, **_kw: _RetryWarpBeyonce()), \
                 mock.patch.object(hlp, "_try_slash", lambda *_a, **_kw: {"ok": True}), \
                 mock.patch.object(hlp, "_ensure_warp_signal_tracker", lambda *_a, **_kw: None), \
                 mock.patch.object(hlp, "_advance_clock", lambda _sm, _ipc, secs, **kw: adv_calls.append((secs, kw.get("allow_time_control"))) or True), \
                 mock.patch.object(hlp, "_wait_warp_fx_settled", lambda _sm, **kw: settled_flags.append(kw.get("allow_time_control"))), \
                 mock.patch.object(hlp, "_clear_session_timer", lambda *_a, **_kw: True), \
                 mock.patch.object(hlp, "_wait_session_timer_clear", lambda *_a, **_kw: None), \
                 mock.patch.object(hlp, "_wait_view_settled", lambda *_a, **_kw: None), \
                 mock.patch.object(hlp, "_ensure_view", lambda *_a, **_kw: None), \
                 mock.patch.object(hlp, "_sleep_sim_ms", lambda *_a, **_kw: None):
                hlp._dock_station(sm5, 60003760, allow_time_control=allow_tc, ipc=_FakeIPC())
            self.assertEqual(warp_cmds, [("item", 60003760, 0.0)])
            self.assertEqual(settled_flags, [allow_tc])
            self.assertEqual(sess5.stationid, 60003760)
            if allow_tc:
                self.assertTrue(any(s == 240 for s, _ in adv_calls))
            else:
                self.assertEqual(adv_calls, [])

    def test_exploration_discovers_live_dat_container_dynamically_and_never_uses_1870014200(self):
        sess = _FakeSession(ship_id=100001, station_id=60003760)
        ipc = _FakeIPC()
        bp = _FakeBallpark(100001, ship_pos=(0.0, 0.0, 0.0))
        live_can_id = 100009876
        bp.add_entity(live_can_id, (9000.0, 0.0, 0.0), category_id=2, group_id=538, type_id=21740)
        hacked = []
        approached = []

        inv_bound = types.SimpleNamespace(Add=lambda *_a, **_kw: True)
        sm = _SimpleSM(
            {
                "invbroker": types.SimpleNamespace(MachoBindObject=lambda *_a: (inv_bound, [])),
                "dogmaIM": types.SimpleNamespace(
                    MachoBindObject=lambda *_a: (
                        types.SimpleNamespace(
                            SetModuleOnline=lambda *_x: True,
                            Activate=lambda *_x: {"probeIDs": [901]},
                        ),
                        None,
                    )
                ),
                "scanSvc": types.SimpleNamespace(ConeScan=lambda *_a: [{"id": 1}]),
                "scanMgr": types.SimpleNamespace(RequestScans=lambda *_a: [{"id": "DAT-30000142"}]),
                "hackingMgr": types.SimpleNamespace(
                    StartNewGameInstance=lambda cid: hacked.append(cid) or {"ok": True},
                    ClickedOnTile=lambda *_a: True,
                ),
            },
            local_map={"michelle": types.SimpleNamespace(_Michelle__bp=bp)},
        )
        self._install_env(sess, sm)
        b_mock = types.SimpleNamespace(
            CmdSetSpeedFraction=lambda f: approached.append(("speed", f)),
            CmdFollowBall=lambda cid, d: approached.append(("follow", cid, d)),
            CmdStop=lambda: approached.append(("stop",)),
        )
        with mock.patch.object(drv, "_try_slash", side_effect=[{"ok": True}] * 10 + [{"itemID": 1}, {"itemID": 2}, {"itemID": 3}]), \
             mock.patch.object(drv, "_undock_ship", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_get_beyonce", lambda *_a, **_kw: b_mock), \
             mock.patch.object(drv, "_warp_full", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_dock_station", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_advance_clock", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_wait_view_settled", lambda *_a, **_kw: None):
            passed, metrics = drv._journey_exploration({"sm": sm, "ipc": ipc, "primary_ship_id": 100001})

        self.assertTrue(passed)
        self.assertEqual(hacked, [live_can_id])
        self.assertNotIn(1870014200, hacked)
        self.assertEqual(metrics["container_id"], live_can_id)
        self.assertIn(("follow", live_can_id, 2000.0), approached)

        # Negative: empty ballpark (no hackable container) raises loudly instead of using 1870014200
        bp.remove_entity(live_can_id)
        with mock.patch.object(drv, "_try_slash", side_effect=[{"ok": True}] * 10 + [{"itemID": 1}, {"itemID": 2}, {"itemID": 3}]), \
             mock.patch.object(drv, "_undock_ship", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_get_beyonce", lambda *_a, **_kw: b_mock), \
             mock.patch.object(drv, "_warp_full", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_dock_station", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_advance_clock", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_wait_view_settled", lambda *_a, **_kw: None):
            with self.assertRaises(RuntimeError) as err_no_can:
                drv._journey_exploration({"sm": sm, "ipc": ipc, "primary_ship_id": 100001})
        self.assertIn("No live hackable container", str(err_no_can.exception))

    def test_wormholes_filaments_resolves_merged_cargo_stack_item_id_after_add(self):
        sess = _FakeSession(ship_id=100000001, station_id=60003760)
        ipc = _FakeIPC()
        # Ship already holds 5x 53977 on item_id=100000200; adding newly created 6001 merges into 100000200!
        ship_cargo = [{"itemID": 100000200, "typeID": 53977, "quantity": 5, "flagID": 5}]
        activated_filaments = []

        def fake_add(iid, _src, flag=None):
            self.assertEqual(flag, 5)
            if iid == 6001:
                ship_cargo[0]["quantity"] += 1  # Merged into 100000200; 6001 no longer exists!
            elif iid == 6002:
                ship_cargo.append({"itemID": 6002, "typeID": 56131, "quantity": 3, "flagID": 5})
            return True

        def fake_inv_bind(loc_id, call=None):
            bound = types.SimpleNamespace(Add=fake_add)
            if call and call[0] == "List":
                return bound, list(ship_cargo)
            return bound, None

        def fake_activate_nj(fid):
            activated_filaments.append(fid)
            if fid != 100000200:
                raise RuntimeError("ItemNotFound: merged itemID %d consumed" % fid)
            return {"solarSystemID": 30002813}

        sm = _SimpleSM(
            {
                "invbroker": types.SimpleNamespace(MachoBindObject=fake_inv_bind),
                "fleetMgr": types.SimpleNamespace(CreateFleet=lambda: 77001),
                "fleetObjectHandler": types.SimpleNamespace(MachoBindObject=lambda *_a: (types.SimpleNamespace(), None)),
                "abyssalMgr": types.SimpleNamespace(
                    AbyssalEntranceDeployment=lambda _id: {"traceBallID": 8801},
                    AbyssalEntranceGateActivation=lambda _id: setattr(sess, "solarsystemid2", 32000001) or {"pocketID": 1, "solarSystemID": 32000001, "npcBallIDs": []},
                    ClientIsReady=lambda: True,
                    AbyssalGateActivation=lambda _id: {"npcBallIDs": []},
                    AbyssalEndGateActivation=lambda _id: setattr(sess, "solarsystemid2", 30000142) or True,
                ),
                "randomJumpMgr": types.SimpleNamespace(ActivateRandomJumpFilament=fake_activate_nj),
            },
            local_map={"fleet": types.SimpleNamespace(fleet=None)},
        )
        self._install_env(sess, sm)
        with mock.patch.object(drv, "_try_slash", side_effect=lambda _sm, cmd, **_kw: {"itemID": 6001} if "53977" in cmd else ({"itemID": 6002} if "56131" in cmd else {"ok": True})), \
             mock.patch.object(drv, "_undock_ship", lambda *_a, **_kw: setattr(sess, "stationid", None)), \
             mock.patch.object(drv, "_get_beyonce", lambda *_a, **_kw: types.SimpleNamespace(CmdSetSpeedFraction=lambda *_: None, CmdFollowBall=lambda *_: None)), \
             mock.patch.object(drv, "_warp_full", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_advance_clock", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_clear_session_timer", lambda *_a, **_kw: True), \
             mock.patch.object(drv, "_wait_session_attr", lambda *_a, **_kw: True), \
             mock.patch.object(drv, "_sync_quasar_gateway", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_wait_view_settled", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_leave_active_fleet", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_ensure_docked_jita", lambda *_a, **_kw: None):
            passed, _ = drv._journey_wormholes_filaments(
                {"sm": sm, "ipc": ipc, "cfg": {}, "char_id": 90000001, "primary_ship_id": 100000001}
            )
        self.assertTrue(passed)
        self.assertEqual(activated_filaments, [100000200])

    def test_structures_docks_before_installing_quantum_core_flag_180(self):
        sess = _FakeSession(ship_id=100001, station_id=60003760)
        sess.corpid = 98000123
        ipc = _FakeIPC()
        struct_id = 1090000555
        st_state = {"state": "AnchorVulnerable", "core_installed": False}
        call_order = []

        def fake_slash(_sm, cmd, **_kw):
            if cmd.startswith("/upwelltimer"):
                call_order.append("upwelltimer")
                transitions = {
                    "AnchorVulnerable": "Anchoring",
                    "Anchoring": "NoCore",
                    "Onlining": "ShieldVulnerable",
                }
                st_state["state"] = transitions.get(st_state["state"], st_state["state"])
                return {"ok": True}
            if cmd.startswith("/load me 56201"):
                return {"itemID": 5620100}
            return {"itemID": 3583200}

        def fake_dock_struct(sid):
            call_order.append(("structureDocking.Dock", sid, st_state["state"]))
            if st_state["state"] in ("Unanchored", "AnchorVulnerable", "Anchoring"):
                raise RuntimeError("StructureNotDockable: state=%s" % st_state["state"])
            sess.structureid = sid
            sess.stationid = None
            return True

        def fake_undock_struct(sid):
            call_order.append(("structureDocking.Undock", sid))
            sess.structureid = None
            return True

        def fake_inv_bind(loc_id, call=None):
            def _add(iid, _src, flag=None):
                if int(loc_id) == struct_id and flag == 180:
                    call_order.append(("invbroker.Add.flag180", sess.structureid))
                    if sess.structureid != struct_id:
                        raise RuntimeError(
                            "DestinationAccessDenied: Installing a quantum core requires docking in structure %d"
                            % struct_id
                        )
                    st_state["core_installed"] = True
                    st_state["state"] = "Onlining"
                return True

            bound = types.SimpleNamespace(Add=_add)
            if call and call[0] == "List":
                return bound, [
                    {"itemID": 100001, "typeID": 20185, "quantity": 1, "singleton": 1},
                    {"itemID": 3583200, "typeID": 35832, "quantity": 1},
                ]
            return bound, None

        sm = _SimpleSM(
            {
                "invbroker": types.SimpleNamespace(MachoBindObject=fake_inv_bind),
                "beyonce": types.SimpleNamespace(CmdStargateJump=lambda *_a: True),
                "accessGroupBookmarkMgr": types.SimpleNamespace(BookmarkStaticLocation=lambda *_a: [901]),
                "structureDeployment": types.SimpleNamespace(Anchor=lambda *_a: {"structureID": struct_id}),
                "structureDocking": types.SimpleNamespace(Dock=fake_dock_struct, Undock=fake_undock_struct),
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
                "invCache": types.SimpleNamespace(
                    GetInventoryFromId=lambda *_a: types.SimpleNamespace(Add=lambda *_x: True)
                )
            },
        )
        self._install_env(sess, sm)
        with mock.patch.object(drv, "_try_slash", side_effect=fake_slash), \
             mock.patch.object(drv, "_undock_ship", lambda *_a, **_kw: setattr(sess, "stationid", None)), \
             mock.patch.object(drv, "_get_beyonce", lambda *_a, **_kw: types.SimpleNamespace(CmdWarpToStuff=lambda *_: None)), \
             mock.patch.object(drv, "_warp_full", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_advance_clock", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_clear_session_timer", lambda *_a, **_kw: True), \
             mock.patch.object(drv, "_wait_session_attr", lambda *_a, **_kw: True), \
             mock.patch.object(drv, "_ensure_view", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_wait_view_settled", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_wait_warp_fx_settled", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_sleep_sim_ms", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_cleanup_corp_structures", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_ensure_docked_jita", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_ensure_home_ship", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_resign_player_corp", lambda *_a, **_kw: None):
            passed, metrics = drv._journey_structures(
                {"sm": sm, "ipc": ipc, "primary_ship_id": 100001, "baseline_corp_id": 1000167}
            )

        self.assertTrue(passed)
        self.assertEqual(metrics["structure_id"], struct_id)
        self.assertTrue(st_state["core_installed"])
        idx_dock = next(i for i, e in enumerate(call_order) if isinstance(e, tuple) and e[0] == "structureDocking.Dock")
        idx_core = next(i for i, e in enumerate(call_order) if isinstance(e, tuple) and e[0] == "invbroker.Add.flag180")
        self.assertLess(idx_dock, idx_core)
        self.assertEqual(call_order[idx_core][1], struct_id)


class PythonRuntimeSyntaxCompatibilityTests(unittest.TestCase):
    def _assert_py27_safe(self, rel_path):
        full_path = os.path.join(HERE, rel_path)
        with open(full_path, "r", encoding="utf-8") as fh:
            tree = ast.parse(fh.read(), filename=full_path)
        violations = []
        for node in ast.walk(tree):
            if isinstance(node, ast.JoinedStr):
                violations.append("f-string at line %d" % node.lineno)
            elif isinstance(node, ast.AnnAssign):
                violations.append("variable annotation at line %d" % node.lineno)
            elif isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
                if isinstance(node, ast.AsyncFunctionDef):
                    violations.append("async def at line %d" % node.lineno)
                if node.returns is not None:
                    violations.append("return annotation at line %d" % node.lineno)
                if node.args.kwonlyargs:
                    violations.append("kwonlyargs at line %d" % node.lineno)
                for arg in node.args.args + ([node.args.vararg] if node.args.vararg else []) + ([node.args.kwarg] if node.args.kwarg else []):
                    if getattr(arg, "annotation", None) is not None:
                        violations.append("arg annotation at line %d" % node.lineno)
            elif isinstance(node, (ast.Nonlocal, ast.YieldFrom)):
                violations.append("%s at line %d" % (type(node).__name__, node.lineno))
            elif hasattr(ast, "NamedExpr") and isinstance(node, ast.NamedExpr):
                violations.append("walrus operator at line %d" % node.lineno)
            elif hasattr(ast, "Match") and isinstance(node, ast.Match):
                violations.append("match/case at line %d" % node.lineno)
            elif isinstance(node, ast.Raise) and node.cause is not None:
                violations.append("raise...from at line %d" % node.lineno)
            elif isinstance(node, ast.Call) and isinstance(node.func, ast.Name) and node.func.id == "super" and not node.args:
                violations.append("zero-arg super() at line %d" % node.lineno)
        self.assertEqual(violations, [], msg="Python 2.7 violations in %s: %r" % (rel_path, violations))

    def _assert_py39_safe(self, rel_path):
        full_path = os.path.join(HERE, rel_path)
        with open(full_path, "r", encoding="utf-8") as fh:
            src = fh.read()
        tree = ast.parse(src, filename=full_path)
        has_future_ann = any(
            isinstance(n, ast.ImportFrom)
            and n.module == "__future__"
            and any(a.name == "annotations" for a in n.names)
            for n in tree.body
        )
        violations = []
        for node in ast.walk(tree):
            if hasattr(ast, "Match") and isinstance(node, ast.Match):
                violations.append("match/case (Py3.10+) at line %d" % node.lineno)
            if not has_future_ann and isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
                ann_nodes = []
                if node.returns is not None:
                    ann_nodes.append(node.returns)
                for a in node.args.args + node.args.kwonlyargs:
                    if getattr(a, "annotation", None) is not None:
                        ann_nodes.append(a.annotation)
                for an in ann_nodes:
                    for sub in ast.walk(an):
                        if isinstance(sub, ast.BinOp) and isinstance(sub.op, ast.BitOr):
                            violations.append("PEP 604 union annotation (Py3.10+) at line %d" % sub.lineno)
        self.assertEqual(violations, [], msg="Python 3.9 violations in %s: %r" % (rel_path, violations))

    def test_inclient_files_strictly_python27_stackless_compatible(self):
        for fname in ("evomu_inclient_driver.py", "evomu_inclient_helpers.py", "evomu_site.py"):
            self._assert_py27_safe(fname)

    def test_host_files_strictly_python39_compatible(self):
        for fname in (
            "run_journeys",
            "test_journey_depth.py",
            "test_evomu_inclient_driver_journeys.py",
            "test_run_journeys_isolation.py",
            "test_focus_and_live_polish.py",
        ):
            self._assert_py39_safe(fname)


class R1ContractRegressionTests(_BaseDepthTest):
    def test_r1_f01_and_f05_contracts_whole_stack_escrow_and_fail_closed_c2_telemetry(self):
        """F-01 + F-05: whole-stack escrow matches 5-unit stacks, 20-unit stacks fail, None C2 fails closed, C2 RPC errors propagate."""
        sess = _FakeSession()
        _DELETE_KEY = object()

        def run_contracts_case(mint_override_qty=None, c2_payload_override=None):
            c1_bal = [1000000.0]
            c1_stacks = {}
            escrowed_by_cid = {}
            slash_cmds = []
            next_iid = [500]
            created = iter([[801], [802], [803]])

            def fake_slash(_sm, cmd, **_kw):
                slash_cmds.append(cmd)
                parts = cmd.split()
                if parts[0] == "/createitem" and int(parts[1]) == 34:
                    next_iid[0] += 1
                    qty = int(mint_override_qty) if mint_override_qty is not None else int(parts[2])
                    c1_stacks[next_iid[0]] = qty
                    return {"itemID": next_iid[0]}
                return {"ok": True}

            def fake_create(ctype, *args):
                cid_list = next(created)
                total = 0
                for item_id, _ignored_qty in args[-1]:
                    total += c1_stacks.pop(int(item_id), 0)
                escrowed_by_cid[cid_list[0]] = total
                if ctype == 1:
                    c1_bal[0] -= 10000.0
                elif ctype == 2:
                    c1_bal[0] -= 110000.0
                elif ctype == 3:
                    c1_bal[0] -= 25000.0
                return cid_list

            def fake_ipc(payload):
                if payload.get("cmd") != "c2_process_contracts":
                    return {"ok": True}
                c1_bal[0] += 25000.0
                next_iid[0] += 1
                c1_stacks[next_iid[0]] = escrowed_by_cid.get(payload["c_cour"], 0)
                rep = {
                    "ok": True,
                    "c2_bal_before": 500000.0,
                    "c2_bal_after": 475000.0,
                    "c2_trit_before": 0,
                    "c2_trit_after": escrowed_by_cid.get(payload["c_ex"], 0),
                }
                if c2_payload_override is not None:
                    for k, v in c2_payload_override.items():
                        if v is _DELETE_KEY:
                            rep.pop(k, None)
                        else:
                            rep[k] = v
                return rep

            sm = _SimpleSM(
                {
                    "account": types.SimpleNamespace(GetCashBalance=lambda *_a: c1_bal[0]),
                    "invbroker": types.SimpleNamespace(
                        MachoBindObject=lambda *_a: (
                            None,
                            [{"itemID": iid, "typeID": 34, "quantity": q} for iid, q in c1_stacks.items()],
                        )
                    ),
                    "contractProxy": types.SimpleNamespace(CreateContract=fake_create),
                }
            )
            self._install_env(sess, sm)
            with mock.patch.object(drv, "_try_slash", side_effect=fake_slash):
                return drv._journey_contracts(
                    {"sm": sm, "ipc": _FakeIPC(handler=fake_ipc), "char_id": 90000001, "char2_id": 90000002}
                ), slash_cmds

        # 1. Exact 5-unit stacks pass under strict whole-stack escrow.
        (p_ok, m_ok), cmds = run_contracts_case()
        self.assertTrue(p_ok, msg="metrics=%r" % (m_ok,))
        self.assertEqual(cmds, ["/createitem 34 5", "/createitem 34 5", "/createitem 34 5"])
        self.assertEqual(m_ok["items_escrowed"], 15)
        self.assertEqual(m_ok["c1_courier_returned_qty"], 5)
        self.assertEqual(m_ok["c2_trit_delta"], 5)
        self.assertTrue(m_ok["c2_conservation_ok"])

        # 2. 20-unit stacks would escrow 60 under whole-stack semantics and fail closed.
        (p_20, m_20), _ = run_contracts_case(mint_override_qty=20)
        self.assertFalse(p_20)
        self.assertEqual(m_20["items_escrowed"], 60)
        self.assertEqual(m_20["c1_courier_returned_qty"], 20)
        self.assertEqual(m_20["c2_trit_delta"], 20)

        # 3. F-05: Missing/None/non-numeric C2 telemetry fields MUST fail closed (c2_conservation_ok=False).
        for missing_patch in (
            {"c2_trit_before": None},
            {"c2_trit_after": None},
            {"c2_bal_before": None},
            {"c2_bal_after": None},
            {"c2_trit_before": _DELETE_KEY},
            {"c2_bal_after": _DELETE_KEY},
            {"c2_trit_after": True},
            {"c2_bal_before": "not-a-number"},
        ):
            (p_none, m_none), _ = run_contracts_case(c2_payload_override=missing_patch)
            self.assertFalse(p_none, msg="must fail closed for %r" % (missing_patch,))
            self.assertFalse(m_none["c2_conservation_ok"])
            self.assertFalse(m_none["escrow_conserved"])

        # 4. F-05: IpcCoordinator._run_c2_cmd("c2_process_contracts") must propagate RPC failures (never swallow to None).
        rj = _load_run_journeys()
        coord = rj.IpcCoordinator.__new__(rj.IpcCoordinator)
        coord.char2_id = 90000002
        coord.sm2 = _SimpleSM(
            {
                "account": types.SimpleNamespace(
                    GetCashBalance=lambda *_a: (_ for _ in ()).throw(RuntimeError("account RPC failed"))
                ),
                "invbroker": types.SimpleNamespace(MachoBindObject=lambda *_a: (None, [])),
                "contractProxy": types.SimpleNamespace(
                    AcceptContract=lambda *_a: True,
                    PlaceBid=lambda *_a: True,
                    CompleteContract=lambda *_a: True,
                ),
            }
        )
        with self.assertRaises(RuntimeError) as acct_err:
            coord._run_c2_cmd("c2_process_contracts", {"c_ex": 1, "c_auc": 2, "c_cour": 3})
        self.assertIn("account RPC failed", str(acct_err.exception))

        coord.sm2 = _SimpleSM(
            {
                "account": types.SimpleNamespace(GetCashBalance=lambda *_a: 500000.0),
                "invbroker": types.SimpleNamespace(
                    MachoBindObject=lambda *_a: (_ for _ in ()).throw(RuntimeError("invbroker RPC failed"))
                ),
                "contractProxy": types.SimpleNamespace(
                    AcceptContract=lambda *_a: True,
                    PlaceBid=lambda *_a: True,
                    CompleteContract=lambda *_a: True,
                ),
            }
        )
        with self.assertRaises(RuntimeError) as inv_err:
            coord._run_c2_cmd("c2_process_contracts", {"c_ex": 1, "c_auc": 2, "c_cour": 3})
        self.assertIn("invbroker RPC failed", str(inv_err.exception))

        coord.sm2 = _SimpleSM(
            {
                "account": types.SimpleNamespace(GetCashBalance=lambda *_a: 500000.0),
                "invbroker": types.SimpleNamespace(MachoBindObject=lambda *_a: (None, None)),
                "contractProxy": types.SimpleNamespace(),
            }
        )
        with self.assertRaises(RuntimeError) as inv_none_err:
            coord._run_c2_cmd("c2_process_contracts", {"c_ex": 1, "c_auc": 2, "c_cour": 3})
        self.assertIn("returned None", str(inv_none_err.exception))

        coord.sm2 = _SimpleSM(
            {
                "account": types.SimpleNamespace(GetCashBalance=lambda *_a: None),
                "invbroker": types.SimpleNamespace(MachoBindObject=lambda *_a: (None, [])),
                "contractProxy": types.SimpleNamespace(),
            }
        )
        with self.assertRaises(RuntimeError) as nonnum_err:
            coord._run_c2_cmd("c2_process_contracts", {"c_ex": 1, "c_auc": 2, "c_cour": 3})
        self.assertIn("non-numeric", str(nonnum_err.exception))

    def test_r1_f03_sequential_skills_training_then_clones_with_strict_implant_slots(self):
        """F-03: running skills_training -> clones back-to-back must not hit ImplantSlotOccupied."""
        sess = _FakeSession(ship_id=100001, station_id=60003760)
        ipc = _FakeIPC()
        slot_by_type = {9899: 1, 9941: 2}
        ship_locations = {100001: 60003760, 100999: 60003760}
        brain = {3300: 5, 3301: 5, 3302: 5}
        free_sp = [0]
        attrs = {164: 19, 165: 20, 166: 20, 167: 20, 168: 20}
        active_implants = {}
        clones = {}
        time_last_jump = [None]
        hangar_items = []
        item_types = {}
        next_id = [8000]

        def fake_slash(_sm, cmd, **_kw):
            parts = cmd.split()
            if parts[0] == "/giveskill":
                tid, lvl = int(parts[1]), int(parts[2])
                if lvl == 0:
                    brain.pop(tid, None)
                else:
                    brain[tid] = lvl
                return {"ok": True}
            if parts[0] == "/createitem":
                next_id[0] += 1
                tid = int(parts[1])
                qty = int(parts[2]) if len(parts) > 2 else 1
                item_types[next_id[0]] = tid
                hangar_items.append({"itemID": next_id[0], "typeID": tid, "quantity": qty})
                return {"itemID": next_id[0], "typeID": tid}
            return {"ok": True}

        def inject_implant(iid):
            tid = item_types[iid]
            slot = slot_by_type[tid]
            if slot in active_implants:
                raise RuntimeError("ImplantSlotOccupied: slot %d" % slot)
            active_implants[slot] = {"itemID": iid, "typeID": tid, "implantness": slot}
            return True

        def destroy_implant(iid):
            for slot_k, row in list(active_implants.items()):
                if row["itemID"] == iid or row["typeID"] == iid:
                    active_implants.pop(slot_k, None)
                    return None
            raise RuntimeError("ImplantNotFound")

        def install_clone():
            next_id[0] += 1
            clones[next_id[0]] = {"station_id": sess.stationid, "implants": {}}
            return {"jumpCloneID": next_id[0]}

        def clone_jump(jcid):
            if sess.shipid != 100999:
                raise RuntimeError("MustBeInCapsule")
            jc = clones[jcid]
            same_station = jc["station_id"] == sess.stationid
            if not same_station and time_last_jump[0] is not None:
                raise RuntimeError("CloneJumpCooldownActive")
            old_station = sess.stationid
            dest_station = jc["station_id"]
            old_active = dict(active_implants)
            active_implants.clear()
            active_implants.update(jc["implants"])
            jc["implants"] = old_active
            jc["station_id"] = old_station
            sess.stationid = dest_station
            ship_locations[100999] = dest_station
            if not same_station:
                time_last_jump[0] = 133000000000000000
            return True

        def fake_leave_ship():
            if sess.shipid == 100999:
                raise RuntimeError("CannotEjectFromCapsule")
            ship_locations[sess.shipid] = sess.stationid
            sess.shipid = 100999
            ship_locations[100999] = sess.stationid
            return True

        def fake_ensure_home_ship(_sm, sid, **_kw):
            if ship_locations.get(sid) != sess.stationid:
                raise RuntimeError("ShipNotBoardable")
            sess.shipid = sid

        def fake_dock(_sm, st_id, **_kw):
            sess.stationid = st_id
            ship_locations[sess.shipid] = st_id

        bound_sk = types.SimpleNamespace(
            SaveSkillQueue=lambda *_a: True,
            GetSkillQueue=lambda: [(3301, 1), (3302, 1)],
            GetSkills=lambda: {k: {"skillLevel": v} for k, v in brain.items()},
        )
        sm = _SimpleSM(
            {
                "skillMgr2": types.SimpleNamespace(
                    PurchaseSkills=lambda tids: [brain.setdefault(int(t), 0) for t in tids] and list(tids),
                    MachoBindObject=lambda *_a: (bound_sk, None),
                    GetFreeSkillPoints=lambda: free_sp[0],
                    InjectSkillpoints=lambda _id: free_sp.__setitem__(0, free_sp[0] + 50000) or True,
                    GetSkillChangesForISIS=lambda: {"ok": True},
                    GetAttributes=lambda: dict(attrs),
                    RespecCharacter=lambda c, i, m, p, w: attrs.update({164: c, 165: i, 166: m, 167: p, 168: w}) or True,
                    GetImplants=lambda: dict(active_implants),
                ),
                "invbroker": types.SimpleNamespace(
                    MachoBindObject=lambda *_a: (None, list(hangar_items))
                ),
                "dogmaIM": types.SimpleNamespace(
                    InjectImplant=inject_implant,
                    DestroyImplant=destroy_implant,
                ),
                "jumpCloneSvc": types.SimpleNamespace(
                    InstallCloneInStation=install_clone,
                    GetCloneState=lambda: {
                        "clones": [{"jumpCloneID": cid, "locationID": inf["station_id"]} for cid, inf in clones.items()],
                        "implants": {cid: list(inf["implants"].values()) for cid, inf in clones.items()},
                        "timeLastJump": time_last_jump[0],
                    },
                    CloneJump=clone_jump,
                    DestroyInstalledClone=lambda cid: clones.pop(cid, None) is not None,
                ),
                "ship": types.SimpleNamespace(LeaveShip=fake_leave_ship),
                "home_station": types.SimpleNamespace(set_home_station=lambda *_a: True),
            },
            local_map={"shipTree": object()},
        )
        self._install_env(sess, sm)
        with mock.patch.object(drv, "_try_slash", side_effect=fake_slash), \
             mock.patch.object(drv, "_advance_clock", lambda *_a: brain.__setitem__(3301, 1)), \
             mock.patch.object(drv, "_ensure_home_ship", side_effect=fake_ensure_home_ship), \
             mock.patch.object(drv, "_undock_ship", lambda *_a, **_kw: setattr(sess, "stationid", None)), \
             mock.patch.object(drv, "_dock_station", side_effect=fake_dock), \
             mock.patch.object(drv, "_ensure_docked_jita", lambda *_a, **_kw: fake_dock(None, 60003760)), \
             mock.patch.object(drv, "_get_beyonce", lambda *_a, **_kw: types.SimpleNamespace()), \
             mock.patch.object(drv, "_warp_full", lambda *_a, **_kw: None), \
             mock.patch.object(drv, "_clear_session_timer", lambda *_a, **_kw: True), \
             mock.patch.object(drv, "_wait_session_attr", lambda *_a, **_kw: True):
            p_sk, m_sk = drv._journey_skills_training({"sm": sm, "ipc": ipc, "char_id": 90000001})
            self.assertTrue(p_sk, msg="skills_training failed: %r" % (m_sk,))
            self.assertEqual(active_implants, {})
            p_cl, m_cl = drv._journey_clones({"sm": sm, "ipc": ipc, "primary_ship_id": 100001})
            self.assertTrue(p_cl, msg="clones failed after skills_training: %r" % (m_cl,))
            self.assertEqual(active_implants, {})
            self.assertEqual(ship_locations[100001], 60003760)
            self.assertEqual(sess.shipid, 100001)
            self.assertEqual(sess.stationid, 60003760)

    def test_r2_bf02_unfit_helper_skips_auto_relocated_charges_avoiding_reinjection(self):
        """BF-02: if a charge is already in hangar (60003760), re-snapshotting inv_ship.List() skips Add and avoids HF-1483-01 re-injection."""
        items = {
            501: {"itemID": 501, "typeID": 484, "locationID": 100001, "flagID": 27},
            502: {"itemID": 502, "typeID": 178, "locationID": 60003760, "flagID": 4},  # already auto-relocated!
        }
        hangar_adds = []

        def inv_ship_list():
            return [dict(r) for r in items.values() if r["locationID"] == 100001]

        def inv_hangar_add(iid, a1_src_loc, flag=4):
            hangar_adds.append((iid, a1_src_loc, flag))
            rec = items[int(iid)]
            old_loc = rec["locationID"]
            # Real resolve_inv_target_location semantics: if old_loc != a1_src_loc, moves back onto a1_src_loc!
            target_loc = 60003760 if int(a1_src_loc) == old_loc and int(a1_src_loc) != 60003760 else int(a1_src_loc)
            rec["locationID"] = target_loc
            rec["flagID"] = int(flag)
            return True

        inv_ship = types.SimpleNamespace(List=inv_ship_list)
        inv_hangar = types.SimpleNamespace(Add=inv_hangar_add)
        dogma_ship = types.SimpleNamespace(TakeModuleOffline=lambda *_a: True)
        sm = _SimpleSM({"invbroker": types.SimpleNamespace(MachoBindObject=lambda *_a: (inv_ship, inv_ship_list()))})

        drv._unfit_ship_items_to_hangar(
            sm, inv_ship, inv_hangar, dogma_ship, 100001, charge_ids=(502,), module_ids=(501,)
        )
        # 502 was already in 60003760, so inv_hangar.Add must NEVER be called for 502; both items end in hangar (60003760, 4).
        self.assertEqual([c[0] for c in hangar_adds], [501])
        self.assertEqual((items[501]["locationID"], items[501]["flagID"]), (60003760, 4))
        self.assertEqual((items[502]["locationID"], items[502]["flagID"]), (60003760, 4))

    def test_r3_bf02_skill_queue_contains_matches_training_type_id_and_rejects_unrelated_keys(self):
        """BF-R3-02: real server skill_queue_rowset emits KeyVal(trainingTypeID=...) (jump_clone_names.rs:1292)."""
        # Real server KeyVal-style row and dict with trainingTypeID
        kv_row = types.SimpleNamespace(trainingTypeID=3301, trainingToLevel=1, queuePosition=0)
        self.assertTrue(drv._skill_queue_contains([kv_row], 3301))
        self.assertTrue(drv._skill_queue_contains([{"trainingTypeID": 3301, "trainingToLevel": 1}], 3301))
        self.assertFalse(drv._skill_queue_contains([kv_row], 3302))

        # Backwards-compatible fallback shapes
        self.assertTrue(drv._skill_queue_contains([{"skillTypeID": 3301}], 3301))
        self.assertTrue(drv._skill_queue_contains([{"typeID": 3301}], 3301))
        self.assertTrue(drv._skill_queue_contains([(3301, 1)], 3301))

        # Unrelated keys, booleans, and empty/None queues must be rejected
        self.assertFalse(drv._skill_queue_contains([{"itemID": 3301}], 3301))
        self.assertFalse(drv._skill_queue_contains([{"skillID": 3301}], 3301))
        self.assertFalse(drv._skill_queue_contains([types.SimpleNamespace(otherID=3301)], 3301))
        self.assertFalse(drv._skill_queue_contains([{"trainingTypeID": True}], 1))
        self.assertFalse(drv._skill_queue_contains([], 3301))
        self.assertFalse(drv._skill_queue_contains(None, 3301))


if __name__ == "__main__":
    unittest.main()
