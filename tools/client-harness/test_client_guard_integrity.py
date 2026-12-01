#!/usr/bin/env python3
"""Tests for client behaviour-guard hit recording, classification, ratchets, off switch, and telemetry (#1539)."""

import ast
import builtins
import contextlib
import importlib.machinery
import importlib.util
import json
import os
import re
import sys
import tempfile
import types
import unittest
from pathlib import Path
from unittest import mock

HARNESS_DIR = Path(__file__).resolve().parent
if str(HARNESS_DIR) not in sys.path:
    sys.path.insert(0, str(HARNESS_DIR))

_orig_builtin = sys.modules.get("__builtin__")
sys.modules["__builtin__"] = builtins
try:
    import evomu_site  # noqa: E402
finally:
    if _orig_builtin is not None:
        sys.modules["__builtin__"] = _orig_builtin
    else:
        sys.modules.pop("__builtin__", None)

import guard_registry  # noqa: E402
import playtester  # noqa: E402


def _load_py2_harness_module(filename, stub_helpers=False):
    """Load a client-side Python 2.7 harness module under Python 3 with temporary stubs."""
    mod_path = HARNESS_DIR / filename
    orig_builtin = sys.modules.get("__builtin__")
    orig_helpers = sys.modules.get("evomu_inclient_helpers")
    sys.modules["__builtin__"] = builtins
    if stub_helpers and orig_helpers is None:
        sys.modules["evomu_inclient_helpers"] = types.ModuleType("evomu_inclient_helpers")
    try:
        spec = importlib.util.spec_from_file_location(
            f"_test_guard_{mod_path.stem}", str(mod_path)
        )
        mod = importlib.util.module_from_spec(spec)
        assert spec is not None and spec.loader is not None
        mod.__dict__.setdefault("unicode", str)
        mod.__dict__.setdefault("basestring", str)
        spec.loader.exec_module(mod)
        return mod
    finally:
        if orig_builtin is not None:
            sys.modules["__builtin__"] = orig_builtin
        else:
            sys.modules.pop("__builtin__", None)
        if stub_helpers and orig_helpers is None:
            sys.modules.pop("evomu_inclient_helpers", None)
        elif orig_helpers is not None:
            sys.modules["evomu_inclient_helpers"] = orig_helpers


def _load_run_journeys_module():
    path = HARNESS_DIR / "run_journeys"
    loader = importlib.machinery.SourceFileLoader("run_journeys_guard_test", str(path))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


class _DummyUserError(Exception):
    def __init__(self, msg, info=None):
        super().__init__(msg, info or {})
        self.msg = msg
        self.dict = dict(info or {})


def _make_fake_session(
    *,
    stationid=None,
    structureid=None,
    solarsystemid=None,
    solarsystemid2=30000142,
    shipid=None,
    charid=90000001,
    mutating=False,
):
    return types.SimpleNamespace(
        stationid=stationid,
        structureid=structureid,
        solarsystemid=solarsystemid,
        solarsystemid2=solarsystemid2,
        shipid=shipid,
        charid=charid,
        corpid=1000009,
        warfactionid=None,
        mutating=mutating,
    )


def _make_fake_sm(services=None):
    svc_map = dict(services or {})
    return types.SimpleNamespace(
        services=svc_map,
        IsServiceRunning=lambda name: name in svc_map,
        GetService=lambda name: svc_map.get(name),
    )


@contextlib.contextmanager
def _isolated_evomu_site_env(*, env_overrides=None, session_obj=None, sm_obj=None, eve_obj=None):
    """Isolate evomu_site global state, sys.modules, builtins, and env for guard tests."""
    saved_modules = sys.modules.copy()
    saved_targets = set(evomu_site._HOOKED_CAMERA_GUARD_TARGETS)
    saved_log_targets = set(evomu_site._HOOKED_TARGETS)
    saved_hooked_lm = evomu_site._HOOKED_LOGMODULE
    saved_xmpp_prefs = evomu_site._HOOKED_XMPP_PREFS
    saved_xmpp_port = evomu_site._HOOKED_XMPP_PORT
    saved_cdn = evomu_site._HOOKED_FLATBUFFER_CDN
    saved_fsd = evomu_site._HOOKED_TYPELIST_PRELOAD
    saved_driver_scheduled = evomu_site._DRIVER_SCHEDULED
    saved_meta_installed = evomu_site._META_HOOK_INSTALLED
    saved_excepthook = sys.excepthook

    builtin_sentinel = object()
    saved_builtins = {
        attr: getattr(builtins, attr, builtin_sentinel)
        for attr in ("session", "sm", "eve", "prefs")
    }
    saved_env = os.environ.copy()

    try:
        evomu_site._HOOKED_CAMERA_GUARD_TARGETS.clear()
        evomu_site._HOOKED_TARGETS.clear()
        evomu_site._HOOKED_LOGMODULE = False
        evomu_site._HOOKED_XMPP_PREFS = False
        evomu_site._HOOKED_XMPP_PORT = False
        evomu_site._HOOKED_FLATBUFFER_CDN = False
        evomu_site._HOOKED_TYPELIST_PRELOAD = False
        evomu_site._DRIVER_SCHEDULED = False
        evomu_site.reset_guard_hits()

        if env_overrides:
            for k, v in env_overrides.items():
                if v is None:
                    os.environ.pop(k, None)
                else:
                    os.environ[k] = str(v)

        if session_obj is not None:
            builtins.session = session_obj
        if sm_obj is not None:
            builtins.sm = sm_obj
        if eve_obj is not None:
            builtins.eve = eve_obj

        yield
    finally:
        for mod_name in list(sys.modules.keys()):
            if mod_name not in saved_modules:
                sys.modules.pop(mod_name, None)
        sys.modules.update(saved_modules)

        evomu_site._HOOKED_CAMERA_GUARD_TARGETS.clear()
        evomu_site._HOOKED_CAMERA_GUARD_TARGETS.update(saved_targets)
        evomu_site._HOOKED_TARGETS.clear()
        evomu_site._HOOKED_TARGETS.update(saved_log_targets)
        evomu_site._HOOKED_LOGMODULE = saved_hooked_lm
        evomu_site._HOOKED_XMPP_PREFS = saved_xmpp_prefs
        evomu_site._HOOKED_XMPP_PORT = saved_xmpp_port
        evomu_site._HOOKED_FLATBUFFER_CDN = saved_cdn
        evomu_site._HOOKED_TYPELIST_PRELOAD = saved_fsd
        evomu_site._DRIVER_SCHEDULED = saved_driver_scheduled
        evomu_site._META_HOOK_INSTALLED = saved_meta_installed
        sys.excepthook = saved_excepthook
        evomu_site.reset_guard_hits()

        for attr, orig_val in saved_builtins.items():
            if orig_val is builtin_sentinel:
                if hasattr(builtins, attr):
                    delattr(builtins, attr)
            else:
                setattr(builtins, attr, orig_val)

        os.environ.clear()
        os.environ.update(saved_env)


def _register_fake_module(name, **attrs):
    mod = types.ModuleType(name)
    for k, v in attrs.items():
        setattr(mod, k, v)
    sys.modules[name] = mod
    return mod


class TestGuardRegistryAndRatchets(unittest.TestCase):
    """Verify guard registry structure, Markdown/evomu_site parity, Py2.7 compat, and ratchets."""

    def test_registry_invariants_and_client_only_governance(self):
        guards = guard_registry.BEHAVIOUR_GUARDS
        self.assertGreater(len(guards), 0)
        self.assertLessEqual(len(guards), guard_registry.MAX_BEHAVIOUR_GUARDS)
        self.assertEqual(len(guards), 15)

        seen_ids = set()
        seen_installers = set()
        approved_client_only = []
        for entry in guards:
            gid = entry["id"]
            inst = entry["installer"]
            cls_name = entry["classification"]
            self.assertNotIn(gid, seen_ids)
            self.assertNotIn(inst, seen_installers)
            seen_ids.add(gid)
            seen_installers.add(inst)
            self.assertIn(cls_name, guard_registry.VALID_CLASSIFICATIONS)
            self.assertTrue(entry["targets"], f"{gid} missing targets")

            if cls_name == guard_registry.CLASSIFICATION_SERVER_CAUSED:
                self.assertIsInstance(entry.get("open_issue"), int)
                self.assertGreater(entry["open_issue"], 0)
                self.assertFalse(entry["owner_approved"])
                self.assertFalse(guard_registry.is_approved_client_only(gid))
            else:
                case_txt = str(entry.get("client_only_case") or "").strip()
                self.assertTrue(case_txt, f"client-only guard {gid} missing written case")
                self.assertTrue(entry.get("owner_approved"), f"client-only guard {gid} lacks approval")
                self.assertTrue(guard_registry.is_approved_client_only(gid))
                approved_client_only.append(gid)

        # Today zero guards have client-only approval (#1539).
        self.assertEqual(approved_client_only, [])

    def test_registry_markdown_and_evomu_site_parity(self):
        md_text = (HARNESS_DIR / "CLIENT_GUARDS.md").read_text(encoding="utf-8")
        rows = []
        for line in md_text.splitlines():
            s = line.strip()
            if not s.startswith("| `"):
                continue
            cells = [c.strip().strip("`") for c in s.strip("|").split("|")]
            if len(cells) >= 8:
                rows.append(cells)

        self.assertEqual(len(rows), len(guard_registry.BEHAVIOUR_GUARDS))
        by_id = dict(guard_registry.BEHAVIOUR_GUARDS_BY_ID)
        targets_by_id = {}
        for cells in rows:
            gid, installer, classification, open_issue_cell, named_cell, fix_cell, approved_cell, targets_cell = cells[:8]
            self.assertIn(gid, by_id)
            spec = by_id[gid]
            self.assertEqual(installer, spec["installer"])
            self.assertEqual(classification, spec["classification"])
            self.assertEqual(open_issue_cell, f"#{spec['open_issue']}")
            expected_named = ", ".join(f"#{n}" for n in spec["named_issues"])
            self.assertEqual(named_cell, expected_named)
            self.assertEqual(fix_cell, spec["server_fix_status"])
            self.assertEqual(approved_cell, "yes" if spec["owner_approved"] else "no")
            targets_by_id[gid] = targets_cell

        site_src = (HARNESS_DIR / "evomu_site.py").read_text(encoding="utf-8")
        self.assertNotIn("SensorSuiteHandler", site_src)
        self.assertNotIn("SensorSuiteHandler", md_text)

        site_ast = ast.parse(site_src)
        defined_fns = {
            node.name for node in site_ast.body if isinstance(node, ast.FunctionDef)
        }
        registry_installers = {g["installer"] for g in guard_registry.BEHAVIOUR_GUARDS}
        out_of_scope = set(guard_registry.OUT_OF_SCOPE_ADAPTERS)

        for inst in registry_installers:
            self.assertIn(inst, defined_fns)

        # Every _install_*_guard in evomu_site.py must either be registered or explicitly out of scope.
        site_guard_installers = {
            name for name in defined_fns
            if name.startswith("_install_") and name.endswith("_guard")
        }
        self.assertEqual(
            site_guard_installers - out_of_scope - {"_install_cls_method_guard"},
            registry_installers,
        )

        # Every guard ID named in evomu_site._EvomuMetaHook must exist in guard_registry.
        referenced_ids = set(
            re.findall(r'_is_guard_enabled\(\s*["\']([a-z0-9_]+)["\']', site_src)
        ) | set(
            re.findall(r'_record_guard_hit\(\s*["\']([a-z0-9_]+)["\']', site_src)
        )
        self.assertEqual(referenced_ids, set(by_id.keys()))

        # Cross-check guard_registry targets 1:1 against evomu_site.py and CLIENT_GUARDS.md.
        summarized_method_guards = {
            "camera_dock_guard",
            "inventory_transition_guard",
            "fitting_active_ship_guard",
            "skill_plan_panel_signal_guard",
        }
        for gid, spec in by_id.items():
            targets = list(spec.get("targets") or ())
            self.assertTrue(targets, f"{gid} missing targets")
            self.assertEqual(len(targets), len(set(targets)), f"Duplicate targets in {gid}")
            md_targets_cell = targets_by_id[gid]
            for tgt in targets:
                self.assertIn(".", tgt)
                cls_name, meth_name = tgt.split(".", 1)
                self.assertIn(cls_name, site_src, f"{gid} target class {cls_name} missing in evomu_site.py")
                self.assertIn(meth_name, site_src, f"{gid} target method {meth_name} missing in evomu_site.py")
                self.assertIn(cls_name, md_targets_cell, f"{gid} class {cls_name} missing in CLIENT_GUARDS.md")
                if gid not in summarized_method_guards:
                    self.assertIn(meth_name, md_targets_cell, f"{gid} method {meth_name} missing in CLIENT_GUARDS.md")

        static_hit_aliases = {
            ("fitting_active_ship_guard", "WarningIconCont.__UpdateIcon_thread"):
                "WarningIconCont._WarningIconCont__UpdateIcon_thread",
            ("skill_plan_panel_signal_guard", "SkillPlanPanel._migrate_skill_plan_signal_slots"):
                "SkillPlanPanel.Close",
        }
        for gid, fn_label in re.findall(
            r'_record_guard_hit\(\s*["\']([a-z0-9_]+)["\']\s*,\s*["\']([^"\']+)["\']',
            site_src,
        ):
            if "." in fn_label:
                mapped = static_hit_aliases.get((gid, fn_label), fn_label)
                self.assertIn(
                    mapped,
                    by_id[gid]["targets"],
                    f"Hit label {fn_label!r} in evomu_site.py missing from {gid} targets",
                )

    def test_benign_user_error_markers_monotonic_ratchet(self):
        markers = playtester.PlaytesterBugOracle.BENIGN_USER_ERROR_MARKERS
        self.assertLessEqual(
            len(markers),
            guard_registry.MAX_BENIGN_USER_ERROR_MARKERS,
            f"BENIGN_USER_ERROR_MARKERS grew above {guard_registry.MAX_BENIGN_USER_ERROR_MARKERS}: {len(markers)}",
        )
        self.assertEqual(len(markers), len(set(markers)))
        self.assertTrue(all(isinstance(m, str) and m.strip() for m in markers))

    def test_client_modules_python27_syntax_compatible(self):
        disallowed_types = (
            ast.JoinedStr,
            ast.AnnAssign,
            ast.Nonlocal,
            ast.YieldFrom,
            ast.AsyncFunctionDef,
            ast.AsyncFor,
            ast.AsyncWith,
            ast.Await,
        )
        # Note: Python 2.7 does support DictComp/SetComp (added in 2.7), only 3.0+ syntax like f-strings,
        # type annotations, kwonly args, yield from, nonlocal, and async/await is disallowed.
        for filename in (
            "guard_registry.py",
            "evomu_site.py",
            "evomu_playtester_hook.py",
            "evomu_inclient_driver.py",
        ):
            path = HARNESS_DIR / filename
            tree = ast.parse(path.read_text(encoding="utf-8"), filename=str(path))
            for node in ast.walk(tree):
                self.assertNotIsInstance(
                    node,
                    disallowed_types,
                    f"Python 3-only syntax {type(node).__name__} found in {filename}:{getattr(node, 'lineno', '?')}",
                )
                if isinstance(node, ast.FunctionDef):
                    self.assertIsNone(
                        node.returns,
                        f"Return annotation found in {filename}:{node.lineno}",
                    )
                    self.assertFalse(
                        node.args.kwonlyargs,
                        f"Keyword-only args found in {filename}:{node.lineno}",
                    )
                if isinstance(node, ast.arg):
                    self.assertIsNone(
                        node.annotation,
                        f"Arg annotation found in {filename}",
                    )


class TestAllFifteenGuardsHitRecording(unittest.TestCase):
    """Exercise every behaviour guard wrapper's skip/catch/fallback/filter/sanitize paths."""

    def _assert_new_hit(self, prev_seq, expected_guard, expected_fn_substr, expected_reason_substr):
        hits = evomu_site.get_guard_hits(since_seq=prev_seq)
        matching = [
            h for h in hits
            if h.get("guard") == expected_guard
            and expected_fn_substr in str(h.get("function") or "")
            and expected_reason_substr in str(h.get("reason") or "")
        ]
        self.assertTrue(
            matching,
            f"Expected hit ({expected_guard}, {expected_fn_substr!r}, {expected_reason_substr!r}); got {hits!r}",
        )
        for h in hits:
            self.assertEqual(set(h.keys()), {"seq", "guard", "function", "reason", "time"})
            self.assertGreater(h["seq"], prev_seq)
        return evomu_site.get_guard_hit_seq()

    def test_1_camera_dock_guard_paths(self):
        cam = types.SimpleNamespace(isActive=True)
        deactivated = []
        scene_mgr = types.SimpleNamespace(
            GetActivePrimaryCamera=lambda: cam,
            DeactivateFISCamera=lambda: deactivated.append(True),
        )
        sess = _make_fake_session(stationid=None, structureid=None, solarsystemid=30000142)

        class FakeViewInfo:
            def __init__(self, name, vtype):
                self.name = name
                self._vtype = vtype

            def GetViewType(self):
                return self._vtype

        class FakeViewStateSvc:
            def __init__(self):
                self.primaryInfo = FakeViewInfo("inflight", 1)
                self.activeViewInfo = FakeViewInfo("map", 2)

            def _OpenView(self, viewInfo, reopen=False, cameraID=None, **kwargs):
                return "opened"

            def ActivateView(self, *args, **kwargs):
                return "activated"

        class FakeCamera:
            def GetZoomToPoint(self):
                return getattr(self, "_zoom_pt", (0.0, 0.0, 0.0))

            def GetLookAtDirectionWithOffset(self):
                return getattr(self, "_raw_dir", (0.0, 0.0, -1.0))

            def GetLookAtDirection(self):
                return getattr(self, "_raw_dir", (0.0, 0.0, -1.0))

        class FakeTacticalCamera:
            def OnActivated(self, **kwargs):
                return "on_act"

            def OnDeactivated(self):
                self._eyePosition = [float("nan"), 0.0, 0.0]
                return "on_deact"

            def _GetNewDirection(self, direction):
                return getattr(self, "_dir_res", (0.0, 0.0, -1.0))

            def _ResetEyeAndAtPosition(self, eyePos0, atPos0, distance, animate=True, duration=None):
                return (eyePos0, atPos0, animate)

            def SetAtPosToFixedDistance(self):
                return "fixed"

            def SetAppropriateAtPositionForRotation(self, atPos):
                return atPos

        class FakeMichelle:
            def __init__(self, bp=None):
                self._Michelle__bp = bp

            def GetBallsAndSlimItems(self):
                mode = getattr(self, "_mode", "ok")
                if mode == "typeerror":
                    raise TypeError("'NoneType' object is not iterable")
                if mode == "none":
                    return None
                return [1]

        class FakeArrivalSvc:
            def __init__(self):
                self.tracked_slim_item = "slim"

            def on_warp_finished(self):
                if getattr(self, "_raise_te", False):
                    raise TypeError("'NoneType' object is not subscriptable")
                return "arrived"

            def get_nearest_celestial_to_player(self):
                return "celestial"

        arrival_svc_inst = FakeArrivalSvc()
        arrival_svc_inst.on_warp_finished = lambda: FakeArrivalSvc.on_warp_finished(arrival_svc_inst)
        sm = _make_fake_sm({
            "sceneManager": scene_mgr,
            "michelle": FakeMichelle(bp="bp"),
            "locationArrivalIndicationSvc": arrival_svc_inst,
        })

        with _isolated_evomu_site_env(
            env_overrides={guard_registry.DISABLE_SERVER_GUARDS_ENV: "0"},
            session_obj=sess,
            sm_obj=sm,
        ):
            vss_mod = _register_fake_module(
                "eve.client.script.ui.services.viewStateSvc",
                ViewType=types.SimpleNamespace(Primary=1, Secondary=2),
                ViewStateSvc=FakeViewStateSvc,
            )
            _register_fake_module("eve.client.script.ui.camera.baseCamera", Camera=FakeCamera)
            _register_fake_module("eve.client.script.ui.camera.tacticalCamera", TacticalCamera=FakeTacticalCamera)
            _register_fake_module("eve.client.script.remote.michelle", Michelle=FakeMichelle)

            class FakeLocationArrivalIndicationService(FakeArrivalSvc):
                pass

            def mod_nearest():
                if getattr(sess, "_raise_mod_te", False):
                    raise TypeError("'NoneType' has no attribute")
                return "near"

            _register_fake_module(
                "mining.client.location_arrival_indication_service",
                LocationArrivalIndicationService=FakeLocationArrivalIndicationService,
                get_nearest_celestial_to_player=mod_nearest,
            )

            evomu_site._install_camera_dock_guard()

            seq = evomu_site.get_guard_hit_seq()
            vss = vss_mod.ViewStateSvc()
            vss._OpenView(FakeViewInfo("hangar", 1))
            seq = self._assert_new_hit(seq, "camera_dock_guard", "ViewStateSvc._OpenView", "deactivate_fis_camera_on_dock")
            self.assertEqual(deactivated, [True])

            base_cam = FakeCamera()
            base_cam._atPosition = [float("nan"), 0.0, 0.0]
            base_cam.GetLookAtDirectionWithOffset()
            seq = self._assert_new_hit(seq, "camera_dock_guard", "Camera.GetLookAtDirectionWithOffset", "sanitized_camera_state")

            base_cam._eyePosition = [0.0, 500.0, 1000.0]
            base_cam._raw_dir = (float("inf"), 0.0, 0.0)
            base_cam.GetLookAtDirectionWithOffset()
            seq = self._assert_new_hit(seq, "camera_dock_guard", "Camera.GetLookAtDirectionWithOffset", "non_finite_direction_result")

            base_cam._zoom_pt = (float("nan"), 0.0, 0.0)
            base_cam.GetLookAtDirection()
            seq = self._assert_new_hit(seq, "camera_dock_guard", "Camera.GetLookAtDirection", "non_finite_camera_coords")
            base_cam._zoom_pt = (0.0, 0.0, 0.0)
            base_cam.GetLookAtDirection()
            seq = self._assert_new_hit(seq, "camera_dock_guard", "Camera.GetLookAtDirection", "non_finite_direction_result")
            base_cam._raw_dir = (0.0, 0.0, -1.0)
            base_cam._atPosition = [float("nan"), 0.0, 0.0]
            base_cam.GetLookAtDirection()
            seq = self._assert_new_hit(seq, "camera_dock_guard", "Camera.GetLookAtDirection", "sanitized_camera_state")

            tac = FakeTacticalCamera()
            tac._atPosition = [float("nan"), 0.0, 0.0]
            tac.OnActivated()
            seq = self._assert_new_hit(seq, "camera_dock_guard", "TacticalCamera.OnActivated", "sanitized_camera_state")
            tac.OnDeactivated()
            seq = self._assert_new_hit(seq, "camera_dock_guard", "TacticalCamera.OnDeactivated", "sanitized_camera_state")
            tac._GetNewDirection((float("nan"), 0.0, 0.0))
            seq = self._assert_new_hit(seq, "camera_dock_guard", "TacticalCamera._GetNewDirection", "non_finite_direction_arg")
            tac._dir_res = (float("nan"), 0.0, 0.0)
            tac._GetNewDirection((0.0, 0.0, -1.0))
            seq = self._assert_new_hit(seq, "camera_dock_guard", "TacticalCamera._GetNewDirection", "non_finite_direction_result")
            tac._ResetEyeAndAtPosition((0.0, 0.0, 0.0), (0.0, 0.0, 0.0), 100.0)
            seq = self._assert_new_hit(seq, "camera_dock_guard", "TacticalCamera._ResetEyeAndAtPosition", "sanitized_eye_at_pos")
            tac._eyePosition = [0.0, 0.0, 0.0]
            tac._atPosition = [0.0, 0.0, 0.0]
            tac.SetAtPosToFixedDistance()
            seq = self._assert_new_hit(seq, "camera_dock_guard", "TacticalCamera.SetAtPosToFixedDistance", "sanitized_camera_state")
            tac.SetAppropriateAtPositionForRotation((float("inf"), 0.0, 0.0))
            seq = self._assert_new_hit(seq, "camera_dock_guard", "TacticalCamera.SetAppropriateAtPositionForRotation", "sanitized_at_pos")

            mich_no_bp = FakeMichelle(bp=None)
            self.assertEqual(mich_no_bp.GetBallsAndSlimItems(), [])
            seq = self._assert_new_hit(seq, "camera_dock_guard", "Michelle.GetBallsAndSlimItems", "ballpark_missing")
            mich_bp = FakeMichelle(bp="bp")
            mich_bp._mode = "typeerror"
            self.assertEqual(mich_bp.GetBallsAndSlimItems(), [])
            seq = self._assert_new_hit(seq, "camera_dock_guard", "Michelle.GetBallsAndSlimItems", "caught:TypeError:")
            mich_bp._mode = "none"
            self.assertEqual(mich_bp.GetBallsAndSlimItems(), [])
            seq = self._assert_new_hit(seq, "camera_dock_guard", "Michelle.GetBallsAndSlimItems", "none_result_coerced_to_empty")

            arr_cls = sys.modules["mining.client.location_arrival_indication_service"].LocationArrivalIndicationService
            arr = arr_cls()
            arr._raise_te = True
            arr.on_warp_finished()
            seq = self._assert_new_hit(seq, "camera_dock_guard", "LocationArrivalIndicationService.on_warp_finished", "caught:TypeError:")
            sess._raise_mod_te = True
            sys.modules["mining.client.location_arrival_indication_service"].get_nearest_celestial_to_player()
            seq = self._assert_new_hit(seq, "camera_dock_guard", "LocationArrival.get_nearest_celestial_to_player", "caught:TypeError:")

            arrival_svc_inst._raise_te = True
            arrival_svc_inst.on_warp_finished()
            seq = self._assert_new_hit(seq, "camera_dock_guard", "FakeArrivalSvc.on_warp_finished", "caught:TypeError:")

            sess.stationid = 60003760
            arr.on_warp_finished()
            seq = self._assert_new_hit(seq, "camera_dock_guard", "LocationArrivalIndicationService.on_warp_finished", "docked_or_ballpark_missing")
            sys.modules["mining.client.location_arrival_indication_service"].get_nearest_celestial_to_player()
            seq = self._assert_new_hit(seq, "camera_dock_guard", "LocationArrival.get_nearest_celestial_to_player", "docked_or_ballpark_missing")
            arrival_svc_inst.on_warp_finished()
            self._assert_new_hit(seq, "camera_dock_guard", "FakeArrivalSvc.on_warp_finished", "docked_or_ballpark_missing")

    def test_2_base_space_camera_guard_paths(self):
        class FakeBaseSpaceCamera:
            def ResetAnchorPos(self):
                return "reset"

            def UpdateAnchorOffset(self):
                mode = getattr(self, "_mode", "ok")
                if mode == "poison_and_raise":
                    self._anchorOffset = [float("nan"), 0.0, 0.0]
                    raise RuntimeError("poison offset")
                if mode == "post_poison":
                    self._anchorOffset = [1e35, 0.0, 0.0]
                return "updated"

            def GetTrackPosition(self, *args, **kwargs):
                return getattr(self, "_track_res", (1.0, 2.0, 3.0))

        with _isolated_evomu_site_env(env_overrides={guard_registry.DISABLE_SERVER_GUARDS_ENV: "0"}):
            _register_fake_module(
                "eve.client.script.ui.camera.baseSpaceCamera",
                BaseSpaceCamera=FakeBaseSpaceCamera,
                GetBallPosition=lambda ball: getattr(ball, "pos", (0.0, 0.0, 0.0)),
            )
            self.assertTrue(evomu_site._install_base_space_camera_guard())
            cam = FakeBaseSpaceCamera()
            seq = evomu_site.get_guard_hit_seq()

            cam._anchorOffset = [float("nan"), 0.0, 0.0]
            cam.ResetAnchorPos()
            seq = self._assert_new_hit(seq, "base_space_camera_guard", "BaseSpaceCamera.ResetAnchorPos", "cleared_non_finite_anchor_state")

            cam._anchorBall = types.SimpleNamespace(ballpark=None)
            cam.UpdateAnchorOffset()
            seq = self._assert_new_hit(seq, "base_space_camera_guard", "BaseSpaceCamera.UpdateAnchorOffset", "cleared_stale_anchor_ball")

            cam._anchorBall = None
            cam._mode = "poison_and_raise"
            cam.UpdateAnchorOffset()
            seq = self._assert_new_hit(seq, "base_space_camera_guard", "BaseSpaceCamera.UpdateAnchorOffset", "caught:poison offset")

            cam._mode = "post_poison"
            cam.UpdateAnchorOffset()
            seq = self._assert_new_hit(seq, "base_space_camera_guard", "BaseSpaceCamera.UpdateAnchorOffset", "sanitized_post_anchor_state")

            cam._mode = "ok"
            cam._track_res = (float("inf"), 0.0, 0.0)
            self.assertEqual(cam.GetTrackPosition(), (0.0, 0.0, 0.0))
            seq = self._assert_new_hit(seq, "base_space_camera_guard", "BaseSpaceCamera.GetTrackPosition", "non_finite_track_position")

            cam._track_res = (1.0, 2.0, 3.0)
            cam._anchorOffset = [float("nan"), 0.0, 0.0]
            self.assertEqual(cam.GetTrackPosition(), (1.0, 2.0, 3.0))
            self._assert_new_hit(seq, "base_space_camera_guard", "BaseSpaceCamera.GetTrackPosition", "sanitized_pre_anchor_state")

    def test_3_and_4_hangar_transition_and_view_teardown_guards(self):
        sess = _make_fake_session(stationid=60003760, shipid=101)

        class BaseTrans:
            def StartTransition(self, fromView, toView):
                return "base_start"

            def EndTransition(self, fromView, toView):
                return "base_end"

        class HangarToHangarTransition(BaseTrans):
            def StartTransition(self, fromView, toView):
                if getattr(self, "_undock_during", False):
                    sess.stationid = None
                    raise RuntimeError("mid-fade undock")
                return "start"

            def EndTransition(self, fromView, toView):
                return "end"

        class FakeHangarView:
            def __init__(self):
                self.shipBehaviour = types.SimpleNamespace(
                    playerShipItemID=101,
                    smallDocks=[],
                    bigDocks=[],
                    SetAnchorPoint=lambda m, s: self.shipBehaviour.smallDocks.append("dock0"),
                )
                self.activeHangarScene = "scene"
                self.activeHangarModel = "hmodel"
                self.activeShipModel = "smodel"
                self._fade_called = 0

            def _FadeFromBlackHandler(self, duration, sleep):
                self._fade_called += 1

            def ClearScene(self):
                if getattr(self, "_raise_none_clear", False):
                    raise AttributeError("'NoneType' object has no attribute 'ClearRefs'")
                return "cleared"

            def ReplaceExistingShipModel(self, *args, **kwargs):
                mode = getattr(self, "_replace_mode", "ok")
                if mode == "stale_mid_call":
                    self._evomu_hangar_gen = getattr(self, "_evomu_hangar_gen", 0) + 1
                    self._ReplaceExistingShipModelModular(*args, **kwargs)
                if mode == "stale_attr_err":
                    self._evomu_hangar_gen = getattr(self, "_evomu_hangar_gen", 0) + 1
                    raise AttributeError("scene gone")
                return "replaced"

            def _ReplaceExistingShipModelModular(self, *args, **kwargs):
                if getattr(self, "_clear_ship_model", False):
                    self.activeShipModel = None
                return "mod_replaced"

            def UnloadView(self):
                return "unloaded"

            def RemoveAllShipsFromScene(self):
                return "removed"

            def AddModelToScene(self):
                mode = getattr(self, "_add_mode", "ok")
                if mode == "stale_attr":
                    self._evomu_hangar_gen = getattr(self, "_evomu_hangar_gen", 0) + 1
                    raise AttributeError("missing rig")
                if mode == "stale_after":
                    self._evomu_hangar_gen = getattr(self, "_evomu_hangar_gen", 0) + 1
                return "added"

            def GetShipItemFromHangar(self):
                if getattr(self, "_undock_inside", False):
                    sess.stationid = None
                    raise RuntimeError("undocked inside call")
                return "ship_item"

            def OnActiveShipSkinChange(self, itemID):
                return f"skin:{itemID}"

            def ReloadView(self):
                return "reloaded"

            def PlayDockSequence(self):
                return "dock_seq"

            def PlaySwitchShipSequence(self):
                return "switch_seq"

            def PlayUpdateShipSequence(self):
                return "update_seq"

            def _SetUpLightingRig(self):
                return "lights"

            def ConfigureVFXMultiEffect(self):
                return "vfx"

            def SetUpModels(self):
                return "models"

            def LoadAndSetupScene(self):
                return "scene_loaded"

            def LoadView(self):
                return "view_loaded"

            def LoadCamera(self):
                return "cam_loaded"

            def ProcessActiveShipChanged(self):
                return "ship_changed"

        with _isolated_evomu_site_env(
            env_overrides={guard_registry.DISABLE_SERVER_GUARDS_ENV: "0"},
            session_obj=sess,
        ):
            _register_fake_module(
                "eve.client.script.ui.view.transitions",
                Transition=BaseTrans,
                HangarToHangarTransition=HangarToHangarTransition,
            )
            _register_fake_module(
                "eve.client.script.ui.view.hangarView",
                HangarView=FakeHangarView,
                REPLACE_UPDATE=1,
            )
            self.assertTrue(evomu_site._install_hangar_transition_guard())
            self.assertTrue(evomu_site._install_hangar_view_teardown_guard())

            seq = evomu_site.get_guard_hit_seq()
            tr = HangarToHangarTransition()
            tr.fadeLayer = types.SimpleNamespace(Close=lambda: None)
            tr._undock_during = True
            tr.StartTransition("h1", "h2")
            seq = self._assert_new_hit(seq, "hangar_transition_guard", "HangarToHangarTransition.StartTransition", "caught:mid-fade undock")
            tr.EndTransition("h1", "h2")
            seq = self._assert_new_hit(seq, "hangar_transition_guard", "HangarToHangarTransition.EndTransition", "aborted_or_undocked")
            tr.StartTransition("h1", "h2")
            seq = self._assert_new_hit(seq, "hangar_transition_guard", "HangarToHangarTransition.StartTransition", "session_undocked")

            sess.stationid = 60003760
            hv = FakeHangarView()
            hv._raise_none_clear = True
            hv.ClearScene()
            seq = self._assert_new_hit(seq, "hangar_view_teardown_guard", "HangarView.ClearScene", "caught:AttributeError:")

            hv._replace_mode = "stale_mid_call"
            hv.ReplaceExistingShipModel(1)
            seq = self._assert_new_hit(seq, "hangar_view_teardown_guard", "HangarView.ReplaceExistingShipModel", "caught:_HangarViewTornDown")

            hv._replace_mode = "stale_attr_err"
            hv.ReplaceExistingShipModel(1)
            seq = self._assert_new_hit(seq, "hangar_view_teardown_guard", "HangarView.ReplaceExistingShipModel", "caught:AttributeError:")

            hv.activeHangarScene = None
            hv.ReplaceExistingShipModel(1)
            seq = self._assert_new_hit(seq, "hangar_view_teardown_guard", "HangarView.ReplaceExistingShipModel", "hangar_view_torn_down")
            hv.PlayDockSequence()
            seq = self._assert_new_hit(seq, "hangar_view_teardown_guard", "HangarView.PlayDockSequence", "hangar_view_stale")

            hv.activeHangarScene = "scene"
            hv._add_mode = "stale_attr"
            hv.AddModelToScene()
            seq = self._assert_new_hit(seq, "hangar_view_teardown_guard", "HangarView.AddModelToScene", "caught:AttributeError:")
            hv._add_mode = "stale_after"
            hv.AddModelToScene()
            seq = self._assert_new_hit(seq, "hangar_view_teardown_guard", "HangarView.AddModelToScene", "hangar_view_stale_after_call")

            hv.shipBehaviour.smallDocks = []
            hv.shipBehaviour.bigDocks = []
            hv._ReplaceExistingShipModelModular(1)
            seq = self._assert_new_hit(seq, "hangar_view_teardown_guard", "HangarView._ReplaceExistingShipModelModular", "populated_docks_or_null_camera")

            hv.GetCamera = lambda: "cam"
            hv._clear_ship_model = True
            hv._ReplaceExistingShipModelModular(1)
            seq = self._assert_new_hit(seq, "hangar_view_teardown_guard", "HangarView._ReplaceExistingShipModelModular", "faded_in_or_scheduled_retry")

            hv.OnActiveShipSkinChange(999)
            seq = self._assert_new_hit(seq, "hangar_view_teardown_guard", "HangarView.OnActiveShipSkinChange", "stale_ship_skin_change")

            hv._undock_inside = True
            hv.GetShipItemFromHangar()
            seq = self._assert_new_hit(seq, "hangar_view_teardown_guard", "HangarView.GetShipItemFromHangar", "caught:undocked inside call")
            hv.LoadView()
            seq = self._assert_new_hit(seq, "hangar_view_teardown_guard", "HangarView.LoadView", "session_undocked")
            hv.ReloadView()
            self._assert_new_hit(seq, "hangar_view_teardown_guard", "HangarView.ReloadView", "session_undocked")

    def test_5_inventory_transition_guard_paths(self):
        sess = _make_fake_session(stationid=None, structureid=None, shipid=101, mutating=False)
        dialogs = []
        eve_obj = types.SimpleNamespace(Message=lambda msg, d=None: dialogs.append((msg, d)))

        class FakeInventory:
            def __init__(self, win_id="", curr_inv=None, inv_cont=None):
                self.default_windowID = win_id
                self.currInvID = curr_inv
                self.invCont = inv_cont
                self.destroyed = False
                self.updateSelectedItemsPending = "pending"

            def _IsCurrentInventoryValid(self):
                if getattr(self, "_raise_valid", False):
                    raise KeyError("gone")
                return getattr(self, "_valid_ret", True)

            def OnSessionChanged(self, isRemote, s, change):
                return "changed"

            def _UpdateSelectedItems(self):
                if getattr(self, "_raise_upd", False):
                    raise _DummyUserError("OutOfRange", {"distance": 5000})
                return "updated"

            def _MoveItems(self):
                raise _DummyUserError("NotEnoughCargoSpace", {"need": 50})

        class FakeGauge:
            def __init__(self, inv_cont=None, destroyed=False):
                self.invCont = inv_cont
                self.destroyed = destroyed

            def SetSecondaryVolume(self, *args):
                if getattr(self, "_raise_err", False):
                    raise _DummyUserError("InventoryNotAccessible", {})
                return "vol"

            def UpdateLabel(self, *args):
                return "lbl"

        class FakeContainer:
            def __init__(self, moniker=None):
                self.moniker = moniker

            def List(self):
                raise AttributeError("'NoneType' object has no attribute 'List'")

        class StructureHangarController:
            itemID = 60003760

        with _isolated_evomu_site_env(
            env_overrides={guard_registry.DISABLE_SERVER_GUARDS_ENV: "0"},
            session_obj=sess,
            eve_obj=eve_obj,
        ):
            _register_fake_module("eve.client.script.ui.shared.inventory.invWindow", Inventory=FakeInventory)
            _register_fake_module("eve.client.script.ui.shared.container", InvContCapacityGauge=FakeGauge)
            _register_fake_module("eve.client.script.environment.invCache", invCacheContainer=FakeContainer)
            _register_fake_module("eveexceptions", UserError=_DummyUserError)

            self.assertTrue(evomu_site._install_inventory_transition_guard())
            seq = evomu_site.get_guard_hit_seq()

            w1 = FakeInventory(win_id="InventoryStation")
            self.assertFalse(w1._IsCurrentInventoryValid())
            seq = self._assert_new_hit(seq, "inventory_transition_guard", "Inventory._IsCurrentInventoryValid", "undocked_window_id")

            w2 = FakeInventory(win_id="ShipCargo", curr_inv=("StructureItemHangar", 123))
            self.assertFalse(w2._IsCurrentInventoryValid())
            seq = self._assert_new_hit(seq, "inventory_transition_guard", "Inventory._IsCurrentInventoryValid", "undocked_curr_inv_id")

            stale_inv_cont = types.SimpleNamespace(invController=StructureHangarController(), destroyed=False)
            w3 = FakeInventory(win_id="Other", curr_inv=("ActiveShip", 101), inv_cont=stale_inv_cont)
            self.assertFalse(w3._IsCurrentInventoryValid())
            seq = self._assert_new_hit(seq, "inventory_transition_guard", "Inventory._IsCurrentInventoryValid", "stale_inventory_controller")

            w4 = FakeInventory(win_id="Other", curr_inv=("ShipCargo", 101))
            w4._raise_valid = True
            self.assertFalse(w4._IsCurrentInventoryValid())
            seq = self._assert_new_hit(seq, "inventory_transition_guard", "Inventory._IsCurrentInventoryValid", "caught:")

            w_os = FakeInventory(curr_inv=None)
            w_os.OnSessionChanged(False, sess, {})
            seq = self._assert_new_hit(seq, "inventory_transition_guard", "Inventory.OnSessionChanged", "cleared_pending_selection_update")

            w5 = FakeInventory()
            w5.destroyed = True
            w5._UpdateSelectedItems()
            seq = self._assert_new_hit(seq, "inventory_transition_guard", "Inventory._UpdateSelectedItems", "destroyed_or_mutating")

            w6 = FakeInventory()
            w6._valid_ret = False
            w6._UpdateSelectedItems()
            seq = self._assert_new_hit(seq, "inventory_transition_guard", "Inventory._UpdateSelectedItems", "inventory_invalid")

            w7 = FakeInventory(inv_cont=stale_inv_cont)
            w7._IsCurrentInventoryValid = lambda: True
            w7._UpdateSelectedItems()
            seq = self._assert_new_hit(seq, "inventory_transition_guard", "Inventory._UpdateSelectedItems", "stale_inventory_controller")

            class FakeDropInv(FakeInventory):
                pass

            evomu_site._HOOKED_CAMERA_GUARD_TARGETS.discard("invWindow")
            FakeDropInv._UpdateSelectedItems = lambda self: (
                setattr(sess, "mutating", True),
                (_ for _ in ()).throw(_DummyUserError("OutOfRange", {})),
            )
            sys.modules["eve.client.script.ui.shared.inventory.invWindow"].Inventory = FakeDropInv
            evomu_site._install_inventory_transition_guard()
            w_drop = FakeDropInv(curr_inv=("ShipCargo", 101))
            w_drop._UpdateSelectedItems()
            seq = self._assert_new_hit(seq, "inventory_transition_guard", "Inventory._UpdateSelectedItems", "caught:")
            sess.mutating = False

            w_drop._MoveItems()
            seq = self._assert_new_hit(seq, "inventory_transition_guard", "Inventory._MoveItems", "caught_user_error:")
            self.assertEqual(dialogs[0][0], "NotEnoughCargoSpace")

            g1 = FakeGauge(inv_cont=None, destroyed=False)
            g1.SetSecondaryVolume(1)
            seq = self._assert_new_hit(seq, "inventory_transition_guard", "InvContCapacityGauge.SetSecondaryVolume", "stale_or_destroyed_gauge")

            g2 = FakeGauge(inv_cont=types.SimpleNamespace(destroyed=False, invController=None))
            class DropGauge(FakeGauge):
                def SetSecondaryVolume(self, *args):
                    self.destroyed = True
                    raise RuntimeError("mid-draw destroyed")
            evomu_site._HOOKED_CAMERA_GUARD_TARGETS.discard("invContainer")
            sys.modules["eve.client.script.ui.shared.container"].InvContCapacityGauge = DropGauge
            evomu_site._install_inventory_transition_guard()
            g_drop = DropGauge(inv_cont=types.SimpleNamespace(destroyed=False, invController=None))
            g_drop.SetSecondaryVolume(1)
            seq = self._assert_new_hit(seq, "inventory_transition_guard", "InvContCapacityGauge.SetSecondaryVolume", "caught:mid-draw destroyed")

            c_none = FakeContainer(moniker=None)
            self.assertEqual(c_none.List(), [])
            seq = self._assert_new_hit(seq, "inventory_transition_guard", "invCacheContainer.List", "moniker_is_none")
            class DropContainer(FakeContainer):
                def List(self):
                    self.moniker = None
                    raise AttributeError("moniker cleared")
            evomu_site._HOOKED_CAMERA_GUARD_TARGETS.discard("invCacheContainer")
            sys.modules["eve.client.script.environment.invCache"].invCacheContainer = DropContainer
            evomu_site._install_inventory_transition_guard()
            DropContainer(moniker="m").List()
            self._assert_new_hit(seq, "inventory_transition_guard", "invCacheContainer.List", "caught:AttributeError:")

    def test_6_to_15_remaining_guards_all_paths(self):
        # Exercises guards #6 through #15 across every wrapper skip/catch/fallback/filter/sanitize path.
        sess = _make_fake_session(stationid=60003760, solarsystemid=None, shipid=2002)

        # --- Guard #6: fitting_active_ship_guard ---
        dogma_loc = types.SimpleNamespace(
            dogmaItems={2002: "active_ship"},
            currentShipID=2002,
            shipIDBeingDisembarked=1001,
            shipIDBeingEmbarked=2002,
            IsSwitchingShips=lambda: True,
        )
        ctrl = types.SimpleNamespace(
            IsSimulated=lambda: False,
            GetShipID=lambda: 1001,
            GetDogmaLocation=lambda: dogma_loc,
        )

        class FakeFittingSvc:
            def GetFittingDictForActiveShip(self):
                return {"ok": True}

        def evaluate_fit(fc):
            mode = getattr(fc, "_mode", "key")
            if mode == "index":
                raise IndexError("list index out of range on None")
            raise KeyError(1001)

        class FakeWarningIconCont:
            destroyed = False
            fittingController = ctrl

            def _WarningIconCont__UpdateIcon_thread(self):
                mode = getattr(self, "_mode", "key")
                if mode == "index":
                    raise IndexError("None sequence index")
                raise KeyError(1001)

        class FakeStatsPanel:
            destroyed = False
            controller = ctrl

            def UpdateStats(self):
                raise KeyError(1001)

            def UpdateDroneStats(self):
                raise KeyError(1001)

        class FakeDronePanel:
            destroyed = False
            controller = ctrl

            def UpdateDroneStats(self):
                raise KeyError(1001)

        # --- Guards #7, #8, #9: hangar behaviour guards ---
        class FakeBaseHangarShipBehaviour:
            def SetShipDamage(self, itemID, model):
                return True

        class FakeModularCapitalHangarShipBehaviour:
            playerShipItemID = None

            def ProcessSkinChange(self, newModel):
                return True

        class FakeModularHangarShipBehaviour:
            playerShipItemID = None
            smallDocks = None
            bigDocks = None

            def GetCamera(self):
                return getattr(self, "_cam", None)

            def CleanScene(self):
                if getattr(self, "_raise_clear_refs", False):
                    raise AttributeError("'NoneType' object has no attribute 'ClearRefs'")
                return "cleaned"

            def ProcessSkinChange(self, newModel):
                return True

        # --- Guard #10: wreck_rotation_guard ---
        class FakeWreck:
            model = None

            def Prepare(self):
                raise AttributeError("'NoneType' object has no attribute 'rotation'")

            def SetRandomRotation(self):
                raise AttributeError("NoneType")

            def SetDungeonRotation(self):
                raise AttributeError("NoneType")

            def SetBallRotation(self):
                raise AttributeError("NoneType")

        class FakeSpaceMgr:
            def LoadObject(self, *args):
                return "loaded"

        # --- Guard #11: slots_container_sync_guard ---
        class FakeSlotsContainer:
            __notifyevents__ = ["OnSessionChanged"]
            destroyed = False
            modulesByID = {}
            controller = types.SimpleNamespace(
                GetModules=lambda: [types.SimpleNamespace(itemID=7001)]
            )

            def InitSlotsDelayed(self):
                self._refreshed = getattr(self, "_refreshed", 0) + 1

            def ProcessShipEffect(self, godmaStm, effectState):
                return "pse"

            def OnInvChange(self, item, change):
                return "inv"

        # --- Guard #12: sensor_suite_gfx_guard ---
        class FakeGfxHandler:
            gfxSensorSwipe = None
            gfxSwipeThread = "t"
            sceneManager = None

            def StartGfxSwipe(self):
                raise RuntimeError("Couldn't get object")

            def _GfxSwipeThread(self):
                raise RuntimeError("Couldn't get object")

        # --- Guard #13: modular_hangar_camera_guard ---
        class FakeModularHangarCamera:
            model = None
            currentShipSizeClass = 2

            def AnimEnterHangar(self, model=None):
                return "entered"

            def CalculateTargetPoint(self):
                return "orig"

            def GetSizeDependantZoomConstants(self):
                return "orig"

            def _updateShipChangeLocations(self):
                return "orig"

        class FakeModularHangarCapitalCamera:
            model = None
            lerpingIntoPosition = False
            orbitUpdateThread = "t"

            def AnimEnterHangar(self, model=None):
                return "entered"

            def CalculateOrbitTarget(self):
                return "orig"

            def Orbit(self):
                return "orig"

            def _configureCameraStartLocations(self, typeID, wasOrbiting=False):
                return (typeID, wasOrbiting)

            def CapitalOrbitUpdateThread(self):
                raise AttributeError("model is None")

        # --- Guard #14: skill_plan_panel_signal_guard ---
        fake_sig = types.SimpleNamespace(_methods={})

        class FakeSkillPlanPanel:
            destroyed = False

            def OnSkillPlanCreated(self):
                return "ok"

            def OnCreateNewPersonalSkillPlanButton(self):
                return "ok"

            def Close(self):
                return "closed"

        fake_sig._methods[FakeSkillPlanPanel] = {FakeSkillPlanPanel.OnSkillPlanCreated}

        # --- Guard #15: probe_tracker_guard ---
        class FakeProbeTracker:
            probeData = {5001: {}}

            def OnProbesIdle(self, probes):
                for p in probes:
                    _ = self.probeData[p["probeID"]]
                return len(probes)

            def SetProbeDestination(self, probeID, pos):
                return self.probeData[probeID]

            def UpdateProbeState(self, probeID, state):
                return self.probeData[probeID]

        with _isolated_evomu_site_env(
            env_overrides={guard_registry.DISABLE_SERVER_GUARDS_ENV: "0"},
            session_obj=sess,
        ):
            _register_fake_module(
                "eve.client.script.environment.fittingSvc",
                FittingSvc=FakeFittingSvc,
                eveCfg=types.SimpleNamespace(GetActiveShip=lambda: None),
            )
            _register_fake_module("shipfitting.fittingWarnings", EvaluateFit=evaluate_fit)
            _register_fake_module(
                "eve.client.script.ui.shared.fittingScreen.warningIconCont",
                WarningIconCont=FakeWarningIconCont,
            )
            _register_fake_module(
                "eve.client.script.ui.shared.fittingScreen.statsPanel",
                StatsPanel=FakeStatsPanel,
            )
            _register_fake_module(
                "eve.client.script.ui.shared.fittingScreen.fittingPanels.dronePanel",
                DronePanel=FakeDronePanel,
            )
            _register_fake_module(
                "eve.client.script.ui.view.hangarBehaviours.baseHangarBehaviours",
                BaseHangarShipBehaviour=FakeBaseHangarShipBehaviour,
            )
            _register_fake_module(
                "eve.client.script.ui.view.hangarBehaviours.modularHangarCapitalBehaviours",
                ModularCapitalHangarShipBehaviour=FakeModularCapitalHangarShipBehaviour,
            )
            _register_fake_module(
                "eve.client.script.ui.view.hangarBehaviours.modularHangarBehaviours",
                ModularHangarShipBehaviour=FakeModularHangarShipBehaviour,
            )
            _register_fake_module("eve.client.script.environment.spaceObject.wreck", Wreck=FakeWreck)
            _register_fake_module("eve.client.script.parklife.spaceMgr", SpaceMgr=FakeSpaceMgr)
            _register_fake_module(
                "eve.client.script.ui.inflight.shipHud.slotsContainer",
                SlotsContainer=FakeSlotsContainer,
                IsShipFittingFlag=lambda f: f == 27,
            )
            _register_fake_module("sensorsuite.overlay.gfxhandler", GfxHandler=FakeGfxHandler)
            _register_fake_module(
                "eve.client.script.ui.camera.modularHangarCamera",
                ModularHangarCamera=FakeModularHangarCamera,
            )
            _register_fake_module(
                "eve.client.script.ui.camera.modularHangarCapitalCamera",
                ModularHangarCapitalCamera=FakeModularHangarCapitalCamera,
            )
            _register_fake_module(
                "eve.client.script.ui.skillPlan.skillPlanPanel",
                SkillPlanPanel=FakeSkillPlanPanel,
                skillPlanSignals=types.SimpleNamespace(on_created=fake_sig),
                skillPlanUISignals=types.SimpleNamespace(on_create_new_personal_button=fake_sig),
            )
            _register_fake_module("probescanning.probeTracker", ProbeTracker=FakeProbeTracker)

            evomu_site._install_live_client_sync_guards()
            seq = evomu_site.get_guard_hit_seq()

            # #6 fitting_active_ship_guard
            with self.assertRaises(RuntimeError):
                FakeFittingSvc().GetFittingDictForActiveShip()
            seq = self._assert_new_hit(seq, "fitting_active_ship_guard", "FittingSvc.GetFittingDictForActiveShip", "no_active_ship_raised")

            fw_mod = sys.modules["shipfitting.fittingWarnings"]
            fw_mod.EvaluateFit(ctrl)
            seq = self._assert_new_hit(seq, "fitting_active_ship_guard", "FittingWarnings.EvaluateFit", "caught:KeyError:")
            sess.shipid = None
            ctrl._mode = "index"
            fw_mod.EvaluateFit(ctrl)
            seq = self._assert_new_hit(seq, "fitting_active_ship_guard", "FittingWarnings.EvaluateFit", "caught:IndexError:")

            wic = FakeWarningIconCont()
            wic._mode = "index"
            wic._WarningIconCont__UpdateIcon_thread()
            seq = self._assert_new_hit(seq, "fitting_active_ship_guard", "WarningIconCont.__UpdateIcon_thread", "caught:IndexError:")
            sess.shipid = 2002
            wic._mode = "key"
            wic._WarningIconCont__UpdateIcon_thread()
            seq = self._assert_new_hit(seq, "fitting_active_ship_guard", "WarningIconCont.__UpdateIcon_thread", "caught:KeyError:")
            wic.destroyed = True
            wic._WarningIconCont__UpdateIcon_thread()
            seq = self._assert_new_hit(seq, "fitting_active_ship_guard", "WarningIconCont.__UpdateIcon_thread", "panel_destroyed")

            sp = FakeStatsPanel()
            sp.UpdateStats()
            seq = self._assert_new_hit(seq, "fitting_active_ship_guard", "StatsPanel.UpdateStats", "caught:KeyError:")
            sp.UpdateDroneStats()
            seq = self._assert_new_hit(seq, "fitting_active_ship_guard", "StatsPanel.UpdateDroneStats", "caught:KeyError:")
            sp.destroyed = True
            sp.UpdateStats()
            seq = self._assert_new_hit(seq, "fitting_active_ship_guard", "StatsPanel.UpdateStats", "panel_destroyed")
            dp = FakeDronePanel()
            dp.UpdateDroneStats()
            seq = self._assert_new_hit(seq, "fitting_active_ship_guard", "DronePanel.UpdateDroneStats", "caught:KeyError:")

            # #7 base_hangar_behaviour_guard
            bhb = FakeBaseHangarShipBehaviour()
            self.assertFalse(bhb.SetShipDamage(0, "m"))
            seq = self._assert_new_hit(seq, "base_hangar_behaviour_guard", "BaseHangarShipBehaviour.SetShipDamage", "unset_item_or_undocked")
            self.assertFalse(bhb.SetShipDamage(9999, "m"))
            seq = self._assert_new_hit(seq, "base_hangar_behaviour_guard", "BaseHangarShipBehaviour.SetShipDamage", "stale_ship_id")

            # #8 modular_capital_hangar_guard
            cap_beh = FakeModularCapitalHangarShipBehaviour()
            cap_beh.ProcessSkinChange("m")
            seq = self._assert_new_hit(seq, "modular_capital_hangar_guard", "ModularCapitalHangarShipBehaviour.ProcessSkinChange", "unset_player_ship_item_id")
            cap_beh.playerShipItemID = 9999
            cap_beh.ProcessSkinChange("m")
            seq = self._assert_new_hit(seq, "modular_capital_hangar_guard", "ModularCapitalHangarShipBehaviour.ProcessSkinChange", "stale_player_ship_item_id")

            # #9 modular_hangar_teardown_guard
            mhb = FakeModularHangarShipBehaviour()
            mhb.CleanScene()
            seq = self._assert_new_hit(seq, "modular_hangar_teardown_guard", "ModularHangarShipBehaviour.CleanScene", "sanitized_null_camera_or_docks")
            mhb._raise_clear_refs = True
            mhb._cam = None
            mhb.smallDocks = []
            mhb.bigDocks = []
            mhb.CleanScene()
            seq = self._assert_new_hit(seq, "modular_hangar_teardown_guard", "ModularHangarShipBehaviour.CleanScene", "caught:AttributeError:")
            mhb.ProcessSkinChange("m")
            seq = self._assert_new_hit(seq, "modular_hangar_teardown_guard", "ModularHangarShipBehaviour.ProcessSkinChange", "unset_player_ship_item_id")
            mhb.playerShipItemID = 9999
            mhb.ProcessSkinChange("m")
            seq = self._assert_new_hit(seq, "modular_hangar_teardown_guard", "ModularHangarShipBehaviour.ProcessSkinChange", "stale_player_ship_item_id")

            # #10 wreck_rotation_guard
            FakeSpaceMgr().LoadObject("w")
            wr = FakeWreck()
            wr.Prepare()
            seq = self._assert_new_hit(seq, "wreck_rotation_guard", "Wreck.Prepare", "caught:AttributeError:model_is_none:")
            wr.SetRandomRotation()
            seq = self._assert_new_hit(seq, "wreck_rotation_guard", "Wreck.SetRandomRotation", "caught:AttributeError:model_is_none:")
            wr.SetDungeonRotation()
            seq = self._assert_new_hit(seq, "wreck_rotation_guard", "Wreck.SetDungeonRotation", "caught:AttributeError:model_is_none:")
            wr.SetBallRotation()
            seq = self._assert_new_hit(seq, "wreck_rotation_guard", "Wreck.SetBallRotation", "caught:AttributeError:model_is_none:")

            # #11 slots_container_sync_guard
            sc = FakeSlotsContainer()
            sc.OnModuleFitted()
            seq = self._assert_new_hit(seq, "slots_container_sync_guard", "SlotsContainer.OnModuleFitted", "injected_on_module_fitted_refresh")
            sc.ProcessShipEffect(None, types.SimpleNamespace(itemID=7001))
            seq = self._assert_new_hit(seq, "slots_container_sync_guard", "SlotsContainer.ProcessShipEffect", "missing_module_slot_refresh")
            sc.OnInvChange(types.SimpleNamespace(locationID=2002, itemID=7002, flagID=27), {})
            seq = self._assert_new_hit(seq, "slots_container_sync_guard", "SlotsContainer.OnInvChange", "missing_module_slot_refresh")

            # #12 sensor_suite_gfx_guard
            gfx = FakeGfxHandler()
            gfx.StartGfxSwipe()
            seq = self._assert_new_hit(seq, "sensor_suite_gfx_guard", "GfxHandler.StartGfxSwipe", "cannot_run_sensor_gfx_swipe")
            sess_in_space = _make_fake_session(stationid=None, structureid=None, solarsystemid=30000142)
            builtins.session = sess_in_space
            gfx.sceneManager = types.SimpleNamespace(GetRegisteredScene=lambda name: "default_scene")
            gfx.StartGfxSwipe()
            seq = self._assert_new_hit(seq, "sensor_suite_gfx_guard", "GfxHandler.StartGfxSwipe", "caught:RuntimeError:")
            gfx._GfxSwipeThread()
            seq = self._assert_new_hit(seq, "sensor_suite_gfx_guard", "GfxHandler._GfxSwipeThread", "caught:RuntimeError:")
            builtins.session = sess

            # #13 modular_hangar_camera_guard
            mc = FakeModularHangarCamera()
            mc.AnimEnterHangar(None)
            seq = self._assert_new_hit(seq, "modular_hangar_camera_guard", "ModularHangarCamera.AnimEnterHangar", "model_is_none")
            mc.CalculateTargetPoint()
            seq = self._assert_new_hit(seq, "modular_hangar_camera_guard", "ModularHangarCamera.CalculateTargetPoint", "model_is_none")
            self.assertEqual(mc.GetSizeDependantZoomConstants(), (1450.0, 250.0, 500.0))
            seq = self._assert_new_hit(seq, "modular_hangar_camera_guard", "ModularHangarCamera.GetSizeDependantZoomConstants", "model_is_none")
            mc._updateShipChangeLocations()
            seq = self._assert_new_hit(seq, "modular_hangar_camera_guard", "ModularHangarCamera._updateShipChangeLocations", "model_is_none")

            mcc = FakeModularHangarCapitalCamera()
            mcc.AnimEnterHangar(None)
            seq = self._assert_new_hit(seq, "modular_hangar_camera_guard", "ModularHangarCapitalCamera.AnimEnterHangar", "model_is_none")
            self.assertEqual(mcc.CalculateOrbitTarget(), (3150.0, 2220.0, 16500.0))
            seq = self._assert_new_hit(seq, "modular_hangar_camera_guard", "ModularHangarCapitalCamera.CalculateOrbitTarget", "model_is_none")
            mcc.Orbit()
            seq = self._assert_new_hit(seq, "modular_hangar_camera_guard", "ModularHangarCapitalCamera.Orbit", "model_is_none")
            self.assertEqual(mcc._configureCameraStartLocations(670, wasOrbiting=True), (670, False))
            seq = self._assert_new_hit(seq, "modular_hangar_camera_guard", "ModularHangarCapitalCamera._configureCameraStartLocations", "downgraded_was_orbiting")
            mcc.CapitalOrbitUpdateThread()
            seq = self._assert_new_hit(seq, "modular_hangar_camera_guard", "ModularHangarCapitalCamera.CapitalOrbitUpdateThread", "model_is_none_not_lerping")
            mcc.lerpingIntoPosition = True
            mcc.CapitalOrbitUpdateThread()
            seq = self._assert_new_hit(seq, "modular_hangar_camera_guard", "ModularHangarCapitalCamera.CapitalOrbitUpdateThread", "caught:AttributeError:")

            # #14 skill_plan_panel_signal_guard
            spp = FakeSkillPlanPanel()
            spp.destroyed = True
            spp.OnSkillPlanCreated()
            seq = self._assert_new_hit(seq, "skill_plan_panel_signal_guard", "SkillPlanPanel.OnSkillPlanCreated", "panel_destroyed")
            spp.OnCreateNewPersonalSkillPlanButton()
            seq = self._assert_new_hit(seq, "skill_plan_panel_signal_guard", "SkillPlanPanel.OnCreateNewPersonalSkillPlanButton", "panel_destroyed")
            fake_sig._methods[spp] = {FakeSkillPlanPanel.OnSkillPlanCreated}
            spp.Close()
            seq = self._assert_new_hit(seq, "skill_plan_panel_signal_guard", "SkillPlanPanel.Close", "disconnected_leaked_signals:1")
            self.assertNotIn(spp, fake_sig._methods)
            spp.Close()
            self.assertEqual(evomu_site.get_guard_hit_seq(), seq)

            class FakeSkillPlanPanel2:
                destroyed = False

                def OnSkillPlanCreated(self):
                    return "ok"

                def Close(self):
                    return "closed"

            destroyed_pre = FakeSkillPlanPanel2()
            destroyed_pre.destroyed = True
            fake_sig._methods[destroyed_pre] = {FakeSkillPlanPanel2.OnSkillPlanCreated}
            evomu_site._HOOKED_CAMERA_GUARD_TARGETS.discard("skillPlanPanel")
            sys.modules["eve.client.script.ui.skillPlan.skillPlanPanel"].SkillPlanPanel = FakeSkillPlanPanel2
            evomu_site._install_skill_plan_panel_signal_guard()
            seq = self._assert_new_hit(
                seq,
                "skill_plan_panel_signal_guard",
                "SkillPlanPanel._migrate_skill_plan_signal_slots",
                "purged_destroyed_panel_slots:1",
            )
            self.assertNotIn(destroyed_pre, fake_sig._methods)

            # #15 probe_tracker_guard
            pt = FakeProbeTracker()
            self.assertEqual(pt.OnProbesIdle([{"probeID": 5001}, {"probeID": 9999}]), 1)
            seq = self._assert_new_hit(seq, "probe_tracker_guard", "ProbeTracker.OnProbesIdle", "filtered_unknown_probes:1")
            pt.SetProbeDestination(9999, (0, 0, 0))
            seq = self._assert_new_hit(seq, "probe_tracker_guard", "ProbeTracker.SetProbeDestination", "unknown_probe_id")
            pt.UpdateProbeState(9999, 2)
            seq = self._assert_new_hit(seq, "probe_tracker_guard", "ProbeTracker.UpdateProbeState", "unknown_probe_id")

            # Also verify caught:KeyError fallback on ProbeTracker methods if probeData vanishes mid-call:
            class DropProbeTracker(FakeProbeTracker):
                def OnProbesIdle(self, probes):
                    self.probeData = {}
                    raise KeyError(5001)

                def SetProbeDestination(self, probeID, pos):
                    self.probeData = {}
                    raise KeyError(probeID)

            evomu_site._HOOKED_CAMERA_GUARD_TARGETS.discard("probeTracker")
            sys.modules["probescanning.probeTracker"].ProbeTracker = DropProbeTracker
            evomu_site._install_probe_tracker_guard()
            dpt = DropProbeTracker()
            dpt.OnProbesIdle([{"probeID": 5001}])
            seq = self._assert_new_hit(seq, "probe_tracker_guard", "ProbeTracker.OnProbesIdle", "caught:KeyError:")
            dpt.probeData = {5001: {}}
            dpt.SetProbeDestination(5001, (0, 0, 0))
            self._assert_new_hit(seq, "probe_tracker_guard", "ProbeTracker.SetProbeDestination", "caught:KeyError:")

            # Verify all 15 guard IDs recorded at least one hit across Tests 1-15:
            # Summary check here covers guards #6-#15 (and Tests 1, 2, 3/4, 5 cover #1-#5).
            seen = set(evomu_site.get_guard_hit_summary()["guard_hits_by_guard"].keys())
            for gid in (
                "fitting_active_ship_guard",
                "base_hangar_behaviour_guard",
                "modular_capital_hangar_guard",
                "modular_hangar_teardown_guard",
                "wreck_rotation_guard",
                "slots_container_sync_guard",
                "sensor_suite_gfx_guard",
                "modular_hangar_camera_guard",
                "skill_plan_panel_signal_guard",
                "probe_tracker_guard",
            ):
                self.assertIn(gid, seen)


class TestOffSwitchAndOutOfScopeAdapters(unittest.TestCase):
    """Verify EVOMU_DISABLE_SERVER_GUARDS=1 disables all 15 server-caused guards but leaves adapters on."""

    def test_off_switch_prevents_all_server_caused_guards_even_via_meta_hook(self):
        class DummyCls:
            def _OpenView(self): pass
            def ActivateView(self): pass
            def ResetAnchorPos(self): pass
            def UpdateAnchorOffset(self): pass
            def GetTrackPosition(self): pass
            def StartTransition(self): pass
            def EndTransition(self): pass
            def ClearScene(self): pass
            def ReplaceExistingShipModel(self): pass
            def _IsCurrentInventoryValid(self): pass
            def GetFittingDictForActiveShip(self): pass
            def SetShipDamage(self): pass
            def ProcessSkinChange(self): pass
            def CleanScene(self): pass
            def Prepare(self): pass
            def LoadObject(self): pass
            def ProcessShipEffect(self): pass
            def StartGfxSwipe(self): pass
            def AnimEnterHangar(self): pass
            def Close(self): pass
            def OnProbesIdle(self): pass

        with _isolated_evomu_site_env(
            env_overrides={guard_registry.DISABLE_SERVER_GUARDS_ENV: "1"}
        ):
            self.assertTrue(evomu_site.is_server_guards_disabled())
            for mod_name, attrs in (
                ("eve.client.script.ui.services.viewStateSvc", {"ViewStateSvc": DummyCls}),
                ("eve.client.script.ui.camera.baseSpaceCamera", {"BaseSpaceCamera": DummyCls}),
                ("eve.client.script.ui.view.transitions", {"HangarToHangarTransition": DummyCls}),
                ("eve.client.script.ui.view.hangarView", {"HangarView": DummyCls}),
                ("eve.client.script.ui.shared.inventory.invWindow", {"Inventory": DummyCls}),
                ("eve.client.script.environment.fittingSvc", {"FittingSvc": DummyCls}),
                ("eve.client.script.ui.view.hangarBehaviours.baseHangarBehaviours", {"BaseHangarShipBehaviour": DummyCls}),
                ("eve.client.script.ui.view.hangarBehaviours.modularHangarCapitalBehaviours", {"ModularCapitalHangarShipBehaviour": DummyCls}),
                ("eve.client.script.ui.view.hangarBehaviours.modularHangarBehaviours", {"ModularHangarShipBehaviour": DummyCls}),
                ("eve.client.script.environment.spaceObject.wreck", {"Wreck": DummyCls}),
                ("eve.client.script.parklife.spaceMgr", {"SpaceMgr": DummyCls}),
                ("eve.client.script.ui.inflight.shipHud.slotsContainer", {"SlotsContainer": DummyCls}),
                ("sensorsuite.overlay.gfxhandler", {"GfxHandler": DummyCls}),
                ("eve.client.script.ui.camera.modularHangarCamera", {"ModularHangarCamera": DummyCls}),
                ("eve.client.script.ui.skillPlan.skillPlanPanel", {"SkillPlanPanel": DummyCls}),
                ("probescanning.probeTracker", {"ProbeTracker": DummyCls}),
            ):
                _register_fake_module(mod_name, **attrs)

            uthread_calls = []
            _register_fake_module("uthread", new=lambda fn: uthread_calls.append(fn))

            for entry in guard_registry.BEHAVIOUR_GUARDS:
                inst_fn = getattr(evomu_site, entry["installer"])
                res = inst_fn()
                self.assertFalse(res, f"{entry['installer']} should return False when off-switch is set")

            evomu_site._install_camera_dock_guard()
            evomu_site._install_live_client_sync_guards()

            meta_hook = evomu_site._EvomuMetaHook()
            for mod_name in (
                "eve.client.script.ui.camera.baseSpaceCamera",
                "eve.client.script.environment.spaceObject.wreck",
                "eve.client.script.ui.skillPlan.skillPlanPanel",
                "eve.client.script.environment.invCache",
                "probescanning.probeTracker",
                "shipfitting.fittingWarnings",
                "eve.client.script.ui.shared.fittingScreen.warningIconCont",
                "eve.client.script.ui.shared.fittingScreen.statsPanel",
                "eve.client.script.ui.shared.fittingScreen.fittingPanels.dronePanel",
            ):
                meta_hook.find_module(mod_name)

            self.assertEqual(uthread_calls, [])
            self.assertEqual(evomu_site._HOOKED_CAMERA_GUARD_TARGETS, set())
            for attr_name in dir(DummyCls):
                if not attr_name.startswith("__"):
                    fn = getattr(DummyCls, attr_name)
                    if callable(fn):
                        self.assertFalse(getattr(fn, "_evomu_camera_guard", False), attr_name)

            summary = evomu_site.get_guard_hit_summary()
            self.assertTrue(summary["client_guards_off"])
            self.assertEqual(summary["guard_hits_count"], 0)

    def test_off_switch_preserves_out_of_scope_adapters(self):
        with _isolated_evomu_site_env(
            env_overrides={guard_registry.DISABLE_SERVER_GUARDS_ENV: "1"}
        ):
            prefs_set = []
            _register_fake_module(
                "logmodule",
                LogException=lambda *a, **k: "orig_exc",
                LogTraceback=lambda *a, **k: "orig_tb",
                LogError=lambda *a, **k: "orig_err",
                LogWarn=lambda *a, **k: "orig_warn",
            )
            _register_fake_module(
                "eveprefs",
                prefs=types.SimpleNamespace(SetValue=lambda k, v: prefs_set.append((k, v))),
            )

            class FakeXmppConnection:
                def __init__(self):
                    self.port = 5222

            _register_fake_module("xmpp.xmppConnection", XmppConnection=FakeXmppConnection)

            class FakeFlatbufferProvider:
                def retrieve_data_from_cdn(self, url, crc):
                    return "data"

                def _send_http_request(self, host, req, timeout_seconds=10):
                    return b"ok"

            _register_fake_module(
                "content.client.flatbuffer.provider",
                FlatbufferContentProvider=FakeFlatbufferProvider,
                separate_host_and_request=lambda url: (url, "/"),
            )

            class FakeBuiltDataLoader:
                @classmethod
                def GetData(cls):
                    return {}

            _register_fake_module(
                "fsdBuiltData.common.base",
                BuiltDataLoader=FakeBuiltDataLoader,
            )

            evomu_site._install_logmodule_hook()
            evomu_site._install_xmpp_plaintext_guard()
            evomu_site._install_xmpp_port_guard()
            evomu_site._install_flatbuffer_cdn_http_guard()
            evomu_site._install_fsd_typelist_preload_hook(preload_typelist=False)

            self.assertTrue(getattr(sys.modules["logmodule"].LogException, "_evomu_wrapped", False))
            self.assertIn(("chatserver_disable_tls", 1), prefs_set)
            self.assertTrue(getattr(FakeXmppConnection.__init__, "_evomu_xmpp_port_patched", False))
            self.assertTrue(getattr(FakeFlatbufferProvider._send_http_request, "_evomu_flatbuffer_cdn_patched", False))
            self.assertTrue(getattr(FakeBuiltDataLoader, "_evomu_getdata_patched", False))

    def test_approved_client_only_guard_stays_enabled_and_unapproved_stays_off(self):
        class FakeBaseHangar:
            def SetShipDamage(self, itemID, model):
                return True

        class FakeCapHangar:
            playerShipItemID = None

            def ProcessSkinChange(self, newModel):
                return True

        sess = _make_fake_session(stationid=60003760, shipid=2002)
        approved_entry = dict(guard_registry.BEHAVIOUR_GUARDS_BY_ID["base_hangar_behaviour_guard"])
        approved_entry["classification"] = guard_registry.CLASSIFICATION_CLIENT_ONLY
        approved_entry["client_only_case"] = "Pure client UI damage texture race without server packet"
        approved_entry["owner_approved"] = True

        # Client-only WITHOUT owner_approved=True must remain disabled when EVOMU_DISABLE_SERVER_GUARDS=1.
        unapproved_entry = dict(guard_registry.BEHAVIOUR_GUARDS_BY_ID["modular_capital_hangar_guard"])
        unapproved_entry["classification"] = guard_registry.CLASSIFICATION_CLIENT_ONLY
        unapproved_entry["client_only_case"] = "Claimed client-only without owner sign-off"
        unapproved_entry["owner_approved"] = False

        patched_by_id = dict(guard_registry.BEHAVIOUR_GUARDS_BY_ID)
        patched_by_id["base_hangar_behaviour_guard"] = approved_entry
        patched_by_id["modular_capital_hangar_guard"] = unapproved_entry

        with _isolated_evomu_site_env(
            env_overrides={guard_registry.DISABLE_SERVER_GUARDS_ENV: "1"},
            session_obj=sess,
        ), mock.patch.dict(guard_registry.BEHAVIOUR_GUARDS_BY_ID, patched_by_id, clear=True):
            _register_fake_module(
                "eve.client.script.ui.view.hangarBehaviours.baseHangarBehaviours",
                BaseHangarShipBehaviour=FakeBaseHangar,
            )
            _register_fake_module(
                "eve.client.script.ui.view.hangarBehaviours.modularHangarCapitalBehaviours",
                ModularCapitalHangarShipBehaviour=FakeCapHangar,
            )
            self.assertTrue(evomu_site._install_base_hangar_behaviour_guard())
            self.assertFalse(evomu_site._install_modular_capital_hangar_guard())

            FakeBaseHangar().SetShipDamage(0, "m")
            summary = evomu_site.get_guard_hit_summary()
            self.assertTrue(summary["client_guards_off"])
            self.assertEqual(summary["guard_hits_count"], 1)
            self.assertEqual(summary["guard_hits_by_guard"], {"base_hangar_behaviour_guard": 1})
            self.assertEqual(summary["client_only_guard_hits"], 1)
            self.assertEqual(
                summary["client_only_guard_hits_by_guard"],
                {"base_hangar_behaviour_guard": 1},
            )
            self.assertEqual(summary["server_caused_guard_hits"], 0)


class TestTelemetryPropagationEndToEnd(unittest.TestCase):
    """Verify guard telemetry propagates through hook, playtester runner, ScenarioRunner, and run_journeys."""

    def test_evomu_playtester_hook_action_and_rpc_telemetry(self):
        import socket

        hook = _load_py2_harness_module("evomu_playtester_hook.py", stub_helpers=True)
        with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as probe_sock:
            probe_sock.bind(("127.0.0.1", 0))
            free_port = probe_sock.getsockname()[1]
        with _isolated_evomu_site_env(
            env_overrides={
                guard_registry.DISABLE_SERVER_GUARDS_ENV: "0",
                "EVOMU_PLAYTESTER_PORT": "",
            }
        ):
            evomu_site._record_guard_hit("camera_dock_guard", "Boot.Init", "pre_step_hit")
            fake_sm = mock.Mock()
            fake_sm.IsServiceRunning.return_value = False
            srv = hook.PlaytesterRpcServer({"playtester_port": free_port}, fake_sm)
            try:
                snap = {
                    "open_windows": [],
                    "modals": [],
                    "ui": {},
                    "space": {},
                    "skills_state": {},
                    "wallet_state": {},
                    "active_view": "hangar",
                }
                with (
                    mock.patch.object(hook, "_install_flight_recorder_hooks"),
                    mock.patch.object(hook, "_install_warp_telemetry"),
                    mock.patch.object(hook, "_ensure_windowed_mode"),
                    mock.patch.object(hook, "_get_state_snapshot", return_value=snap),
                    mock.patch.object(hook, "_compute_state_diff", return_value={"ui_changed": False, "view_changed": False}),
                    mock.patch.object(hook, "_settle_secondary_view_transition"),
                    mock.patch.object(hook.H, "_sleep_sim_ms", create=True),
                    mock.patch.object(
                        hook.__builtin__,
                        "session",
                        _make_fake_session(stationid=60003760, shipid=2002),
                        create=True,
                    ),
                ):
                    boot = srv._dispatch({"method": "bootstrap_session", "params": {}})
                    self.assertTrue(boot["ok"])
                    self.assertEqual(len(boot["guard_hits"]), 1)
                    self.assertEqual(boot["guard_hits"][0]["guard"], "camera_dock_guard")
                    self.assertEqual(evomu_site._PT_CONSUMED_GUARD_SEQ, 1)

                    def _step1_sleep(_ms):
                        evomu_site._record_guard_hit("wreck_rotation_guard", "Wreck.Prepare", "step1_hit")

                    with mock.patch.object(hook.H, "_sleep_ms", side_effect=_step1_sleep, create=True):
                        res1 = hook._execute_action(fake_sm, {"type": "wait", "wait_ms": 10, "strict_wait": True})

                    def _step2_sleep(_ms):
                        evomu_site._record_guard_hit("probe_tracker_guard", "ProbeTracker.OnProbesIdle", "step2_hit")

                    with mock.patch.object(hook.H, "_sleep_ms", side_effect=_step2_sleep, create=True):
                        res2 = hook._execute_action(fake_sm, {"type": "wait", "wait_ms": 10, "strict_wait": True})

                self.assertEqual(res1["guard_hit_count"], 1)
                self.assertEqual(res1["guard_hits"][0]["guard"], "wreck_rotation_guard")
                self.assertEqual(res1["flight_recorder"]["guard_summary"]["guard_hits_count"], 1)
                self.assertEqual(res1["guard_summary"]["guard_hits_by_guard"], {"wreck_rotation_guard": 1})

                self.assertEqual(res2["guard_hit_count"], 1)
                self.assertEqual(res2["guard_hits"][0]["guard"], "probe_tracker_guard")
                self.assertEqual(res2["guard_summary"]["guard_hits_by_guard"], {"probe_tracker_guard": 1})

                rpc_all = srv._dispatch({"method": "get_guard_hits", "params": {"since_seq": 0}})
                self.assertTrue(rpc_all["ok"])
                self.assertEqual(rpc_all["guard_summary"]["guard_hits_count"], 3)
                self.assertEqual(rpc_all["guard_summary"]["guard_hits_by_guard"], {
                    "camera_dock_guard": 1,
                    "probe_tracker_guard": 1,
                    "wreck_rotation_guard": 1,
                })

                fr_resp = srv._dispatch({"method": "get_flight_recorder", "params": {"since_seq": 0, "since_guard_seq": 1}})
                self.assertEqual(len(fr_resp["guard_hits"]), 2)
                self.assertEqual(fr_resp["guard_summary"]["guard_hits_count"], 2)
            finally:
                try:
                    srv.sock.close()
                except Exception:
                    pass

    def test_bootstrap_session_wire_unwrap_preserves_boot_guard_hits(self):
        import socket
        import threading

        hook = _load_py2_harness_module("evomu_playtester_hook.py", stub_helpers=True)
        with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as probe_sock:
            probe_sock.bind(("127.0.0.1", 0))
            hook_port = probe_sock.getsockname()[1]

        with (
            tempfile.TemporaryDirectory() as td,
            _isolated_evomu_site_env(
                env_overrides={
                    guard_registry.DISABLE_SERVER_GUARDS_ENV: "0",
                    "EVOMU_PLAYTESTER_PORT": "",
                }
            ),
        ):
            root = Path(td)
            mem_dir = root / "runtime"
            run_dir = root / "run_wire"
            step_dir = run_dir / "steps" / "step_00001"
            step_dir.mkdir(parents=True, exist_ok=True)
            stage_dir = root / "staged_client"
            (stage_dir / "bin64").mkdir(parents=True, exist_ok=True)
            (stage_dir / "bin64" / "exefile").write_text("#!/bin/sh\n", encoding="utf-8")

            evomu_site._record_guard_hit("camera_dock_guard", "Boot.Init", "boot_wire_hit")
            fake_sm = mock.Mock()
            fake_sm.IsServiceRunning.return_value = False
            srv = hook.PlaytesterRpcServer({"playtester_port": hook_port}, fake_sm)

            listen_sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
            listen_sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
            listen_sock.bind(("127.0.0.1", 0))
            listen_sock.listen(8)
            listen_sock.settimeout(0.05)
            wire_port = listen_sock.getsockname()[1]
            stop_evt = threading.Event()

            def _serve():
                while not stop_evt.is_set():
                    try:
                        conn, _ = listen_sock.accept()
                    except socket.timeout:
                        continue
                    except OSError:
                        break
                    with conn:
                        rfile = conn.makefile("r", encoding="utf-8", errors="replace")
                        line = rfile.readline()
                        if line:
                            req = json.loads(line)
                            resp = srv._dispatch(req)
                            conn.sendall((json.dumps(hook._json_safe(resp)) + "\n").encode("utf-8"))

            t = threading.Thread(target=_serve, daemon=True)
            t.start()
            try:
                snap = {
                    "open_windows": [],
                    "modals": [],
                    "ui": {},
                    "space": {},
                    "skills_state": {},
                    "wallet_state": {},
                    "active_view": "hangar",
                    "client_build": "9990001",
                    "session": {"charid": 90000001},
                }

                class DummyProc:
                    pid = 5252
                    returncode = None

                    def poll(self):
                        return None

                runner = playtester.PlaytesterRunner.__new__(playtester.PlaytesterRunner)
                runner.worktree_dir = root
                runner.runtime_dir = mem_dir
                runner.current_run_dir = run_dir
                runner.staged_app = root / "EVE.app"
                runner.args = types.SimpleNamespace(silent=True)
                runner.ports = {"gateway": 26005, "http": 26004, "macho": 26000, "rpc": wire_port}
                runner.client_proc = None
                runner.rpc = playtester.InClientRpcBridge("127.0.0.1", wire_port, timeout=5.0)
                runner.memory = playtester.PlaytesterMemory(mem_dir, git_head="abc123", server_bin_mtime=1.0)
                runner.write_inclient_cfg = lambda: run_dir / "inclient.json"
                runner._crashmon_pids = lambda: set()

                def _step1_sleep(_ms):
                    evomu_site._record_guard_hit("wreck_rotation_guard", "Wreck.Prepare", "step1_wire_hit")

                with (
                    mock.patch.object(hook, "_install_flight_recorder_hooks"),
                    mock.patch.object(hook, "_install_warp_telemetry"),
                    mock.patch.object(hook, "_ensure_windowed_mode"),
                    mock.patch.object(hook, "_get_state_snapshot", return_value=snap),
                    mock.patch.object(hook, "_compute_state_diff", return_value={"ui_changed": False, "view_changed": False}),
                    mock.patch.object(hook, "_settle_secondary_view_transition"),
                    mock.patch.object(hook.H, "_sleep_sim_ms", create=True),
                    mock.patch.object(hook.H, "_sleep_ms", side_effect=_step1_sleep, create=True),
                    mock.patch.object(
                        hook.__builtin__,
                        "session",
                        _make_fake_session(stationid=60003760, shipid=2002),
                        create=True,
                    ),
                    mock.patch.object(playtester, "stage_playtester_client", return_value=stage_dir),
                    mock.patch.object(playtester, "mint_sso_jwt_via_server", return_value="tok"),
                    mock.patch.object(playtester.subprocess, "Popen", return_value=DummyProc()),
                ):
                    self.assertTrue(runner.start_client())
                    self.assertEqual(runner._guard_tracker.total_count, 1)
                    self.assertEqual(runner._guard_tracker.last_seq, 1)
                    self.assertFalse(runner._guard_tracker.client_guards_off)

                    # Execute Step 1 over real InClientRpcBridge so post-boot hit arrives inline (seq=2 > 1).
                    step_res = runner.rpc.call("execute_action", {"action": {"type": "wait", "wait_ms": 10, "strict_wait": True}})
                    runner._record_step_guard_hits(1, step_res)
                    runner._write_run_summary(step_num=1, final=True)

                    # Also verify _sync_initial_session_flight_calls fallback absorbs get_flight_recorder guard hits.
                    runner._guard_tracker = playtester._GuardHitTracker()
                    runner.client_proc = DummyProc()
                    runner._sync_initial_session_flight_calls({"client_build": "9990001"})
                    self.assertEqual(runner._guard_tracker.total_count, 2)

                run_sum = json.loads((run_dir / "run_summary.json").read_text(encoding="utf-8"))
                self.assertEqual(run_sum["guard_hits_count"], 2)
                self.assertEqual(
                    run_sum["guard_hits_by_guard"],
                    {"camera_dock_guard": 1, "wreck_rotation_guard": 1},
                )
            finally:
                stop_evt.set()
                t.join(timeout=2.0)
                listen_sock.close()
                try:
                    srv.sock.close()
                except Exception:
                    pass

    def test_playtester_runner_keeps_guards_on_and_records_telemetry(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            mem_dir = root / "runtime"
            run_dir = root / "run_01"
            step_dir = run_dir / "steps" / "step_00001"
            step_dir.mkdir(parents=True, exist_ok=True)
            stage_dir = root / "staged_client"
            (stage_dir / "bin64").mkdir(parents=True, exist_ok=True)
            (stage_dir / "bin64" / "exefile").write_text("#!/bin/sh\n", encoding="utf-8")

            runner = playtester.PlaytesterRunner.__new__(playtester.PlaytesterRunner)
            runner.worktree_dir = root
            runner.runtime_dir = mem_dir
            runner.current_run_dir = run_dir
            runner.staged_app = root / "EVE.app"
            runner.args = types.SimpleNamespace(silent=True)
            runner.ports = {"gateway": 26005, "http": 26004, "macho": 26000, "rpc": 26999}
            runner.client_proc = None
            runner.memory = playtester.PlaytesterMemory(mem_dir, git_head="abc123", server_bin_mtime=1.0)
            runner.write_inclient_cfg = lambda: run_dir / "inclient.json"
            runner._sync_initial_session_flight_calls = lambda boot: None

            launched_envs = []

            class DummyProc:
                pid = 4242
                returncode = None

                def poll(self):
                    return None

            runner.rpc = mock.MagicMock()
            runner.rpc.ping.return_value = True
            runner.rpc.call.side_effect = lambda cmd, params=None, timeout=20.0: (
                {
                    "session": {"charid": 90000001},
                    "active_view": "hangar",
                    "flight_recorder": {
                        "guard_hits": [{"seq": 1, "guard": "camera_dock_guard", "function": "F", "reason": "r", "time": 1.0}],
                        "guard_summary": {"client_guards_off": False},
                    },
                }
                if cmd == "bootstrap_session"
                else {"guard_hits": [], "guard_summary": {"client_guards_off": False}}
            )

            def _fake_popen(cmd, cwd=None, stdout=None, stderr=None, env=None, start_new_session=True):
                launched_envs.append(dict(env or {}))
                return DummyProc()

            with (
                mock.patch.dict(os.environ, {guard_registry.DISABLE_SERVER_GUARDS_ENV: "1"}),
                mock.patch.object(playtester, "stage_playtester_client", return_value=stage_dir),
                mock.patch.object(playtester, "mint_sso_jwt_via_server", return_value="tok"),
                mock.patch.object(playtester.subprocess, "Popen", side_effect=_fake_popen),
            ):
                self.assertTrue(runner.start_client())

            self.assertEqual(len(launched_envs), 1)
            self.assertNotIn(guard_registry.DISABLE_SERVER_GUARDS_ENV, launched_envs[0])

            exec_res = {
                "action_ok": True,
                "guard_hits": [
                    {"seq": 2, "guard": "wreck_rotation_guard", "function": "Wreck.Prepare", "reason": "model_is_none", "time": 2.0}
                ],
                "guard_summary": {"client_guards_off": False},
            }
            runner._record_step_guard_hits(1, exec_res)
            (step_dir / "exec_result.json").write_text(json.dumps(exec_res, indent=2), encoding="utf-8")
            runner.memory.apply_agent_decision(
                1,
                {"action": {"type": "wait", "target": "10"}, "observation": "ok"},
                exec_res,
            )
            runner._write_run_summary(step_num=1, final=True)

            exec_disk = json.loads((step_dir / "exec_result.json").read_text(encoding="utf-8"))
            self.assertEqual(exec_disk["guard_hit_count"], 1)
            self.assertEqual(exec_disk["guard_summary"]["client_guards_off"], False)
            self.assertEqual(exec_disk["guard_summary"]["guard_hits_count"], 2)

            run_sum = json.loads((run_dir / "run_summary.json").read_text(encoding="utf-8"))
            self.assertFalse(run_sum["client_guards_off"])
            self.assertEqual(run_sum["guard_hits_count"], 2)
            self.assertEqual(run_sum["guard_hits_by_guard"], {"camera_dock_guard": 1, "wreck_rotation_guard": 1})
            self.assertTrue(run_sum["final"])

            mem_disk = json.loads((mem_dir / "memory.json").read_text(encoding="utf-8"))
            self.assertEqual(mem_disk["recent_actions"][-1]["guard_hit_count"], 1)
            self.assertEqual(mem_disk["last_run_summary"]["guard_hits_count"], 2)

    def test_playtester_runner_resets_guard_tracker_across_client_restart(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            mem_dir = root / "runtime"
            run_dir = root / "run_02"
            run_dir.mkdir(parents=True, exist_ok=True)
            stage_dir = root / "staged_client"
            (stage_dir / "bin64").mkdir(parents=True, exist_ok=True)
            (stage_dir / "bin64" / "exefile").write_text("#!/bin/sh\n", encoding="utf-8")

            runner = playtester.PlaytesterRunner.__new__(playtester.PlaytesterRunner)
            runner.worktree_dir = root
            runner.runtime_dir = mem_dir
            runner.current_run_dir = run_dir
            runner.staged_app = root / "EVE.app"
            runner.args = types.SimpleNamespace(silent=True)
            runner.ports = {"gateway": 26005, "http": 26004, "macho": 26000, "rpc": 26997}
            runner.client_proc = None
            runner.memory = playtester.PlaytesterMemory(mem_dir, git_head="abc123", server_bin_mtime=1.0)
            runner.write_inclient_cfg = lambda: run_dir / "inclient.json"
            runner._sync_initial_session_flight_calls = lambda boot: None
            runner._crashmon_pids = lambda: set()

            class DummyProc:
                pid = 4343
                returncode = None

                def poll(self):
                    return None

            session_idx = [0]
            runner.rpc = mock.MagicMock()
            runner.rpc.ping.return_value = True

            def _rpc_side_effect(cmd, params=None, timeout=20.0):
                if cmd == "bootstrap_session":
                    session_idx[0] += 1
                    return {
                        "session": {"charid": 90000001},
                        "active_view": "hangar",
                        "flight_recorder": {
                            "guard_hits": [
                                {
                                    "seq": 1,
                                    "guard": "camera_dock_guard",
                                    "function": "Boot.Session%d" % session_idx[0],
                                    "reason": "r",
                                    "time": float(session_idx[0]),
                                }
                            ],
                            "guard_summary": {"client_guards_off": False},
                        },
                    }
                return {"guard_hits": [], "guard_summary": {"client_guards_off": False}}

            runner.rpc.call.side_effect = _rpc_side_effect

            with (
                mock.patch.object(playtester, "stage_playtester_client", return_value=stage_dir),
                mock.patch.object(playtester, "mint_sso_jwt_via_server", return_value="tok"),
                mock.patch.object(playtester.subprocess, "Popen", return_value=DummyProc()),
            ):
                self.assertTrue(runner.start_client())
                runner._record_step_guard_hits(
                    1,
                    {
                        "action_ok": True,
                        "guard_hits": [
                            {"seq": 2, "guard": "wreck_rotation_guard", "function": "Wreck.Prepare", "reason": "m", "time": 2.0}
                        ],
                        "guard_summary": {"client_guards_off": False},
                    },
                )
                self.assertEqual(runner._guard_tracker.total_count, 2)
                self.assertEqual(runner._guard_tracker.last_seq, 2)

                # Restart client: process closes, seq resets back to 1 in the new client.
                runner.client_proc = None
                runner.stop_client()
                self.assertEqual(runner._guard_tracker.session_gen, 1)
                self.assertEqual(runner._guard_tracker.last_seq, 0)

                self.assertTrue(runner.start_client())
                runner._record_step_guard_hits(
                    2,
                    {
                        "action_ok": True,
                        "guard_hits": [
                            {"seq": 2, "guard": "wreck_rotation_guard", "function": "Wreck.Prepare", "reason": "m2", "time": 3.0}
                        ],
                        "guard_summary": {"client_guards_off": False},
                    },
                )
                runner._write_run_summary(step_num=2, final=True)

            run_sum = json.loads((run_dir / "run_summary.json").read_text(encoding="utf-8"))
            self.assertEqual(run_sum["guard_hits_count"], 4)
            self.assertEqual(
                run_sum["guard_hits_by_guard"],
                {"camera_dock_guard": 2, "wreck_rotation_guard": 2},
            )

    def test_scenario_runner_disables_server_guards_and_records_result_json(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            scen_path = root / "scen.json"
            scen_path.write_text(
                json.dumps({
                    "id": "guard_check",
                    "title": "Guard Check Scenario",
                    "steps": [
                        {
                            "id": "s1",
                            "action": {"type": "wait", "target": "10"},
                            "checks": {},
                        }
                    ],
                }),
                encoding="utf-8",
            )
            scen = playtester.load_scenario_file(scen_path)
            out_dir = root / "out"
            run_dir = root / "run"
            run_dir.mkdir(parents=True, exist_ok=True)
            (run_dir / "client_logs").mkdir(parents=True, exist_ok=True)
            (run_dir / "server.log").write_text("", encoding="utf-8")

            stage_dir = root / "staged_client"
            (stage_dir / "bin64").mkdir(parents=True, exist_ok=True)
            (stage_dir / "bin64" / "exefile").write_text("#!/bin/sh\n", encoding="utf-8")

            approved_entry = dict(guard_registry.BEHAVIOUR_GUARDS_BY_ID["base_hangar_behaviour_guard"])
            approved_entry["classification"] = guard_registry.CLASSIFICATION_CLIENT_ONLY
            approved_entry["client_only_case"] = "Approved test case"
            approved_entry["owner_approved"] = True

            runner = playtester.ScenarioRunner.__new__(playtester.ScenarioRunner)
            runner.worktree_dir = root
            runner.current_run_dir = run_dir
            runner.out_dir = out_dir
            out_dir.mkdir(parents=True, exist_ok=True)
            runner.staged_app = root / "EVE.app"
            runner.world_db_path = root / "missing_world.sqlite"
            runner.args = types.SimpleNamespace(silent=True)
            runner.ports = {"gateway": 26005, "http": 26004, "macho": 26000, "rpc": 26998}
            runner.client_proc = None
            runner.server_proc = None
            runner._gm_bridge_conn = None
            runner._gm_bridge_sm = None
            runner._session_flight_calls = []
            runner._session_flight_seqs = set()
            runner._active_declared_setup_steps = []
            runner._active_expected_characters = []
            runner._active_starting_state = {}
            runner._last_boot_result = {}
            runner._scenario_auth_params = lambda: ("demo", "demo-secret", 90000001, "Demo Pilot")
            runner.write_inclient_cfg = lambda: run_dir / "inclient.json"
            runner.stop_client = lambda: None
            runner.stop_server = lambda: None
            runner._close_gm_bridge = lambda: None
            runner.start_server = lambda *a, **kw: True
            runner._ensure_starting_state = lambda scen_cfg: []
            runner._record_session_flight_calls = lambda calls: None
            runner._capture_window_screenshot = lambda *a, **k: None

            launched_envs = []

            class DummyProc:
                pid = 5151
                returncode = None

                def poll(self):
                    return None

            runner.rpc = mock.MagicMock()
            runner.rpc.ping.return_value = True

            def _rpc_handler(cmd, params=None, timeout=20.0):
                if cmd == "bootstrap_session":
                    return {
                        "ok": True,
                        "session": {"charid": 90000001},
                        "active_view": "hangar",
                        "flight_recorder": {
                            "macho_calls": [],
                            "guard_hits": [],
                            "guard_summary": {"client_guards_off": True},
                        },
                    }
                if cmd == "execute_action":
                    return {
                        "action_ok": True,
                        "post_state": {"client_build": "9990001", "session": {"charid": 90000001}},
                        "flight_recorder": {
                            "macho_calls": [],
                            "scatters_observed": [],
                            "log_exceptions": [],
                            "quasar_errors": [],
                            "macho_exceptions": [],
                        },
                        "guard_hits": [
                            {
                                "seq": 1,
                                "guard": "base_hangar_behaviour_guard",
                                "function": "BaseHangarShipBehaviour.SetShipDamage",
                                "reason": "stale_ship_id",
                                "time": 10.0,
                            }
                        ],
                        "guard_summary": {"client_guards_off": True},
                    }
                if cmd == "get_guard_hits":
                    return {"ok": True, "guard_hits": [], "guard_summary": {"client_guards_off": True}}
                return {"ok": True, "macho_calls": []}

            runner.rpc.call.side_effect = _rpc_handler

            def _fake_popen(cmd, cwd=None, stdout=None, stderr=None, env=None, start_new_session=True):
                launched_envs.append(dict(env or {}))
                return DummyProc()

            with (
                mock.patch.dict(os.environ, {}, clear=False),
                mock.patch.dict(guard_registry.BEHAVIOUR_GUARDS_BY_ID, {"base_hangar_behaviour_guard": approved_entry}),
                mock.patch.object(playtester, "stage_playtester_client", return_value=stage_dir),
                mock.patch.object(playtester, "mint_sso_jwt_via_server", return_value="tok"),
                mock.patch.object(playtester.subprocess, "Popen", side_effect=_fake_popen),
            ):
                os.environ.pop(guard_registry.DISABLE_SERVER_GUARDS_ENV, None)
                orig_start = runner.start_client

                def _mock_start_client():
                    ok = playtester.ScenarioRunner.start_client(runner)
                    if ok:
                        runner._last_boot_result = runner.rpc.call("bootstrap_session", {})
                    return ok

                runner.start_client = _mock_start_client
                runner.scenario_paths = [scen_path]
                rc = runner.run_scenarios()

            self.assertEqual(rc, 0)
            self.assertEqual(len(launched_envs), 1)
            self.assertEqual(launched_envs[0].get(guard_registry.DISABLE_SERVER_GUARDS_ENV), "1")

            res = json.loads((out_dir / "result.json").read_text(encoding="utf-8"))
            self.assertTrue(res["client_guards_off"])
            self.assertEqual(res["guard_hits_count"], 1)
            self.assertEqual(res["guard_hits_by_guard"], {"base_hangar_behaviour_guard": 1})
            self.assertEqual(res["client_only_guard_hits"], 1)
            self.assertEqual(res["client_only_guard_hits_by_guard"], {"base_hangar_behaviour_guard": 1})
            j = res["journeys"]["guard_check"]
            self.assertTrue(j["client_guards_off"])
            self.assertEqual(j["client_only_guard_hits"], 1)
            self.assertEqual(j["steps"][0]["guard_hits_count"], 1)

    def test_scenario_runner_wait_until_and_timeout_retain_guard_hits(self):
        runner = playtester.ScenarioRunner.__new__(playtester.ScenarioRunner)
        runner._default_target_char_id = lambda: 90000001
        runner.rpc = mock.MagicMock()
        tick_responses = iter([
            {
                "action_ok": True,
                "post_state": {"active_view": "hangar", "open_windows": []},
                "flight_recorder": {
                    "macho_calls": [],
                    "scatters_observed": [],
                    "log_exceptions": [],
                    "quasar_errors": [],
                    "macho_exceptions": [],
                },
                "guard_hits": [
                    {"seq": 2, "guard": "wreck_rotation_guard", "function": "Wreck.Prepare", "reason": "tick1", "time": 2.0}
                ],
                "guard_summary": {"client_guards_off": True},
            },
            {
                "action_ok": True,
                "post_state": {"active_view": "space", "open_windows": ["space_hud"]},
                "flight_recorder": {
                    "macho_calls": [],
                    "scatters_observed": [],
                    "log_exceptions": [],
                    "quasar_errors": [],
                    "macho_exceptions": [],
                },
                "guard_hits": [
                    {"seq": 3, "guard": "probe_tracker_guard", "function": "ProbeTracker.OnProbesIdle", "reason": "tick2", "time": 3.0}
                ],
                "guard_summary": {"client_guards_off": True},
            },
        ])
        runner.rpc.call.side_effect = lambda cmd, params=None, timeout=20.0: next(tick_responses)
        initial_res = {
            "action_ok": True,
            "flight_recorder": {
                "macho_calls": [],
                "scatters_observed": [],
                "log_exceptions": [],
                "quasar_errors": [],
                "macho_exceptions": [],
            },
            "guard_hits": [
                {"seq": 1, "guard": "camera_dock_guard", "function": "ViewStateSvc._OpenView", "reason": "init", "time": 1.0}
            ],
            "guard_summary": {"client_guards_off": True},
        }
        step_wait = {"wait_until": {"checks": {"expect_window_open": "space_hud"}, "timeout_ms": 5000, "poll_interval_ms": 250}}
        merged_res, merged_state = runner._execute_wait_until(
            step_wait,
            {"active_view": "hangar", "open_windows": []},
            {},
            initial_res=initial_res,
            initial_state={"active_view": "hangar", "open_windows": []},
        )
        self.assertEqual(merged_state["active_view"], "space")
        self.assertEqual(merged_res["guard_hit_count"], 3)
        self.assertEqual(
            [h["guard"] for h in merged_res["guard_hits"]],
            ["camera_dock_guard", "wreck_rotation_guard", "probe_tracker_guard"],
        )
        self.assertEqual(merged_res["guard_summary"]["guard_hits_count"], 3)
        self.assertEqual(merged_res["flight_recorder"]["guard_summary"]["guard_hits_count"], 3)

        # Timeout path must also retain both initial_res and tick hits.
        runner.rpc.call.side_effect = lambda cmd, params=None, timeout=20.0: {
            "action_ok": True,
            "post_state": {"active_view": "hangar", "open_windows": []},
            "flight_recorder": {
                "macho_calls": [],
                "scatters_observed": [],
                "log_exceptions": [],
                "quasar_errors": [],
                "macho_exceptions": [],
            },
            "guard_hits": [
                {"seq": 2, "guard": "wreck_rotation_guard", "function": "Wreck.Prepare", "reason": "timeout_tick", "time": 2.0}
            ],
            "guard_summary": {"client_guards_off": True},
        }
        timed_res, _ = runner._execute_wait_until(
            {"wait_until": {"checks": {"expect_window_open": "never_opens"}, "timeout_ms": 1, "poll_interval_ms": 250}},
            {"active_view": "hangar", "open_windows": []},
            {},
            initial_res=initial_res,
            initial_state={"active_view": "hangar", "open_windows": []},
        )
        self.assertFalse(timed_res["action_ok"])
        self.assertTrue(timed_res["wait_until_timed_out"])
        self.assertEqual(timed_res["guard_hit_count"], 2)
        self.assertEqual(timed_res["flight_recorder"]["guard_summary"]["guard_hits_count"], 2)

        # run_scenarios failing step must still poll get_guard_hits in finally before stop_client().
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            scen_path = root / "fail_scen.json"
            scen_path.write_text(
                json.dumps({
                    "id": "timeout_poll_check",
                    "title": "Timeout Poll Check",
                    "steps": [
                        {
                            "id": "s_fail",
                            "action": {"type": "wait", "target": "10"},
                            "checks": {"expect_window_open": "impossible_wnd"},
                        }
                    ],
                }),
                encoding="utf-8",
            )
            scen = playtester.load_scenario_file(scen_path)
            scen["path"] = scen_path
            out_dir = root / "out"
            out_dir.mkdir(parents=True, exist_ok=True)
            run_dir = root / "run"
            (run_dir / "client_logs").mkdir(parents=True, exist_ok=True)
            (run_dir / "server.log").write_text("", encoding="utf-8")

            sr = playtester.ScenarioRunner.__new__(playtester.ScenarioRunner)
            sr.worktree_dir = root
            sr.current_run_dir = run_dir
            sr.out_dir = out_dir
            sr.staged_app = root / "EVE.app"
            sr.world_db_path = root / "missing.sqlite"
            sr.args = types.SimpleNamespace(silent=True, foreground=False)
            sr.screenshot_max_dim = 1024
            sr.ports = {"gateway": 26005, "http": 26004, "macho": 26000, "rpc": 26996}
            sr.client_proc = None
            sr.server_proc = None
            sr._session_flight_calls = []
            sr._session_flight_seqs = set()
            sr._active_declared_setup_steps = []
            sr._active_expected_characters = []
            sr._active_starting_state = {}
            sr._last_boot_result = {
                "ok": True,
                "session": {"charid": 90000001},
                "active_view": "hangar",
                "flight_recorder": {"macho_calls": [], "guard_hits": [], "guard_summary": {"client_guards_off": True}},
            }
            sr._scenario_auth_params = lambda: ("demo", "demo-secret", 90000001, "Demo Pilot")
            sr.start_server = lambda *a, **kw: True
            sr.start_client = lambda *a, **kw: True
            sr.stop_client = lambda: None
            sr.stop_server = lambda: None
            sr._close_gm_bridge = lambda: None
            sr._ensure_starting_state = lambda scen_cfg: []
            sr._record_session_flight_calls = lambda calls: None
            sr._capture_failure_screenshot = lambda p: None
            sr._run_destiny_parity_check = lambda logs: None
            sr.rpc = mock.MagicMock()
            rpc_cmds = []

            def _sr_rpc(cmd, params=None, timeout=20.0):
                rpc_cmds.append(cmd)
                if cmd == "execute_action":
                    return {
                        "action_ok": True,
                        "post_state": {"active_view": "hangar", "client_build": "9990001"},
                        "flight_recorder": {"macho_calls": [], "scatters_observed": [], "log_exceptions": [], "quasar_errors": [], "macho_exceptions": []},
                        "guard_hits": [{"seq": 1, "guard": "camera_dock_guard", "function": "ViewStateSvc._OpenView", "reason": "step", "time": 1.0}],
                        "guard_summary": {"client_guards_off": True},
                    }
                if cmd == "get_guard_hits":
                    return {
                        "ok": True,
                        "guard_hits": [{"seq": 2, "guard": "probe_tracker_guard", "function": "ProbeTracker.OnProbesIdle", "reason": "after_fail", "time": 2.0}],
                        "guard_summary": {"client_guards_off": True},
                    }
                return {"ok": True}

            sr.rpc.call.side_effect = _sr_rpc
            scen_res, _meta = sr.run_single_scenario(scen)
            self.assertFalse(scen_res["passed"])
            self.assertIn("get_guard_hits", rpc_cmds)
            self.assertEqual(scen_res["guard_hits_count"], 2)
            self.assertEqual(
                scen_res["guard_hits_by_guard"],
                {"camera_dock_guard": 1, "probe_tracker_guard": 1},
            )

            # P2-1: wait_until without guard_summary must not synthesize client_guards_off=False.
            sr_p2 = playtester.ScenarioRunner.__new__(playtester.ScenarioRunner)
            sr_p2._default_target_char_id = lambda: 90000001
            sr_p2.rpc = mock.MagicMock()
            sr_p2.rpc.call.return_value = {
                "action_ok": True,
                "post_state": {"active_view": "space", "open_windows": ["space_hud"]},
                "flight_recorder": {
                    "macho_calls": [],
                    "scatters_observed": [],
                    "log_exceptions": [],
                    "quasar_errors": [],
                    "macho_exceptions": [],
                },
            }
            p2_res, _ = sr_p2._execute_wait_until(
                {"wait_until": {"checks": {"expect_window_open": "space_hud"}, "timeout_ms": 2000}},
                {"active_view": "hangar", "open_windows": []},
                {},
                initial_res=None,
                initial_state={"active_view": "hangar", "open_windows": []},
            )
            self.assertNotIn("guard_summary", p2_res)
            self.assertNotIn("guard_summary", p2_res["flight_recorder"])
            p2_tracker = playtester._GuardHitTracker()
            p2_tracker.client_guards_off = True
            p2_tracker.absorb_payload(p2_res)
            self.assertTrue(p2_tracker.client_guards_off)

            # P2-4: gm_bridge step without wait_until must poll get_guard_hits in-step.
            gm_scen_path = root / "gm_scen.json"
            gm_scen_path.write_text(
                json.dumps({
                    "id": "gm_step_poll",
                    "title": "GM Step Poll Check",
                    "steps": [
                        {
                            "id": "s_gm",
                            "setup": True,
                            "action": {"type": "slash_command", "command": "/tr 90000001 34 1"},
                            "checks": {},
                        }
                    ],
                }),
                encoding="utf-8",
            )
            gm_scen = playtester.load_scenario_file(gm_scen_path)
            gm_scen["path"] = gm_scen_path
            gm_cmds = []
            sr._should_dispatch_via_gm_bridge = lambda act, act_type: act_type == "slash_command"
            sr._execute_gm_or_time_control_via_bridge = lambda act, act_type, cid: {
                "action_ok": True,
                "flight_recorder": {"macho_calls": [], "scatters_observed": [], "log_exceptions": [], "quasar_errors": [], "macho_exceptions": []},
            }

            def _gm_rpc(cmd, params=None, timeout=20.0):
                gm_cmds.append(cmd)
                if cmd == "get_state":
                    return {"post_state": {"active_view": "hangar", "client_build": "9990001"}}
                if cmd == "get_guard_hits":
                    return {
                        "ok": True,
                        "guard_hits": [{"seq": 1, "guard": "camera_dock_guard", "function": "ViewStateSvc._OpenView", "reason": "gm_side_effect", "time": 1.0}],
                        "guard_summary": {"client_guards_off": True},
                    }
                return {"ok": True}

            sr.rpc.call.side_effect = _gm_rpc
            gm_res, _ = sr.run_single_scenario(gm_scen)
            self.assertTrue(gm_res["passed"])
            self.assertGreaterEqual(gm_cmds.count("get_guard_hits"), 1)
            self.assertEqual(gm_res["steps"][0]["guard_hits_count"], 1)

    def test_scenario_runner_fails_closed_when_startup_or_telemetry_missing(self):
        for case_name in ("start_server_failed", "start_client_failed", "missing_guard_summary"):
            with tempfile.TemporaryDirectory() as td:
                root = Path(td)
                scen_path = root / "fail_closed_scen.json"
                scen_path.write_text(
                    json.dumps({
                        "id": f"fc_{case_name}",
                        "title": "Fail Closed Check",
                        "steps": [{"id": "s1", "action": {"type": "wait", "target": "10"}, "checks": {}}],
                    }),
                    encoding="utf-8",
                )
                out_dir = root / "out"
                run_dir = root / "run"
                (run_dir / "client_logs").mkdir(parents=True, exist_ok=True)
                (run_dir / "server.log").write_text("", encoding="utf-8")

                sr = playtester.ScenarioRunner.__new__(playtester.ScenarioRunner)
                sr.worktree_dir = root
                sr.current_run_dir = run_dir
                sr.out_dir = out_dir
                sr.staged_app = root / "EVE.app"
                sr.world_db_path = root / "missing.sqlite"
                sr.args = types.SimpleNamespace(silent=True, foreground=False)
                sr.screenshot_max_dim = 1024
                sr.ports = {"gateway": 26005, "http": 26004, "macho": 26000, "rpc": 26995}
                sr.client_proc = None
                sr.server_proc = None
                sr._session_flight_calls = []
                sr._session_flight_seqs = set()
                sr._active_declared_setup_steps = []
                sr._active_expected_characters = []
                sr._active_starting_state = {}
                sr._last_boot_result = {}
                sr._scenario_auth_params = lambda: ("demo", "demo-secret", 90000001, "Demo Pilot")
                sr.stop_client = lambda: None
                sr.stop_server = lambda: None
                sr._close_gm_bridge = lambda: None
                sr._ensure_starting_state = lambda scen_cfg: []
                sr._record_session_flight_calls = lambda calls: None
                sr._capture_failure_screenshot = lambda p: None
                sr._run_destiny_parity_check = lambda logs: None
                sr.scenario_paths = [scen_path]
                sr.rpc = mock.MagicMock()

                if case_name == "start_server_failed":
                    sr.start_server = lambda *a, **kw: False
                    sr.start_client = lambda *a, **kw: True
                elif case_name == "start_client_failed":
                    sr.start_server = lambda *a, **kw: True
                    sr.start_client = lambda *a, **kw: False
                else:
                    sr.start_server = lambda *a, **kw: True
                    sr.start_client = lambda *a, **kw: True
                    sr._last_boot_result = {"ok": True, "session": {"charid": 90000001}, "active_view": "hangar"}
                    sr.rpc.call.side_effect = lambda cmd, params=None, timeout=20.0: (
                        {"action_ok": True, "post_state": {"client_build": "9990001", "active_view": "hangar"}, "flight_recorder": {}}
                        if cmd == "execute_action"
                        else {}
                    )

                sr.run_scenarios()
                res = json.loads((out_dir / "result.json").read_text(encoding="utf-8"))
                self.assertFalse(res["client_guards_off"], case_name)
                self.assertFalse(res["journeys"][f"fc_{case_name}"]["client_guards_off"], case_name)

    def test_inclient_driver_and_run_journeys_attestation_telemetry(self):
        drv = _load_py2_harness_module("evomu_inclient_driver.py", stub_helpers=False)
        rj = _load_run_journeys_module()
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            stage_dir = root / "stage"
            exe_path = stage_dir / "bin64" / "exefile"
            exe_path.parent.mkdir(parents=True, exist_ok=True)
            exe_path.write_text("#!/bin/sh\n", encoding="utf-8")

            launched_envs = []

            class DummyProc:
                pid = 6161

            with (
                mock.patch.object(rj, "stage_real_client", return_value=(str(stage_dir), str(exe_path))),
                mock.patch.object(rj, "_pids_matching", return_value=set()),
                mock.patch.object(rj.subprocess, "Popen", side_effect=lambda *a, **kw: (launched_envs.append(dict(kw.get("env") or {})), DummyProc())[1]),
            ):
                rj.launch_real_client(
                    client_app="/tmp/EVE.app",
                    host="127.0.0.1",
                    macho_port=26000,
                    login="demo",
                    log_path=str(root / "cli.log"),
                )
            self.assertEqual(launched_envs[0].get(guard_registry.DISABLE_SERVER_GUARDS_ENV), "1")

            approved_entry = dict(guard_registry.BEHAVIOUR_GUARDS_BY_ID["base_hangar_behaviour_guard"])
            approved_entry["classification"] = guard_registry.CLASSIFICATION_CLIENT_ONLY
            approved_entry["client_only_case"] = "Approved test case"
            approved_entry["owner_approved"] = True

            sess = _make_fake_session(stationid=60003760, shipid=2002)
            sm = _make_fake_sm({
                "publicGatewaySvc": types.SimpleNamespace(),
                "stationSvc": types.SimpleNamespace(),
                "viewState": types.SimpleNamespace(GetCurrentViewInfo=lambda: types.SimpleNamespace(name="hangar")),
            })
            ipc_msgs = []
            fake_ipc = types.SimpleNamespace(
                notify=lambda p: ipc_msgs.append(p),
                request=lambda p, timeout=None: {"ok": True},
            )

            with (
                _isolated_evomu_site_env(
                    env_overrides={guard_registry.DISABLE_SERVER_GUARDS_ENV: "1"},
                    session_obj=sess,
                    sm_obj=sm,
                ),
                mock.patch.dict(guard_registry.BEHAVIOUR_GUARDS_BY_ID, {"base_hangar_behaviour_guard": approved_entry}),
                mock.patch.object(
                    drv,
                    "_wait_for_session",
                    side_effect=lambda *a, **kw: (
                        evomu_site._record_guard_hit("camera_dock_guard", "ViewStateSvc._OpenView", "boot_wait_hit"),
                        90000001,
                    )[1],
                ),
                mock.patch.object(drv, "_sync_quasar_gateway", return_value=types.SimpleNamespace()),
                mock.patch.object(drv, "_install_rpc_recorder", return_value=[None]),
                mock.patch.object(drv, "_snapshot_ship_fitted_item_ids", return_value=set()),
                mock.patch.object(drv, "_reset_baseline_state", return_value=None),
                mock.patch.object(drv.__builtin__, "sm", sm, create=True),
                mock.patch.object(drv.__builtin__, "session", sess, create=True),
            ):
                def _fake_launch(ctx):
                    evomu_site._record_guard_hit("base_hangar_behaviour_guard", "BaseHangarShipBehaviour.SetShipDamage", "stale_ship_id")
                    return (True, {"bridge_verified": True})

                def _fake_station(ctx):
                    return (True, {"bridge_verified": True})

                drv_out = root / "driver_out"
                with mock.patch.object(
                    drv,
                    "_JOURNEY_HANDLERS",
                    [("launch_login", _fake_launch), ("station_ui", _fake_station)],
                ):
                    outcomes = drv._execute_all_journeys(
                        {
                            "out_dir": str(drv_out),
                            "only_journeys": ["launch_login", "station_ui"],
                            "char_id": 90000001,
                        },
                        fake_ipc,
                    )

                boot_file = drv_out / "real_client_boot_telemetry.json"
                self.assertTrue(boot_file.exists())
                boot_data = json.loads(boot_file.read_text(encoding="utf-8"))
                self.assertEqual(boot_data["guard_hits_count"], 1)
                self.assertEqual(boot_data["attributed_to_journey"], "launch_login")
                self.assertTrue(any(m.get("cmd") == "boot_guard_telemetry" for m in ipc_msgs))

                self.assertTrue(outcomes["launch_login"]["client_guards_off"])
                self.assertEqual(outcomes["launch_login"]["guard_hits_count"], 2)
                self.assertEqual(outcomes["launch_login"]["guard_hits_by_guard"], {"base_hangar_behaviour_guard": 1, "camera_dock_guard": 1})
                self.assertEqual(outcomes["launch_login"]["client_only_guard_hits"], 1)
                self.assertEqual(outcomes["station_ui"]["guard_hits_count"], 0)

                srv_log = root / "server.log"
                srv_log.write_text("", encoding="utf-8")
                cli_log = root / "client.log"
                cli_log.write_text(
                    "[EVOMU_JOURNEY_START] id=launch_login\n"
                    "[EVOMU_JOURNEY_END] id=launch_login passed=True rpcs=1\n"
                    "[EVOMU_JOURNEY_START] id=station_ui\n"
                    "[EVOMU_JOURNEY_END] id=station_ui passed=True rpcs=1\n",
                    encoding="utf-8",
                )
                rj_out = root / "rj_out"
                rj_out.mkdir(parents=True, exist_ok=True)
                result, rc = rj.finalize_journey_run(
                    str(rj_out),
                    [{"id": "launch_login", "title": "Launch"}, {"id": "station_ui", "title": "Station"}],
                    str(srv_log),
                    [str(cli_log)],
                    "/tmp/EVE.app",
                    {"build": "9990001", "version": "V24.02"},
                    1,
                    True,
                    outcomes,
                    {},
                    boot_guard_telemetry=boot_data,
                )

                self.assertEqual(rc, 0)
                self.assertTrue(result["client_guards_off"])
                # Must equal 2 (boot hit attributed to launch_login + launch_login hit), never double-counted.
                self.assertEqual(result["guard_hits_count"], 2)
                self.assertEqual(
                    result["guard_hits_by_guard"],
                    {"base_hangar_behaviour_guard": 1, "camera_dock_guard": 1},
                )
                self.assertEqual(result["client_only_guard_hits"], 1)
                self.assertEqual(result["client_only_guard_hits_by_guard"], {"base_hangar_behaviour_guard": 1})
                self.assertEqual(result["journeys"]["launch_login"]["client_only_guard_hits"], 1)
                self.assertEqual(result["journeys"]["station_ui"]["guard_hits_count"], 0)

                # When launch_login is skipped via only_journeys, boot hits remain isolated from station_ui
                # and are folded into top-level totals from real_client_boot_telemetry.json.
                evomu_site.reset_guard_hits()
                drv_out2 = root / "driver_out_filtered"
                with mock.patch.object(
                    drv,
                    "_JOURNEY_HANDLERS",
                    [("launch_login", _fake_launch), ("station_ui", _fake_station)],
                ):
                    outcomes2 = drv._execute_all_journeys(
                        {
                            "out_dir": str(drv_out2),
                            "only_journeys": ["station_ui"],
                            "char_id": 90000001,
                        },
                        fake_ipc,
                    )
                boot_data2 = json.loads((drv_out2 / "real_client_boot_telemetry.json").read_text(encoding="utf-8"))
                self.assertIsNone(boot_data2["attributed_to_journey"])
                self.assertEqual(boot_data2["guard_hits_count"], 1)
                self.assertEqual(outcomes2["station_ui"]["guard_hits_count"], 0)
                rj_out2 = root / "rj_out_filtered"
                rj_out2.mkdir(parents=True, exist_ok=True)
                result2, rc2 = rj.finalize_journey_run(
                    str(rj_out2),
                    [{"id": "station_ui", "title": "Station"}],
                    str(srv_log),
                    [str(cli_log)],
                    "/tmp/EVE.app",
                    {"build": "9990001", "version": "V24.02"},
                    1,
                    True,
                    outcomes2,
                    {},
                    boot_guard_telemetry=boot_data2,
                )
                self.assertEqual(rc2, 0)
                self.assertEqual(result2["guard_hits_count"], 1)
                self.assertEqual(result2["guard_hits_by_guard"], {"camera_dock_guard": 1})
                self.assertEqual(result2["journeys"]["station_ui"]["guard_hits_count"], 0)

            # IpcCoordinator must accept boot_guard_telemetry directly without contacting Client 2.
            ipc_coord = rj.IpcCoordinator(
                "127.0.0.1",
                1,
                str(root / "c2.log"),
                {},
                server_log_path=str(root / "server.log"),
                out_dir=str(root),
            )
            try:
                ack = ipc_coord._handle_cmd({"cmd": "boot_guard_telemetry", "entry": {"guard_hits_count": 3}})
                self.assertEqual(ack, {"ok": True})
                self.assertEqual(ipc_coord.boot_guard_telemetry, {"guard_hits_count": 3})
            finally:
                ipc_coord.close()

            # P2-3: Unreported/empty outcomes must default client_guards_off to False, even if should_launch_real_client=True.
            rj_out3 = root / "rj_out_empty"
            rj_out3.mkdir(parents=True, exist_ok=True)
            empty_result, _ = rj.finalize_journey_run(
                str(rj_out3),
                [{"id": "launch_login", "title": "Launch"}],
                str(root / "server.log"),
                [],
                "/tmp/EVE.app",
                {"build": "9990001", "version": "V24.02"},
                0,
                True,
                {},
                {},
            )
            self.assertFalse(empty_result["client_guards_off"])
            self.assertFalse(empty_result["journeys"]["launch_login"]["client_guards_off"])


class TestTrack3StateCheckedUserErrorRejections(unittest.TestCase):
    """State-verified UserError oracle + client telemetry tests for #1539 Track 3."""

    @staticmethod
    def _eval_step_for(
        *,
        action,
        exec_res,
        ui_snapshot,
    ):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            qdir = root / "queue"
            sdir = root / "step_1"
            qdir.mkdir()
            sdir.mkdir()
            shot = root / "shot.png"
            shot.write_bytes(b"png")
            tb = root / "client_tracebacks.log"
            tb.write_text("", encoding="utf-8")
            srv = root / "server.log"
            srv.write_text("", encoding="utf-8")
            mem = playtester.PlaytesterMemory(root, git_head="deadbeef")
            oracle = playtester.PlaytesterBugOracle(root, qdir, mem, sync_github=False)
            queued = oracle.evaluate_step(
                step_num=1,
                git_head="deadbeef",
                decision={"action": action, "bug_report": {"should_file": False}},
                exec_res=exec_res,
                ui_snapshot=ui_snapshot,
                screenshot_path=shot,
                burst_paths=[],
                traceback_log=tb,
                server_log=srv,
                step_dir=sdir,
            )
            return queued, list(oracle.last_user_error_exemptions or [])

    def test_retired_markers_and_ratchet_constants(self):
        retired = (
            "targettoofar",
            "targetoutofrange",
            "targetnotlocked",
            "warpdistancetooshort",
            "warptooshort",
            "shipalreadyinwarp",
            "shipinwarp",
            "notenoughcapacitor",
            "notenoughcargospace",
            "noammoloaded",
        )
        oracle = playtester.PlaytesterBugOracle
        self.assertEqual(guard_registry.MAX_BENIGN_USER_ERROR_MARKERS, 0)
        self.assertEqual(len(oracle.BENIGN_USER_ERROR_MARKERS), 0)
        self.assertEqual(oracle.BENIGN_USER_ERROR_MARKERS, ())
        retired_t3b = (
            "notenoughcpu",
            "notenoughpower",
            "notenoughcapacitortoonline",
            "moduleoffline",
            "moduleisreloading",
            "modulealreadyactive",
            "moduleinreactivationdelay",
            "cannotunfitinspace",
            "cannotfitinspace",
            "cannotloadnotenoughcharges",
            "fleetcannotdoinstation",
            "cantactivateinwarp",
            "weaponstimeractive",
            "cantdockwhilemoduleactive",
            "cantmovewhilemoduleactive",
            "warpscrambled",
            "sessionchangetimeractive",
            "warpdistancetooclose",
            "notcloseenoughtojump",
            "outsidedockingperimeter",
            "dockingapproach",
        )
        retired_t3c = (
            "inventorynotaccessible",
            "dockingrequestdenied",
            "alreadyhaveshipinstation",
            "cannotplaceactiveshipinanotherhangar",
            "targetnotfound",
            "targetingfailed",
            "invalidtarget",
            "warpdestinationgone",
            "cannot fire doomsday at own ship",
            "lancefiringlockactive",
            "notenoughdronebayspace",
            "notenoughspecialbayspace",
            "nodronemanagementabilitiesleft",
            "incompatibleammo",
            "cantfittomany",
            "fittingvalidationfailed",
            "fittinghasskillprerequisites",
            "cannotrefitwithweaponstimer",
            "skillprerequisitenotmet",
            "queuecannotplaceskillbeforerequirements",
            "skillalreadyknown",
        )
        retired_t3d = (
            "cantdeployblocked",
            "corporationtooyoungtoanchor",
            "tooclosetostructureorstation",
            "deploymenttooclosetogate",
            "deploymenttooclosetostation",
            "deploymenttooclosetostructure",
            "deploymenttooclosetosametype",
            "deploymenttooclosetocelestial",
            "structurenotoperational",
            "structurenotdockable",
            "structureserviceaccessdenied",
            "quantumcorerequired",
            "keepstarpersystemlimit",
        )
        v24_wire_aliases_t3d = {
            "notdockable": "StructureNotDockable",
            "cannotusefittinginstructurewithoutdeed": "QuantumCoreRequired",
            "cannotrepairinstructurewithoutdeed": "QuantumCoreRequired",
            "structuredockingdenied": "StructureServiceAccessDenied",
            "structureserviceunavailable": "StructureServiceUnavailable",
        }
        retired_t3e = (
            "couriernotatdestinationstation",
            "industryslotsfull",
            "agentnotcolocated",
            "insufficientfuel",
            "shipoutofboardingrange",
            "itemcannotbecontracted",
            "commands: [",
            "unknownslashcommand",
            "invalidslashargument",
            "windowblockedfromopening",
        )
        t3e_state_aliases = {
            "couriernotatdestinationstation": "CourierNotAtDestinationStation",
            "industryslotsfull": "IndustrySlotsFull",
            "maxfactoryslotusagereached": "IndustrySlotsFull",
            "maxresearchfacilityslotusagereached": "IndustrySlotsFull",
            "agentnotcolocated": "AgentNotCoLocated",
            "insufficientfuel": "InsufficientFuel",
            "shipoutofboardingrange": "ShipOutOfBoardingRange",
            "itemcannotbecontracted": "ItemCannotBeContracted",
            "unknownslashcommand": "UnknownSlashCommand",
            "invalidslashargument": "InvalidSlashArgument",
            "invalidslasharguments": "InvalidSlashArgument",
            "windowblockedfromopening": "WindowBlockedFromOpening",
        }
        for marker in retired + retired_t3b + retired_t3c + retired_t3d + retired_t3e:
            self.assertNotIn(marker, oracle.BENIGN_USER_ERROR_MARKERS)
            self.assertNotIn(marker, oracle.BENIGN_FLIGHT_FLOW_MARKERS)
        for marker in retired_t3c + retired_t3d:
            self.assertIn(marker, oracle._STATE_CHECKED_USER_ERROR_ALIASES)
            self.assertIn(oracle._STATE_CHECKED_USER_ERROR_ALIASES[marker], oracle._TRANSIENT_STATE_CHECKED_KEYS)
        for wire_k, canon_k in {**v24_wire_aliases_t3d, **t3e_state_aliases}.items():
            self.assertEqual(oracle._STATE_CHECKED_USER_ERROR_ALIASES.get(wire_k), canon_k)
            self.assertIn(canon_k, oracle._TRANSIENT_STATE_CHECKED_KEYS)
        self.assertIn("SlashCommandList", oracle._TRANSIENT_STATE_CHECKED_KEYS)
        self.assertNotIn("cantdockwhile", oracle.BENIGN_FLIGHT_FLOW_MARKERS)
        # Retired markers fail closed when ui_state is absent or empty.
        self.assertFalse(
            oracle.is_expected_user_error("UserError('NotEnoughCapacitorToOnline', {})", "", ui_state=None)
        )
        self.assertFalse(
            oracle.is_expected_user_error("UserError('NotEnoughCapacitorToOnline', {})", "", ui_state={})
        )
        self.assertFalse(
            oracle.is_expected_user_error(
                "UserError('CustomInfo', {'info': \"StructureNotOperational: Structure 1001 is in state 'NoCore' and cannot be controlled\"})",
                "",
                ui_state=None,
            )
        )

    def test_gh1208_warp_too_short_fails_closed_at_293316km_and_exempts_under_150km(self):
        oracle = playtester.PlaytesterBugOracle
        warp_action = {
            "type": "space_command",
            "target": "warp_to Caldari Navy Assembly Plant",
            "expected_ui_and_state_change": "UserError reject cleanly if < 150 km",
        }
        far_ui_state = {
            "session": {"charid": 90000001, "solarsystemid": 30000142, "shipid": 2002},
            "space": {
                "in_space": True,
                "nearby_balls": [
                    {
                        "item_id": 60003760,
                        "name": "Caldari Navy Assembly Plant",
                        "distance_m": 293316000.0,
                    }
                ],
            },
        }
        for err_key in ("WarpTooShort", "WarpDistanceTooShort"):
            far_exc = {
                "service": "beyonce",
                "method": "CmdWarpToStuff",
                "args": "('item', 60003760, 0.0)",
                "status": "ERR",
                "error": f"UserError('{err_key}', {{}})",
            }
            far_exec = {
                "action_ok": False,
                "action_error": f"Client action rejected with {far_exc['error']}",
                "warp_target_id": 60003760,
                "flight_recorder": {
                    "log_exceptions": [],
                    "quasar_errors": [],
                    "macho_exceptions": [far_exc],
                    "macho_calls": [far_exc],
                },
            }
            # Direct oracle: contradicting 293,316 km and missing state both fail closed.
            self.assertFalse(
                oracle.is_expected_user_error(far_exc, warp_action["expected_ui_and_state_change"], ui_state=far_ui_state, action=warp_action)
            )
            self.assertFalse(
                oracle.is_expected_user_error(far_exc, warp_action["expected_ui_and_state_change"], ui_state={}, action=warp_action)
            )
            # evaluate_step queues protocol_error even though expected_ui_and_state_change mentions "reject".
            queued, exs = self._eval_step_for(action=warp_action, exec_res=far_exec, ui_snapshot=far_ui_state)
            self.assertEqual(len(queued), 1)
            self.assertEqual(exs, [])
            # evaluate_scenario_checks rejects false WarpTooShort when distance >= 150,000 m.
            ok_s, fail_k, _ = playtester.evaluate_scenario_checks(
                {"no_error_reply": True},
                far_ui_state,
                far_ui_state,
                {"action_ok": True, "warp_target_id": 60003760, "flight_recorder": {"macho_exceptions": [far_exc], "macho_calls": [far_exc]}},
                context={"expected_text": "", "action": warp_action},
            )
            self.assertFalse(ok_s)
            self.assertEqual(fail_k, "no_error_reply")
            # analyze_flight_recorder_anomalies flags repeated false WarpTooShort/WarpDistanceTooShort calls.
            anoms = oracle.analyze_flight_recorder_anomalies(
                [dict(far_exc, seq=i) for i in range(1, 4)],
                ui_state=far_ui_state,
                action=warp_action,
            )
            self.assertEqual(len(anoms), 1)
            self.assertEqual(anoms[0]["kind"], "flight_recorder_rpc_anomaly")
            self.assertEqual(anoms[0]["non_ok_calls"], 3)

        # Confirming < 150,000 m state exempts cleanly AND recovers warp_target_id from exec_res.
        short_ui_state = {
            "session": {"charid": 90000001, "solarsystemid": 30000142, "shipid": 2002},
            "space": {
                "in_space": True,
                "nearby_balls": [
                    {"item_id": 60003760, "name": "Caldari Navy Assembly Plant", "distance_m": 120000.0}
                ],
            },
        }
        short_exc = {
            "service": "beyonce",
            "method": "WarpToObject",
            "error": "UserError('WarpTooShort', {})",
        }
        short_exec = {
            "action_ok": False,
            "action_error": "UserError('WarpTooShort', {})",
            "warp_target_id": 60003760,
            "flight_recorder": {
                "log_exceptions": [],
                "quasar_errors": [],
                "macho_exceptions": [short_exc],
                "macho_calls": [dict(short_exc, status="ERR")],
            },
        }
        queued_short, exs_short = self._eval_step_for(
            action={"type": "warp_to", "target": "Caldari Navy Assembly Plant"},
            exec_res=short_exec,
            ui_snapshot=short_ui_state,
        )
        self.assertEqual(queued_short, [])
        self.assertTrue(any(e.get("key") == "WarpTooShort" and e.get("verified") is True for e in exs_short))

    def test_gh1336_overload_target_not_locked_fails_closed_even_when_target_locked(self):
        oracle = playtester.PlaytesterBugOracle
        locked_ui = {"locked_targets": [90001234]}
        unlocked_ui = {"locked_targets": []}
        overload_exc = {
            "service": "dogmaIM",
            "method": "Overload",
            "args": "(100234567, 27)",
            "status": "ERR",
            "error": "UserError('TargetNotLocked', {})",
        }
        overload_exec = {
            "action_ok": False,
            "action_error": "Client action rejected with UserError('TargetNotLocked', {})",
            "flight_recorder": {
                "log_exceptions": [],
                "quasar_errors": [],
                "macho_exceptions": [overload_exc],
                "macho_calls": [overload_exc],
            },
        }
        overload_tb = (
            "Unhandled exception in <TaskletExt ctxt='ModuleButton.OnStateChange'>\n"
            "  File \"packages/dogma/client/dogmaLocation.py\", line 140, in Overload\n"
            "UserError: User error, msg=TargetNotLocked, dict={}\n"
        )
        # Never exempt TargetNotLocked from Overload (#1336), even if no targets are locked!
        for st in (locked_ui, unlocked_ui, {}):
            self.assertFalse(oracle.is_expected_user_error(overload_exc, "UserError reject", ui_state=st))
            self.assertTrue(oracle._is_unhandled_tasklet_traceback("Unhandled", overload_tb, ui_state=st))
            self.assertFalse(oracle.is_ignorable_client_traceback("Unhandled", overload_tb, "reject", ui_state=st))

        queued_ov, _ = self._eval_step_for(
            action={"type": "click_widget", "target": "ModuleButton_100234567", "expected_ui_and_state_change": "UserError reject"},
            exec_res=overload_exec,
            ui_snapshot=unlocked_ui,
        )
        self.assertEqual(len(queued_ov), 1)
        ok_ov, fail_ov, _ = playtester.evaluate_scenario_checks(
            {"no_error_reply": True},
            unlocked_ui,
            unlocked_ui,
            {"action_ok": True, "flight_recorder": overload_exec["flight_recorder"]},
            context={"expected_text": "reject"},
        )
        self.assertFalse(ok_ov)
        self.assertEqual(fail_ov, "no_error_reply")
        anoms_ov = oracle.analyze_flight_recorder_anomalies(
            [dict(overload_exc, seq=i) for i in range(1, 4)],
            ui_state=unlocked_ui,
        )
        self.assertEqual(len(anoms_ov), 1)

        # Normal Activate(mod, eff, target) exempts ONLY when target_id is genuinely not locked.
        act_exc = {
            "service": "dogmaIM",
            "method": "Activate",
            "args": "(100234567, 16, 90009999)",
            "status": "ERR",
            "error": "UserError('TargetNotLocked', {})",
        }
        ok_un, det_un = oracle.classify_expected_user_error(act_exc, "", ui_state={"locked_targets": [90001234]})
        self.assertTrue(ok_un)
        self.assertTrue(det_un["verified"])
        self.assertFalse(
            oracle.is_expected_user_error(act_exc, "", ui_state={"locked_targets": [90009999]})
        )

    def test_remaining_five_state_checked_errors_confirming_and_contradicting_states(self):
        oracle = playtester.PlaytesterBugOracle
        cases = (
            (
                "NotEnoughCargoSpace",
                {"error": "UserError('NotEnoughCargoSpace', {'volume': 50.0, 'available': 10.0})"},
                {"inventory_state": {"cargo_capacity_m3": 100.0, "cargo_used_m3": 90.0, "cargo_free_m3": 10.0}},
                {"inventory_state": {"cargo_capacity_m3": 100.0, "cargo_used_m3": 20.0, "cargo_free_m3": 80.0}},
                {"type": "move_cargo", "volume_m3": 50.0},
            ),
            (
                "NoAmmoLoaded",
                {"service": "dogmaIM", "method": "Activate", "args": "(55001, 16, 9001)", "error": "UserError('NoCharges', {})"},
                {"ship_state": {"modules": [{"item_id": 55001, "takes_charge": True, "has_charge": False, "charge_quantity": 0}]}},
                {"ship_state": {"modules": [{"item_id": 55001, "takes_charge": True, "has_charge": True, "charge_quantity": 40}]}},
                None,
            ),
            (
                "TargetTooFar_module",
                {"service": "dogmaIM", "method": "Activate", "args": "(55001, 16, 9001)", "error": "UserError('TargetOutOfRange', {})"},
                {
                    "space": {"in_space": True, "nearby_balls": [{"item_id": 9001, "distance_m": 25000.0}]},
                    "ship_state": {"modules": [{"item_id": 55001, "optimal_range_m": 8000.0, "falloff_m": 2000.0}]},
                },
                {
                    "space": {"in_space": True, "nearby_balls": [{"item_id": 9001, "distance_m": 10000.0}]},
                    "ship_state": {"modules": [{"item_id": 55001, "optimal_range_m": 8000.0, "falloff_m": 2000.0}]},
                },
                None,
            ),
            (
                "TargetTooFar_lock",
                {"service": "dogmaIM", "method": "AddTarget", "args": "(9001,)", "error": "UserError('TargetTooFar', {})"},
                {
                    "space": {"in_space": True, "nearby_balls": [{"item_id": 9001, "distance_m": 55000.0}]},
                    "ship_state": {"max_target_range_m": 40000.0},
                },
                {
                    "space": {"in_space": True, "nearby_balls": [{"item_id": 9001, "distance_m": 30000.0}]},
                    "ship_state": {"max_target_range_m": 40000.0},
                },
                None,
            ),
            (
                "NotEnoughCapacitor",
                {"service": "dogmaIM", "method": "Activate", "args": "(55001, 16, 9001)", "error": "UserError('NotEnoughEnergy', {})"},
                {
                    "ship_state": {
                        "capacitor_gj": 15.0,
                        "max_capacitor_gj": 300.0,
                        "modules": [{"item_id": 55001, "capacitor_need_gj": 35.0}],
                    }
                },
                {
                    "ship_state": {
                        "capacitor_gj": 200.0,
                        "max_capacitor_gj": 300.0,
                        "modules": [{"item_id": 55001, "capacitor_need_gj": 35.0}],
                    }
                },
                None,
            ),
            (
                "ShipInWarp",
                {"error": "UserError('ShipAlreadyInWarp', {})"},
                {"space": {"in_space": True, "ego": {"mode": 3, "fx_activations": ["effects.Warping"]}}},
                {"space": {"in_space": True, "ego": {"mode": 0, "fx_activations": []}}},
                None,
            ),
        )
        for label, err_obj, ok_state, bad_state, act in cases:
            with self.subTest(case=label):
                ok_hit, ok_det = oracle.classify_expected_user_error(
                    err_obj, "UserError reject", ui_state=ok_state, action=act
                )
                self.assertTrue(ok_hit, label)
                self.assertIsNotNone(ok_det)
                self.assertTrue(ok_det["verified"], label)
                self.assertFalse(
                    oracle.is_expected_user_error(err_obj, "UserError reject", ui_state=bad_state, action=act),
                    f"{label} contradicting state should fail closed",
                )
                self.assertFalse(
                    oracle.is_expected_user_error(err_obj, "UserError reject", ui_state=None, action=act),
                    f"{label} missing state should fail closed",
                )

    def test_select_live_skill_state_preserves_telemetry_when_merging(self):
        full_snap = {
            "space": {"in_space": True, "nearby_balls": [{"item_id": 60003760, "distance_m": 293316000.0}]},
            "ship_state": {"capacitor_gj": 120.0, "max_target_range_m": 45000.0, "modules": []},
            "inventory_state": {"cargo_capacity_m3": 150.0, "cargo_used_m3": 50.0, "cargo_free_m3": 100.0},
            "locked_targets": [9001],
            "skills_state": {"trained_skill_levels": {"3300": 3}},
        }
        skills_only = {"skills_state": {"trained_skill_levels": {"3300": 4}}}
        merged = playtester._select_live_skill_state(skills_only, full_snap)
        self.assertEqual(merged["skills_state"]["trained_skill_levels"]["3300"], 4)
        self.assertEqual(merged["locked_targets"], [9001])
        self.assertEqual(merged["inventory_state"]["cargo_free_m3"], 100.0)
        self.assertEqual(merged["ship_state"]["capacitor_gj"], 120.0)
        self.assertEqual(merged["space"]["nearby_balls"][0]["item_id"], 60003760)

    def test_hook_collects_ship_dogma_cargo_and_retains_warp_target_id_on_error(self):
        hook = _load_py2_harness_module("evomu_playtester_hook.py", stub_helpers=True)

        class _FakeGodmaItem:
            def __init__(self, itemID, typeID, locationID, flagID, attrs, charge=None):
                self.itemID = itemID
                self.typeID = typeID
                self.locationID = locationID
                self.flagID = flagID
                self.charge = charge
                for k, v in attrs.items():
                    setattr(self, k, v)

        ship_id = 2002
        crystal_charge = _FakeGodmaItem(
            55901,
            231,
            ship_id,
            28,
            {"capacity": 0.0},
        )
        crystal_charge.categoryID = 8
        crystal_charge.quantity = -1
        crystal_charge.stacksize = 1
        crystal_charge.singleton = 1
        mod_gun = _FakeGodmaItem(
            55001,
            561,
            ship_id,
            27,
            {"capacitorNeed": 12.5, "maxRange": 6000.0, "falloff": 2000.0, "capacity": 10.0},
            charge=None,
        )
        mod_ab = _FakeGodmaItem(
            55002,
            434,
            ship_id,
            19,
            {"capacitorNeed": 40.0, "capacity": 0.0},
            charge=None,
        )
        missile_charge = _FakeGodmaItem(
            55902,
            24519,
            ship_id,
            29,
            {"maxVelocity": 5000.0, "explosionDelay": 7000.0},
        )
        missile_charge.categoryID = 8
        missile_charge.quantity = 40
        mod_neut = _FakeGodmaItem(
            55003,
            12269,
            ship_id,
            28,
            {"capacitorNeed": 90.0, "maxRange": 12000.0, "falloffEffectiveness": 18000.0, "capacity": 10.0},
            charge=None,
        )
        mod_missile = _FakeGodmaItem(
            55004,
            2410,
            ship_id,
            29,
            {"capacitorNeed": 0.0, "capacity": 10.0},
            charge=None,
        )
        ship_item = _FakeGodmaItem(
            ship_id,
            603,
            30000142,
            0,
            {"charge": 95.0, "capacitorCapacity": 300.0, "maxTargetRange": 42000.0},
        )
        fake_state_mgr = types.SimpleNamespace(
            invItems={
                ship_id: ship_item,
                55001: mod_gun,
                55002: mod_ab,
                55003: mod_neut,
                55004: mod_missile,
                55901: crystal_charge,
                55902: missile_charge,
            }
        )
        fake_godma = types.SimpleNamespace(stateManager=fake_state_mgr)

        getattr_traps = []

        class _RealInvCacheContainer(object):
            """Concrete class matching V24 InvCacheContainer where GetCapacity is on class MRO."""

            def __init__(self, listed_flags, cap_m3, used_m3):
                self.listed = listed_flags
                self.cachedItems = {}
                self._cap_m3 = cap_m3
                self._used_m3 = used_m3

            def GetCapacity(self, flag=None):
                return {"capacity": self._cap_m3, "used": self._used_m3}

            def __getattr__(self, name):
                getattr_traps.append(name)
                raise AttributeError(name)

        fake_inv_cont = _RealInvCacheContainer({5}, 250.0, 240.0)
        get_inv_mock = mock.Mock(return_value=fake_inv_cont)
        fake_ic = types.SimpleNamespace(
            inventories={(ship_id, None): fake_inv_cont},
            GetInventoryFromId=get_inv_mock,
        )
        fake_beyonce = types.SimpleNamespace(
            CmdWarpToStuff=mock.Mock(side_effect=RuntimeError("UserError('WarpTooShort', {})"))
        )
        fake_sm = mock.Mock()
        fake_sm.services = {"godma": fake_godma, "invCache": fake_ic}
        fake_sm.IsServiceRunning.return_value = False
        fake_sm.GetService.side_effect = lambda name: {"godma": fake_godma, "invCache": fake_ic}.get(name)

        sess_dict = {"charid": 90000001, "solarsystemid": 30000142, "shipid": ship_id}
        ship_state = hook._collect_ship_dogma_state(fake_sm, sess_dict, True)
        self.assertEqual(ship_state["ship_id"], ship_id)
        self.assertEqual(ship_state["capacitor_gj"], 95.0)
        self.assertEqual(ship_state["max_capacitor_gj"], 300.0)
        self.assertEqual(ship_state["max_target_range_m"], 42000.0)
        # Charge items 55901/55902 (categoryID=8) must be excluded from modules list (#1539 T3 BF-T3-03)
        # and indexed by flag_id so mod_neut (55003) and mod_missile (55004) resolve without btn/mod.charge (BF-T3R2-02).
        self.assertEqual([m["item_id"] for m in ship_state["modules"]], [55001, 55002, 55003, 55004])
        gun = [m for m in ship_state["modules"] if m["item_id"] == 55001][0]
        self.assertTrue(gun["takes_charge"])
        self.assertFalse(gun["has_charge"])
        self.assertEqual(gun["max_range_m"], 12000.0)
        ab = [m for m in ship_state["modules"] if m["item_id"] == 55002][0]
        self.assertFalse(ab["takes_charge"])
        self.assertEqual(ab["capacitor_need_gj"], 40.0)
        neut = [m for m in ship_state["modules"] if m["item_id"] == 55003][0]
        self.assertTrue(neut["has_charge"])
        self.assertEqual(neut["charge_quantity"], 1)
        self.assertEqual(neut["falloff_m"], 18000.0)
        self.assertEqual(neut["max_range_m"], 66000.0)
        missile_m = [m for m in ship_state["modules"] if m["item_id"] == 55004][0]
        self.assertTrue(missile_m["has_charge"])
        self.assertEqual(missile_m["charge_quantity"], 40)
        self.assertEqual(missile_m["max_range_m"], 35000.0)

        fake_sess = _make_fake_session(
            charid=90000001, solarsystemid=30000142, shipid=ship_id, stationid=None, structureid=None
        )
        with (
            mock.patch.object(hook.__builtin__, "session", fake_sess, create=True),
            mock.patch.object(hook, "_get_uicore", return_value=None),
        ):
            snap = hook._get_state_snapshot(fake_sm)
        get_inv_mock.assert_not_called()
        self.assertEqual(getattr_traps, [])
        self.assertEqual(snap["inventory_state"]["cargo_capacity_m3"], 250.0)
        self.assertEqual(snap["inventory_state"]["cargo_used_m3"], 240.0)
        self.assertEqual(snap["inventory_state"]["cargo_free_m3"], 10.0)
        self.assertEqual(snap["ship_state"]["capacitor_gj"], 95.0)

        # Unlisted container must NEVER call GetCapacity or GetInventoryFromId (#1539 T3 BF-T3-02).
        unlisted_cont = _RealInvCacheContainer(set(), 250.0, 0.0)
        with mock.patch.object(_RealInvCacheContainer, "GetCapacity", side_effect=AssertionError("GetCapacity called on unlisted")) as mock_unlisted_cap:
            fake_ic_unlisted = types.SimpleNamespace(
                inventories={(ship_id, None): unlisted_cont},
                GetInventoryFromId=get_inv_mock,
            )
            fake_sm_unlisted = mock.Mock()
            fake_sm_unlisted.services = {"godma": fake_godma, "invCache": fake_ic_unlisted}
            fake_sm_unlisted.IsServiceRunning.return_value = False
            fake_sm_unlisted.GetService.side_effect = lambda name: {"godma": fake_godma, "invCache": fake_ic_unlisted}.get(name)
            with (
                mock.patch.object(hook.__builtin__, "session", fake_sess, create=True),
                mock.patch.object(hook, "_get_uicore", return_value=None),
            ):
                snap_unlisted = hook._get_state_snapshot(fake_sm_unlisted)
            mock_unlisted_cap.assert_not_called()
        get_inv_mock.assert_not_called()
        self.assertEqual(getattr_traps, [])
        self.assertIsNone(snap_unlisted["inventory_state"]["cargo_capacity_m3"])

        # Pure cached-items container (no GetCapacity): handles singleton quantity=-1 and packaged non-singletons (BF-T3R2-01).
        cached_ship = _FakeGodmaItem(ship_id, 603, 30000142, 0, {"capacity": 10000.0})
        fake_evetypes = types.SimpleNamespace(
            GetVolume=lambda tid: {603: 28000.0, 34: 5.0}.get(tid),
            GetPackagedVolume=lambda tid: {603: 2500.0}.get(tid),
        )
        cached_sm = mock.Mock()
        cached_sm.services = {
            "godma": types.SimpleNamespace(stateManager=types.SimpleNamespace(invItems={ship_id: cached_ship})),
            "invCache": types.SimpleNamespace(
                inventories={
                    (ship_id, None): types.SimpleNamespace(
                        listed={5},
                        cachedItems={
                            1: {"itemID": 9101, "flagID": 5, "typeID": 603, "quantity": 2, "singleton": 0},
                            2: {"itemID": 9102, "flagID": 5, "typeID": 34, "quantity": -1, "singleton": 1},
                        },
                    )
                },
                GetInventoryFromId=get_inv_mock,
            ),
        }
        cached_sm.IsServiceRunning.return_value = False
        with (
            mock.patch.object(hook.__builtin__, "session", fake_sess, create=True),
            mock.patch.object(hook, "_get_uicore", return_value=None),
            mock.patch.dict(sys.modules, {"evetypes": fake_evetypes, "inventorycommon.util": None}),
        ):
            snap_cached = hook._get_state_snapshot(cached_sm)
        get_inv_mock.assert_not_called()
        self.assertEqual(snap_cached["inventory_state"]["cargo_capacity_m3"], 10000.0)
        self.assertEqual(snap_cached["inventory_state"]["cargo_used_m3"], 5005.0)
        self.assertEqual(snap_cached["inventory_state"]["cargo_free_m3"], 4995.0)
        self.assertEqual(snap_cached["inventory_state"]["cargo_total_quantity"], 3)

        with (
            _isolated_evomu_site_env(
                env_overrides={guard_registry.DISABLE_SERVER_GUARDS_ENV: "0"}
            ),
            mock.patch.object(hook.__builtin__, "session", fake_sess, create=True),
            mock.patch.object(hook, "_get_uicore", return_value=None),
            mock.patch.object(hook, "_get_state_snapshot", return_value=snap),
            mock.patch.object(hook, "_compute_state_diff", return_value={}),
            mock.patch.object(hook, "_install_flight_recorder_hooks"),
            mock.patch.object(hook, "_install_warp_telemetry"),
            mock.patch.object(hook, "_ensure_windowed_mode"),
            mock.patch.object(hook, "_settle_secondary_view_transition"),
            mock.patch.object(hook, "_wait_active_warp_before_command"),
            mock.patch.object(hook.H, "_sleep_sim_ms", create=True),
            mock.patch.object(hook.H, "_sleep_ms", create=True),
            mock.patch.object(hook.H, "_get_beyonce", return_value=fake_beyonce, create=True),
        ):
            res_warp = hook._execute_action(
                fake_sm,
                {"type": "space_command", "target": "warp_to", "item_id": 60003760, "distance": 0.0},
            )
        self.assertFalse(res_warp["ok"])
        self.assertEqual(res_warp["warp_target_id"], 60003760)

    def test_review_regressions_non_specific_ammo_target_hint_and_session_harvester(self):
        oracle_cls = playtester.PlaytesterBugOracle

        # BF-T3-04: 1 loaded turret + 1 empty launcher must fail closed without specific module_id.
        mixed_state = {
            "ship_state": {
                "modules": [
                    {"item_id": 55001, "takes_charge": True, "has_charge": True, "charge_quantity": 20},
                    {"item_id": 55002, "takes_charge": True, "has_charge": False, "charge_quantity": 0},
                ]
            }
        }
        self.assertFalse(
            oracle_cls.is_expected_user_error({"error": "UserError('NoAmmoLoaded', {})"}, "", ui_state=mixed_state)
        )
        self.assertTrue(
            oracle_cls.is_expected_user_error(
                {"service": "dogmaIM", "method": "Activate", "args": "(55002, 16, 9001)", "error": "UserError('NoAmmoLoaded', {})"},
                "",
                ui_state=mixed_state,
            )
        )

        # BF-T3-05: ModuleButton widget target must not poison TargetTooFar space-ball resolution.
        far_state = {
            "locked_targets": [9001],
            "space": {"in_space": True, "nearby_balls": [{"item_id": 9001, "name": "Pirate Frigate", "distance_m": 80000.0}]},
            "ship_state": {"modules": [{"item_id": 55003, "optimal_range_m": 12000.0, "falloff_m": 18000.0, "max_range_m": 66000.0}]},
        }
        near_state = {
            "locked_targets": [9001],
            "space": {"in_space": True, "nearby_balls": [{"item_id": 9001, "name": "Pirate Frigate", "distance_m": 40000.0}]},
            "ship_state": {"modules": [{"item_id": 55003, "optimal_range_m": 12000.0, "falloff_m": 18000.0, "max_range_m": 66000.0}]},
        }
        mod_btn_act = {"type": "click_widget", "target": "ModuleButton_55003"}
        self.assertTrue(
            oracle_cls.is_expected_user_error("UserError('TargetTooFar', {})", "", ui_state=far_state, action=mod_btn_act)
        )
        self.assertFalse(
            oracle_cls.is_expected_user_error("UserError('TargetTooFar', {})", "", ui_state=near_state, action=mod_btn_act)
        )

        # BF-T3-06: End-of-session harvest must NOT retroactively exempt unverified historical transient errors.
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            qdir = root / "queue"
            sdir = root / "step_1"
            qdir.mkdir()
            sdir.mkdir()
            shot = root / "shot.png"
            shot.write_bytes(b"png")
            tb = root / "tb.log"
            tb.write_text("", encoding="utf-8")
            srv = root / "srv.log"
            srv.write_text("", encoding="utf-8")
            mem = playtester.PlaytesterMemory(root, git_head="deadbeef")
            oracle = oracle_cls(root, qdir, mem, sync_github=False)

            far_ui = {"space": {"in_space": True, "nearby_balls": [{"item_id": 60003760, "distance_m": 293316000.0}]}}
            short_ui = {"space": {"in_space": True, "nearby_balls": [{"item_id": 60003760, "distance_m": 90000.0}]}}
            bogus_calls = [
                {
                    "seq": i,
                    "service": "beyonce",
                    "method": "CmdWarpToStuff",
                    "args": "('item', 60003760, 0.0)",
                    "status": "ERR",
                    "error": "UserError('WarpTooShort', {})",
                }
                for i in (101, 102, 103)
            ]
            # Step time saw 293,316 km (not verified -> 0 verified seqs recorded).
            oracle.evaluate_step(
                step_num=1,
                git_head="deadbeef",
                decision={"action": {"type": "warp_to", "target": "Station"}, "bug_report": {"should_file": False}},
                exec_res={"action_ok": True, "flight_recorder": {"macho_calls": [bogus_calls[0]]}},
                ui_snapshot=far_ui,
                screenshot_path=shot,
                burst_paths=[],
                traceback_log=tb,
                server_log=srv,
                step_dir=sdir,
            )
            # Even if end-of-session snapshot moved within 90 km, harvest with contemporaneous_ui_state=False flags anomaly!
            bundles = oracle.record_flight_recorder_anomalies(
                bogus_calls,
                step_num=10,
                ui_state=short_ui,
                contemporaneous_ui_state=False,
            )
            self.assertEqual(len(bundles), 1)

            # Conversely, contemporaneously-verified seqs stay exempted cleanly at end-of-session.
            oracle.record_verified_flight_seqs([{"seq": i, "key": "WarpTooShort", "verified": True} for i in (201, 202, 203)])
            ok_calls = [dict(bogus_calls[idx], seq=201 + idx) for idx in range(3)]
            bundles_ok = oracle.record_flight_recorder_anomalies(
                ok_calls,
                step_num=11,
                ui_state=far_ui,
                contemporaneous_ui_state=False,
            )
            self.assertEqual(bundles_ok, [])

        # P2 hardening checks: malformed ego mode, OverloadRack, and zero reported cargo free discrepancy.
        self.assertFalse(
            oracle_cls.is_expected_user_error(
                "UserError('ShipInWarp', {})", "", ui_state={"space": {"in_space": True, "ego": {"mode": "WARP"}}}
            )
        )
        self.assertFalse(
            oracle_cls.is_expected_user_error(
                {"service": "dogmaIM", "method": "OverloadRack", "args": "(55001,)", "error": "UserError('TargetNotLocked', {})"},
                "",
                ui_state={"locked_targets": []},
            )
        )
        self.assertFalse(
            oracle_cls.is_expected_user_error(
                "UserError('NotEnoughCargoSpace', {'volume': 500.0, 'available': 0.0})",
                "",
                ui_state={"inventory_state": {"cargo_free_m3": 100.0, "cargo_capacity_m3": 200.0}},
            )
        )

        # BF-T3R2-03: NotEnoughCapacitor server-inflated need/got, default need=0.0, and JumpNotEnoughCap.
        cap_ship_state = {
            "ship_state": {
                "capacitor_gj": 200.0,
                "max_capacitor_gj": 300.0,
                "modules": [{"item_id": 55001, "capacitor_need_gj": 35.0}],
            }
        }
        low_cap_ship_state = {
            "ship_state": {
                "capacitor_gj": 15.0,
                "max_capacitor_gj": 300.0,
                "modules": [{"item_id": 55001, "capacitor_need_gj": 35.0}],
            }
        }
        self.assertFalse(
            oracle_cls.is_expected_user_error(
                {"service": "dogmaIM", "method": "Activate", "args": "(55001, 16, 9001)", "error": "UserError('NotEnoughEnergy', {'need': 5000.0, 'got': 10.0})"},
                "",
                ui_state=cap_ship_state,
            )
        )
        self.assertFalse(
            oracle_cls.is_expected_user_error(
                {"service": "dogmaIM", "method": "Activate", "args": "(55001, 16, 9001)", "error": "UserError('NotEnoughEnergy', {'need': 5000.0})"},
                "",
                ui_state=low_cap_ship_state,
            )
        )
        self.assertTrue(
            oracle_cls.is_expected_user_error(
                {"service": "dogmaIM", "method": "Activate", "args": "(55001, 16, 9001)", "error": "UserError('NotEnoughEnergy', {'effectname': '', 'need': 0.0, 'got': 0.0})"},
                "",
                ui_state=low_cap_ship_state,
            )
        )
        self.assertFalse(
            oracle_cls.is_expected_user_error(
                {"service": "dogmaIM", "method": "Activate", "args": "(55001, 16, 9001)", "error": "UserError('NotEnoughEnergy', {'effectname': '', 'need': 0.0, 'got': 0.0})"},
                "",
                ui_state=cap_ship_state,
            )
        )
        self.assertFalse(
            oracle_cls.is_expected_user_error(
                {"error": "UserError('JumpNotEnoughCap', {'need': 0.0, 'got': 0.0})"},
                "",
                ui_state={"ship_state": {"capacitor_gj": 25.0, "max_capacitor_gj": 300.0, "modules": [{"item_id": 55002, "capacitor_need_gj": 40.0}]}},
            )
        )

        # BF-T3R2-04: Non-specific missing launcher range & ambiguous/AddTarget traceback without method.
        mixed_weapon_state = {
            "locked_targets": [9001],
            "space": {"in_space": True, "nearby_balls": [{"item_id": 9001, "distance_m": 15000.0}]},
            "ship_state": {
                "max_target_range_m": 45000.0,
                "modules": [
                    {"item_id": 55004, "takes_charge": True, "max_range_m": None},
                    {"item_id": 55005, "takes_charge": False, "optimal_range_m": 9000.0},
                ],
            },
        }
        self.assertFalse(
            oracle_cls.is_expected_user_error(
                {"service": "dogmaIM", "method": "Activate", "error": "UserError('TargetTooFar', {})"},
                "",
                ui_state=mixed_weapon_state,
            )
        )
        turret_state_lock = {
            "space": {"in_space": True, "nearby_balls": [{"item_id": 9001, "distance_m": 20000.0}], "selected_item": {"item_id": 9001}},
            "ship_state": {
                "max_target_range_m": 45000.0,
                "modules": [{"item_id": 55001, "optimal_range_m": 12000.0}],
            },
        }
        self.assertFalse(
            oracle_cls.is_expected_user_error(
                {"error": "UserError('TargetTooFar', {})"},
                "",
                ui_state=turret_state_lock,
            )
        )
        self.assertFalse(
            oracle_cls.is_ignorable_client_traceback(
                "Unhandled exception in AddTarget",
                "  File \"targetSvc.py\", line 88, in AddTarget\nUserError: ('TargetTooFar', {})\n",
                "",
                ui_state=turret_state_lock,
            )
        )

        # P2-3: Unpopulated placeholder subdicts in mutating post_state must not wipe populated telemetry.
        populated = {
            "inventory_state": {"cargo_capacity_m3": 250.0, "cargo_free_m3": 10.0},
            "ship_state": {"ship_id": 2002, "capacitor_gj": 95.0, "modules": [{"item_id": 55001}]},
        }
        placeholder = {
            "inventory_state": {"cargo_capacity_m3": None, "cargo_used_m3": None, "cargo_free_m3": None},
            "ship_state": {"ship_id": 2002, "capacitor_gj": None, "modules": []},
        }
        merged_keep = playtester._select_live_skill_state(placeholder, populated)
        self.assertEqual(merged_keep["inventory_state"]["cargo_free_m3"], 10.0)
        self.assertEqual(merged_keep["ship_state"]["capacitor_gj"], 95.0)
        self.assertEqual(len(merged_keep["ship_state"]["modules"]), 1)


class TestR4ReviewRegressions(unittest.TestCase):
    """Regression coverage for R4 adversarial review findings (BF-T3R3-01..04, P2-1..P2-5)."""

    def test_bf_t3r3_01_target_too_far_addtarget_and_default_wire_args(self):
        oracle_cls = playtester.PlaytesterBugOracle
        ui_state = {
            "active_target_id": 7001,
            "locked_targets": [7001],
            "ship_state": {
                "ship_id": 1001,
                "ship_type_id": 587,
                "max_target_range_m": 22500.0,
                "modules": [
                    {
                        "item_id": 9001,
                        "type_id": 492,
                        "takes_charge": True,
                        "optimal_range_m": 1500.0,
                        "falloff_m": 300.0,
                        "max_range_m": 2500.0,
                    }
                ],
            },
            "space": {
                "in_space": True,
                "active_target_id": 7001,
                "nearby_balls": [
                    {"item_id": 7001, "name": "Serpentis Rat", "distance_m": 5000.0},
                    {"item_id": 7002, "name": "Distant Asteroid", "distance_m": 30000.0},
                ],
            },
        }
        # 1a. AddTarget with server wire {'targetname': 'Target', 'module': <ship_type_id>} at 5000m <= 22500m fails closed.
        fr_add_near = {
            "macho_exceptions": [
                {
                    "service": "dogmaIM",
                    "method": "AddTarget",
                    "args": "(7001,)",
                    "error": "UserError: ('TargetTooFar', {'targetname': 'Target', 'module': 587, 'distance': 0.0})",
                }
            ]
        }
        self.assertFalse(
            oracle_cls.is_expected_user_error(
                fr_add_near["macho_exceptions"][0],
                "",
                ui_state=ui_state,
                flight_recorder=fr_add_near,
            )
        )
        # 1b. AddTarget traceback without RPC metadata must not let 'module' dict key suppress is_lock_call.
        self.assertFalse(
            oracle_cls.is_ignorable_client_traceback(
                "Exception in AddTarget",
                "  File \"targetSvc.py\", line 88, in AddTarget\n"
                "UserError: ('TargetTooFar', {'targetname': 'Target', 'module': 587})\n",
                "",
                ui_state=ui_state,
            )
        )
        # 1c. AddTarget at 30000m > max_target_range_m 22500m is benign.
        fr_add_far = {
            "macho_exceptions": [
                {
                    "service": "dogmaIM",
                    "method": "AddTarget",
                    "args": "(7002,)",
                    "error": "UserError: ('TargetTooFar', {'targetname': 'Target', 'module': 587, 'distance': 0.0})",
                }
            ]
        }
        self.assertTrue(
            oracle_cls.is_expected_user_error(
                fr_add_far["macho_exceptions"][0],
                "",
                ui_state=ui_state,
                flight_recorder=fr_add_far,
            )
        )
        # 1d. Raw TargetTooFar with server default module=0 and no module context checks max_target_range_m -> fails at 5000m.
        self.assertFalse(
            oracle_cls.is_expected_user_error(
                "UserError: ('TargetTooFar', {'targetname': 'Target', 'module': 0})",
                "",
                ui_state=ui_state,
            )
        )
        # 1e. Activate with server default {'targetname': 'Target', 'module': 0} ignores 'Target' placeholder and resolves active_target_id 7001.
        fr_act = {
            "macho_exceptions": [
                {
                    "service": "dogmaIM",
                    "method": "Activate",
                    "args": "(9001, 'online', 7001)",
                    "error": "UserError: ('TargetTooFar', {'targetname': 'Target', 'module': 0, 'distance': 0.0})",
                }
            ]
        }
        self.assertTrue(
            oracle_cls.is_expected_user_error(
                fr_act["macho_exceptions"][0],
                "",
                ui_state=ui_state,
                flight_recorder=fr_act,
            )
        )
        # 1f. Matched fitted module type_id=(4, 492) enables module context even without RPC metadata.
        self.assertTrue(
            oracle_cls.is_expected_user_error(
                "UserError: ('TargetTooFar', {'targetname': 'Target', 'module': (4, 492)})",
                "",
                ui_state=ui_state,
            )
        )
        # 1g. Unmatched ship_type_id=587 in module dict without RPC metadata never enables blaster module range.
        self.assertFalse(
            oracle_cls.is_expected_user_error(
                "UserError: ('TargetTooFar', {'targetname': 'Target', 'module': 587})",
                "",
                ui_state=ui_state,
            )
        )

    def test_bf_t3r3_02_and_p2_5_snapshot_isolation_and_sticky_skills(self):
        ship_a = {
            "session": {"charid": 42, "shipid": 1001, "stationid": None, "solarsystemid": 30000142},
            "skills_state": {"trained_skill_levels": {3402: 5}},
            "inventory_state": {"cargo_hold_id": 1001, "cargo_capacity_m3": 100.0, "cargo_used_m3": 100.0, "cargo_free_m3": 0.0, "cargo_item_count": 2},
            "ship_state": {"ship_id": 1001, "ship_type_id": 587, "capacitor_gj": 0.0, "max_target_range_m": 20000.0},
            "locked_targets": [7001],
            "active_target_id": 7001,
            "space": {"in_space": True, "active_target_id": 7001, "nearby_balls": [{"item_id": 7001, "distance_m": 50000.0}]},
        }
        ship_b = {
            "session": {"charid": 42, "shipid": 2002, "stationid": None, "solarsystemid": 30000142},
            "ship_state": {"ship_id": 2002, "ship_type_id": 597, "capacitor_gj": 200.0},
            "inventory_state": {"cargo_hold_id": 2002, "cargo_capacity_m3": 500.0, "cargo_used_m3": 10.0, "cargo_free_m3": 490.0, "cargo_item_count": 1},
            "locked_targets": [],
            "active_target_id": None,
            "space": {"in_space": True, "active_target_id": None, "nearby_balls": []},
        }
        merged_swap = playtester._merge_ui_state_snapshots(ship_b, ship_a)
        self.assertEqual(merged_swap["inventory_state"]["cargo_free_m3"], 490.0)
        self.assertEqual(merged_swap["locked_targets"], [])
        self.assertIsNone(merged_swap["active_target_id"])
        self.assertEqual(merged_swap["skills_state"]["trained_skill_levels"], {3402: 5})

        # Real hook-shaped session dicts (omitting None fields, keeping solarsystemid2 while docked):
        real_space = {
            "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142, "solarsystemid2": 30000142},
            "skills_state": {"trained_skill_levels": {3402: 5}},
            "inventory_state": {"cargo_hold_id": 1001, "cargo_capacity_m3": 100.0, "cargo_used_m3": 100.0, "cargo_free_m3": 0.0, "cargo_item_count": 2},
            "ship_state": {"ship_id": 1001, "capacitor_gj": 0.0},
            "locked_targets": [7001],
            "active_target_id": 7001,
            "space": {"in_space": True, "active_target_id": 7001, "nearby_balls": [{"item_id": 7001, "distance_m": 50000.0}]},
        }
        real_docked_station = {
            "session": {"charid": 42, "shipid": 1001, "stationid": 60003760, "solarsystemid2": 30000142},
            "inventory_state": {"hangar_item_count": 7},
        }
        merged_real_station = playtester._merge_ui_state_snapshots(real_docked_station, real_space)
        self.assertNotIn("space", merged_real_station)
        self.assertNotIn("locked_targets", merged_real_station)
        self.assertNotIn("ship_state", merged_real_station)
        self.assertIsNone(merged_real_station["inventory_state"].get("cargo_free_m3"))
        self.assertEqual(merged_real_station["skills_state"]["trained_skill_levels"], {3402: 5})

        real_docked_structure = {
            "session": {"charid": 42, "shipid": 1001, "structureid": 1030000001, "solarsystemid2": 30000142},
        }
        merged_real_struct = playtester._merge_ui_state_snapshots(real_docked_structure, real_space)
        self.assertNotIn("space", merged_real_struct)
        self.assertNotIn("locked_targets", merged_real_struct)

        # Ship-to-no-ship transition in same station (omitted shipid when leaving ship) must isolate ship/cargo.
        real_no_ship = {
            "session": {"charid": 42, "stationid": 60003760, "solarsystemid2": 30000142},
        }
        real_docked_with_ship = {
            "session": {"charid": 42, "shipid": 1001, "stationid": 60003760, "solarsystemid2": 30000142},
            "ship_state": {"ship_id": 1001, "capacitor_gj": 50.0},
            "inventory_state": {"cargo_free_m3": 0.0},
        }
        merged_no_ship = playtester._merge_ui_state_snapshots(real_no_ship, real_docked_with_ship)
        self.assertNotIn("ship_state", merged_no_ship)
        self.assertNotIn("inventory_state", merged_no_ship)

        # Same-session active_target_id: None must clear BOTH top-level and stale space.active_target_id when primary omits space.
        deselected = {
            "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142, "solarsystemid2": 30000142},
            "active_target_id": None,
        }
        merged_desel = playtester._merge_ui_state_snapshots(deselected, real_space)
        self.assertIsNone(merged_desel["active_target_id"])
        self.assertIsNone(merged_desel["space"].get("active_target_id"))

        # P2-5 + P2-4: missing cargo keys backfill from fallback while keeping fresher hangar_item_count/quick_filter.
        inv_placeholder = {
            "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142, "solarsystemid2": 30000142},
            "inventory_state": {
                "cargo_hold_id": 1001,
                "hangar_item_count": 19,
                "quick_filter": "veld",
                "cargo_capacity_m3": None,
                "cargo_used_m3": None,
                "cargo_free_m3": None,
                "cargo_item_count": None,
            },
        }
        merged_p25 = playtester._merge_ui_state_snapshots(inv_placeholder, real_space)
        self.assertEqual(merged_p25["inventory_state"]["cargo_free_m3"], 0.0)
        self.assertEqual(merged_p25["inventory_state"]["hangar_item_count"], 19)
        self.assertEqual(merged_p25["inventory_state"]["quick_filter"], "veld")

        # Sticky skills snapshot must omit transient ship/cargo/space/locked_targets.
        sticky = playtester._extract_sticky_skills_snapshot(ship_a)
        self.assertEqual(set(sticky.keys()), {"skills_state"})
        ok, fail_k, _ = playtester.evaluate_scenario_checks(
            checks={"no_error_reply": True},
            pre_state=ship_b,
            post_state={},
            exec_res={
                "flight_recorder": {
                    "macho_exceptions": [
                        {"error": "UserError: ('NotEnoughCargoSpace', {'volume': 5.0})"}
                    ]
                }
            },
            context={"ui_state": ship_a},
        )
        self.assertFalse(ok)
        self.assertEqual(fail_k, "no_error_reply")

        # Even if both pre_state and post_state are empty, evaluate_scenario_checks must not borrow ship_a cargo state from ctx['ui_state'].
        ok_empty, fail_k_empty, _ = playtester.evaluate_scenario_checks(
            checks={"no_error_reply": True},
            pre_state={},
            post_state={},
            exec_res={
                "flight_recorder": {
                    "macho_exceptions": [
                        {"error": "UserError: ('NotEnoughCargoSpace', {'volume': 5.0})"}
                    ]
                }
            },
            context={"ui_state": ship_a},
        )
        self.assertFalse(ok_empty)
        self.assertEqual(fail_k_empty, "no_error_reply")

    def test_bf_t3r3_03_target_id_scoping_and_no_selected_item_for_locks_or_modules(self):
        oracle_cls = playtester.PlaytesterBugOracle
        ui_state = {
            "active_target_id": None,
            "locked_targets": [],
            "ship_state": {
                "ship_id": 1001,
                "ship_type_id": 587,
                "modules": [{"item_id": 9001, "type_id": 492, "takes_charge": True, "max_range_m": 2500.0}],
            },
            "space": {
                "in_space": True,
                "selected_item": {"item_id": 7001, "name": "Overview Rat", "distance_m": 5000.0},
                "nearby_balls": [{"item_id": 7001, "name": "Overview Rat", "distance_m": 5000.0}],
            },
        }
        # 3a. Non-warp calls must ignore flight_recorder['warp_target_id'] and non-space action['item_id'].
        ctx_lock = oracle_cls._extract_rpc_and_action_context(
            {"service": "dogmaIM", "method": "Activate", "args": "(9001,)"},
            "TargetNotLocked",
            "UserError: ('TargetNotLocked', {})",
            action={"type": "fit_module", "item_id": 888001},
            flight_recorder={"warp_target_id": 500001},
        )
        self.assertIsNone(ctx_lock["target_id"])
        ctx_warp = oracle_cls._extract_rpc_and_action_context(
            None,
            "WarpTooShort",
            "UserError: ('WarpTooShort', {})",
            flight_recorder={"warp_target_id": 500001},
        )
        self.assertEqual(ctx_warp["target_id"], 500001)

        # 3b. TargetNotLocked must not fall back to unlocked Overview selected_item when another target IS locked.
        ui_locked_other = dict(ui_state, locked_targets=[7001], active_target_id=None)
        ui_locked_other["space"] = dict(
            ui_state["space"],
            selected_item={"item_id": 7002, "name": "Other Rat", "distance_m": 5000.0},
        )
        self.assertFalse(
            oracle_cls.is_expected_user_error(
                "UserError: ('TargetNotLocked', {})",
                "",
                ui_state=ui_locked_other,
                action={"type": "activate_module", "target": "ModuleButton_9001"},
            )
        )
        # 3b-bis. When zero targets are locked and no explicit target_id/active_target_id, no_targets_locked holds.
        self.assertTrue(
            oracle_cls.is_expected_user_error(
                "UserError: ('TargetNotLocked', {})",
                "",
                ui_state=ui_state,
                action={"type": "activate_module", "target": "ModuleButton_9001"},
            )
        )
        # 3c. TargetNotLocked DOES use active_target_id when unlocked, and rejects when active_target_id IS locked.
        ui_active_unlocked = dict(ui_state, active_target_id=7002, locked_targets=[7001])
        self.assertTrue(
            oracle_cls.is_expected_user_error(
                "UserError: ('TargetNotLocked', {})",
                "",
                ui_state=ui_active_unlocked,
                action={"type": "activate_module", "target": "ModuleButton_9001"},
            )
        )
        ui_active_locked = dict(ui_state, active_target_id=7002, locked_targets=[7002])
        self.assertFalse(
            oracle_cls.is_expected_user_error(
                "UserError: ('TargetNotLocked', {})",
                "",
                ui_state=ui_active_locked,
                action={"type": "activate_module", "target": "ModuleButton_9001"},
            )
        )
        # 3d. Module-context TargetTooFar must not fall back to Overview selected_item when unlocked/unactive.
        self.assertFalse(
            oracle_cls.is_expected_user_error(
                "UserError: ('TargetTooFar', {'targetname': 'Target', 'module': 0})",
                "",
                ui_state=ui_state,
                action={"type": "activate_module", "target": "ModuleButton_9001"},
            )
        )
        ui_mod_active = dict(ui_state, active_target_id=7001)
        self.assertTrue(
            oracle_cls.is_expected_user_error(
                "UserError: ('TargetTooFar', {'targetname': 'Target', 'module': 0})",
                "",
                ui_state=ui_mod_active,
                action={"type": "activate_module", "target": "ModuleButton_9001"},
            )
        )

    def test_bf_t3r3_04_capacitor_heterogeneous_and_zero_gj_modules(self):
        oracle_cls = playtester.PlaytesterBugOracle
        # 4a. 0-GJ module never triggers NotEnoughEnergy even at cap_gj=0.5 / cap_pct=1.0.
        ui_zero = {
            "ship_state": {
                "ship_id": 1001,
                "capacitor_gj": 0.5,
                "capacitor_pct": 1.0,
                "modules": [{"item_id": 9001, "type_id": 492, "capacitor_need_gj": 0.0}],
            }
        }
        self.assertFalse(
            oracle_cls.is_expected_user_error(
                "UserError: ('NotEnoughEnergy', {'need': 0.0})",
                "",
                ui_state=ui_zero,
                action={"type": "activate_module", "target": "ModuleButton_9001"},
            )
        )
        self.assertFalse(
            oracle_cls.is_expected_user_error(
                "UserError: ('NotEnoughEnergy', {'need': 0.0})",
                "",
                ui_state=ui_zero,
            )
        )

        # 4b/c/d. Heterogeneous modules [1.0, 50.0] without specific module ID/hint.
        ui_het_20 = {
            "ship_state": {
                "ship_id": 1001,
                "capacitor_gj": 20.0,
                "capacitor_pct": 20.0,
                "modules": [
                    {"item_id": 9001, "type_id": 492, "capacitor_need_gj": 1.0},
                    {"item_id": 9002, "type_id": 597, "capacitor_need_gj": 50.0},
                ],
            }
        }
        # rep_need=None at cap_gj=20.0 >= min(1.0, 50.0) fails closed.
        self.assertFalse(oracle_cls.is_expected_user_error("UserError: ('NotEnoughEnergy', {})", "", ui_state=ui_het_20))
        # Bogus large rep_need=5000.0 unmatched on ship fails closed.
        self.assertFalse(
            oracle_cls.is_expected_user_error("UserError: ('NotEnoughEnergy', {'need': 5000.0})", "", ui_state=ui_het_20)
        )
        # Matched rep_need=50.0 at cap_gj=20.0 < 50.0 is benign.
        self.assertTrue(
            oracle_cls.is_expected_user_error("UserError: ('NotEnoughEnergy', {'need': 50.0})", "", ui_state=ui_het_20)
        )
        # rep_need=None at cap_gj=0.5 < min(1.0, 50.0) is benign.
        ui_het_low = dict(ui_het_20, ship_state=dict(ui_het_20["ship_state"], capacitor_gj=0.5, capacitor_pct=0.5))
        self.assertTrue(oracle_cls.is_expected_user_error("UserError: ('NotEnoughEnergy', {})", "", ui_state=ui_het_low))
        # rep_need=50.0 when cap_gj=60.0 >= max(pos_needs)=50.0 fails closed.
        ui_het_high = dict(ui_het_20, ship_state=dict(ui_het_20["ship_state"], capacitor_gj=60.0, capacitor_pct=60.0))
        self.assertFalse(
            oracle_cls.is_expected_user_error("UserError: ('NotEnoughEnergy', {'need': 50.0})", "", ui_state=ui_het_high)
        )

    def test_p2_2_and_p2_3_pre_trace_frames_and_pick_dict_vals_recovery(self):
        oracle_cls = playtester.PlaytesterBugOracle
        # P2-3: EVE <pre> line-numbered frames path.py(line) Method
        ctx_act = oracle_cls._extract_rpc_and_action_context(
            None,
            "TargetNotLocked",
            "UserError: ('TargetNotLocked', {})",
            raw_trace="eve/client/script/ui/inflight/shipmodulebutton.py(412) Activate",
        )
        self.assertTrue(ctx_act["is_module_context"])
        self.assertFalse(ctx_act["is_lock_call"])

        ctx_lock = oracle_cls._extract_rpc_and_action_context(
            None,
            "TargetTooFar",
            "UserError: ('TargetTooFar', {'module': 587})",
            raw_trace="eve/client/script/parklife/targetSvc.py(88) AddTarget",
        )
        self.assertTrue(ctx_lock["is_lock_call"])
        self.assertFalse(ctx_lock["is_module_context"])

        ctx_ovl = oracle_cls._extract_rpc_and_action_context(
            None,
            "NotEnoughCapacitor",
            "UserError: ('NotEnoughEnergy', {})",
            raw_trace="dogma/dogmaim.py(77) Overload",
        )
        self.assertTrue(ctx_ovl["is_overload_rpc"])

        # P2-2: dict_vals recovered from unique matching flight_recorder exception even when error string lacks dict.
        ui_het_20 = {
            "ship_state": {
                "ship_id": 1001,
                "capacitor_gj": 20.0,
                "capacitor_pct": 20.0,
                "modules": [
                    {"item_id": 9001, "capacitor_need_gj": 1.0},
                    {"item_id": 9002, "capacitor_need_gj": 50.0},
                ],
            }
        }
        fr_cap = {
            "macho_exceptions": [
                {
                    "service": "dogmaIM",
                    "method": "ActivateEffect",
                    "args": "()",
                    "error": "UserError: ('NotEnoughEnergy', {'need': 50.0})",
                }
            ]
        }
        self.assertTrue(
            oracle_cls.is_expected_user_error(
                "UserError: ('NotEnoughEnergy', {})",
                "",
                ui_state=ui_het_20,
                flight_recorder=fr_cap,
            )
        )
        fr_cap_bogus = {
            "macho_exceptions": [
                {
                    "service": "dogmaIM",
                    "method": "ActivateEffect",
                    "args": "()",
                    "error": "UserError: ('NotEnoughEnergy', {'need': 5000.0})",
                }
            ]
        }
        self.assertFalse(
            oracle_cls.is_expected_user_error(
                "UserError: ('NotEnoughEnergy', {})",
                "",
                ui_state=ui_het_20,
                flight_recorder=fr_cap_bogus,
            )
        )

    def test_bf_t3r4_02_and_03_cap_fail_closed_and_click_widget_isolation(self):
        oracle_cls = playtester.PlaytesterBugOracle
        # BF-T3R4-02 (a1): Unfitted explicit module_id must fail closed even with large server 'need'.
        ui_fitted = {
            "ship_state": {
                "ship_id": 1001,
                "capacitor_gj": 200.0,
                "capacitor_pct": 80.0,
                "max_target_range_m": 22500.0,
                "modules": [
                    {
                        "item_id": 9001,
                        "type_id": 492,
                        "takes_charge": True,
                        "capacitor_need_gj": 1.0,
                        "max_range_m": 2500.0,
                        "charge_qty": 0,
                    },
                    {"item_id": 9002, "type_id": 597},  # 0-GJ/passive module with omitted attr 6
                ],
            },
            "space": {
                "in_space": True,
                "active_target_id": 7001,
                "nearby_balls": [{"item_id": 7001, "name": "Rat", "distance_m": 5000.0}],
            },
        }
        self.assertFalse(
            oracle_cls.is_expected_user_error(
                {
                    "service": "dogmaIM",
                    "method": "Activate",
                    "args": "(99999999,)",
                    "error": "UserError: ('NotEnoughEnergy', {'need': 5000.0})",
                },
                "",
                ui_state=ui_fitted,
            )
        )
        # BF-T3R4-02 (a2): Matched module without capacitor_need_gj must fail closed (never trust server need or cap <= 1).
        ui_low_cap = dict(ui_fitted, ship_state=dict(ui_fitted["ship_state"], capacitor_gj=0.5, capacitor_pct=0.5))
        self.assertFalse(
            oracle_cls.is_expected_user_error(
                {
                    "service": "dogmaIM",
                    "method": "Activate",
                    "args": "(9002,)",
                    "error": "UserError: ('NotEnoughEnergy', {'need': 5000.0})",
                },
                "",
                ui_state=ui_low_cap,
            )
        )
        # BF-T3R4-02 (b): Explicit empty modules: [] must fail closed for non-jump NotEnoughEnergy.
        self.assertFalse(
            oracle_cls.is_expected_user_error(
                "UserError: ('NotEnoughEnergy', {'need': 50.0})",
                "",
                ui_state={"ship_state": {"ship_id": 1001, "capacitor_gj": 5.0, "modules": []}},
            )
        )
        # BF-T3R4-02 (c): Unattributed [0.0, 50.0] GJ ship with rep_need=None at cap_gj=20.0 fails closed.
        ui_zero_and_fifty = {
            "ship_state": {
                "ship_id": 1001,
                "capacitor_gj": 20.0,
                "capacitor_pct": 20.0,
                "modules": [
                    {"item_id": 9001, "capacitor_need_gj": 0.0},
                    {"item_id": 9002, "capacitor_need_gj": 50.0},
                ],
            }
        }
        self.assertFalse(
            oracle_cls.is_expected_user_error(
                "UserError: ('NotEnoughEnergy', {})",
                "",
                ui_state=ui_zero_and_fifty,
            )
        )
        # BF-T3R4-03 (a): Non-module click_widget (SelectedItemLockTarget) must NOT pollute module_hint or bypass max_target_range_m.
        ctx_click = oracle_cls._extract_rpc_and_action_context(
            None,
            "TargetTooFar",
            "UserError: ('TargetTooFar', {'targetname': 'Target', 'module': 0})",
            action={"type": "click_widget", "target": "SelectedItemLockTarget"},
        )
        self.assertEqual(ctx_click["module_hint"], "")
        self.assertFalse(ctx_click["is_module_context"])
        self.assertFalse(
            oracle_cls.is_expected_user_error(
                "UserError: ('TargetTooFar', {'targetname': 'Target', 'module': 0})",
                "",
                ui_state=ui_fitted,
                action={"type": "click_widget", "target": "SelectedItemLockTarget"},
            )
        )
        # BF-T3R4-03 (b): Unmatched ModuleButton_<id> (< 50M) hint fails closed (never falls through to all ship modules).
        matched_unfitted, is_spec_unfitted = oracle_cls._find_matching_ship_modules(
            ui_fitted, module_id=None, target_hint="ModuleButton_999"
        )
        self.assertEqual(matched_unfitted, [])
        self.assertTrue(is_spec_unfitted)
        for err_str in (
            "UserError: ('NoAmmoLoaded', {})",
            "UserError: ('TargetTooFar', {'targetname': 'Target', 'module': 0})",
            "UserError: ('NotEnoughEnergy', {'need': 50.0})",
        ):
            self.assertFalse(
                oracle_cls.is_expected_user_error(
                    err_str,
                    "",
                    ui_state=ui_low_cap,
                    action={"type": "click_widget", "target": "ModuleButton_999"},
                )
            )

    def test_hook_p2_1_p2_4_ship_type_active_target_missile_tuple_and_getcapacity(self):
        import builtins
        import types
        from unittest import mock
        from test_playtester_hook_and_site import _load_hook_with_py2_stubs

        hook = _load_hook_with_py2_stubs()
        tuple_key = (1001, 27, 24445)
        launcher_item = types.SimpleNamespace(itemID=9001, typeID=2410, flagID=27, locationID=1001, categoryID=7)
        charge_item = types.SimpleNamespace(itemID=tuple_key, typeID=24445, flagID=27, quantity=40)
        ship_item = types.SimpleNamespace(
            itemID=1001,
            typeID=587,
            modules=[launcher_item],
            sublocations={27: charge_item},
        )

        class FakeStateManager(object):
            invItems = {1001: ship_item, 9001: launcher_item}

            def GetItem(self, item_id):
                if item_id in self.invItems:
                    return self.invItems[item_id]
                raise KeyError(item_id)

            def GetSublocation(self, sid, fid):
                if sid == 1001 and fid == 27:
                    return charge_item
                return None

            def GetAttribute(self, key, attr_name):
                # Require tuple sublocation key (not int-coerced) for missile maxVelocity / explosionDelay!
                if key == tuple_key:
                    return {
                        "maxVelocity": 5000.0,
                        "explosionDelay": 4000.0,
                        37: 5000.0,
                        281: 4000.0,
                    }.get(attr_name)
                if key == 9001:
                    return {"charge": 24445, "maxRange": None}.get(attr_name)
                if key == 1001:
                    return {"maxTargetRange": 22500.0, "charge": 100.0, "capacitorCapacity": 100.0}.get(attr_name)
                return None

            def GetTypeAttribute2(self, type_id, attr_id):
                if type_id == 24445:
                    return {37: 5000.0, 281: 4000.0}.get(attr_id)
                return None

        fake_state_mgr = FakeStateManager()
        fake_godma = types.SimpleNamespace(
            stateManager=fake_state_mgr,
            GetItem=fake_state_mgr.GetItem,
            GetStateManager=lambda: fake_state_mgr,
        )

        # P2-1 container 1 (key (1001, 5)) raises inside GetCapacity, container 2 ((1001, None)) returns real cargo capacity.
        cap_calls = []

        class FlakyCapInv(object):
            def __init__(self, fail=False, cap=400.0, used=125.0):
                self._fail = fail
                self._cap = cap
                self._used = used
                self.items = [types.SimpleNamespace(itemID=701, typeID=34, quantity=10, flagID=5)]

            def GetCapacity(self, flag=None):
                if self._fail:
                    cap_calls.append("fail")
                    raise RuntimeError("transient GetCapacity failure")
                cap_calls.append("ok")
                return types.SimpleNamespace(capacity=self._cap, used=self._used)

        fake_inv_svc = types.SimpleNamespace(
            inventories={
                (1001, 5): FlakyCapInv(fail=True),
                (1001, None): FlakyCapInv(fail=False, cap=400.0, used=125.0),
            }
        )
        fake_state_svc = types.SimpleNamespace(GetExclState=lambda key: 7001 if key == 99 else (7002 if key == 1 else None))
        fake_target_svc = types.SimpleNamespace(GetTargets=lambda: [7001])
        fake_michelle = types.SimpleNamespace(GetBallpark=lambda: types.SimpleNamespace(balls={}, slimItems={}, ego=1001))
        fake_sm = types.SimpleNamespace(
            services={
                "godma": fake_godma,
                "invCache": fake_inv_svc,
                "stateSvc": fake_state_svc,
                "target": fake_target_svc,
                "michelle": fake_michelle,
            },
            GetService=lambda name: fake_sm.services.get(name),
        )
        sess = types.SimpleNamespace(
            clientID=0,
            userid=1,
            charid=42,
            shipid=1001,
            stationid=None,
            structureid=None,
            solarsystemid=30000142,
            solarsystemid2=30000142,
        )
        park_mod = types.ModuleType("eve.client.script.parklife.states")
        park_mod.selected = 1
        park_mod.activeTarget = 99
        eve_mod = types.ModuleType("eve")
        eve_client = types.ModuleType("eve.client")
        eve_script = types.ModuleType("eve.client.script")
        eve_park = types.ModuleType("eve.client.script.parklife")
        eve_park.states = park_mod
        with mock.patch.dict(builtins.__dict__, {"session": sess, "sm": fake_sm}, clear=False), \
             mock.patch.object(hook, "__builtin__", types.SimpleNamespace(session=sess, sm=fake_sm)), \
             mock.patch.dict(
                 sys.modules,
                 {
                     "eve": eve_mod,
                     "eve.client": eve_client,
                     "eve.client.script": eve_script,
                     "eve.client.script.parklife": eve_park,
                     "eve.client.script.parklife.states": park_mod,
                     "uthread": None,
                 },
             ), \
             mock.patch.object(hook, "_get_uicore", return_value=None):
            snap = hook._get_state_snapshot(fake_sm)
        self.assertEqual(snap["ship_state"]["ship_type_id"], 587)
        mods = snap["ship_state"]["modules"]
        self.assertEqual(len(mods), 1)
        self.assertEqual(mods[0]["max_range_m"], 20000.0)
        self.assertEqual(snap["active_target_id"], 7001)
        self.assertEqual(snap["space"]["active_target_id"], 7001)
        self.assertEqual(cap_calls, ["fail", "ok"])
        self.assertEqual(snap["inventory_state"]["cargo_capacity_m3"], 400.0)
        self.assertEqual(snap["inventory_state"]["cargo_used_m3"], 125.0)
        self.assertEqual(snap["inventory_state"]["cargo_free_m3"], 275.0)

        # P2-3 (R4): non-AttributeError inside godmaItem.__getattr__ must not abort _read_godma_attr / _get_state_snapshot.
        class BadGetattrObj(object):
            def __getattr__(self, name):
                raise RuntimeError("dogma __getattr__ fault: %s" % name)

        self.assertIsNone(hook._read_godma_attr(BadGetattrObj(), None, None, 1, "maxRange"))


class TestTrack3bStateCheckedUserErrorVerifiers(unittest.TestCase):
    """Comprehensive positive + negative fail-closed tests for all 20 Track 3b verifiers."""

    def setUp(self):
        self.oracle = playtester.PlaytesterBugOracle

    def _assert_fail_closed(self, err_obj, confirming_state, contradicting_state, *, action=None, msg=""):
        # Missing / empty state MUST fail closed.
        self.assertFalse(
            self.oracle.is_expected_user_error(err_obj, msg, ui_state=None, action=action),
            f"Expected fail-closed for ui_state=None on {err_obj}",
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(err_obj, msg, ui_state={}, action=action),
            f"Expected fail-closed for ui_state={{}} on {err_obj}",
        )
        # Contradicting state MUST fail closed.
        if contradicting_state is not None:
            self.assertFalse(
                self.oracle.is_expected_user_error(
                    err_obj, msg, ui_state=contradicting_state, action=action
                ),
                f"Expected fail-closed for contradicting_state on {err_obj}",
            )
        # Confirming live client state MUST pass.
        self.assertTrue(
            self.oracle.is_expected_user_error(
                err_obj, msg, ui_state=confirming_state, action=action
            ),
            f"Expected verified True for confirming_state on {err_obj}",
        )

    def test_fitting_resource_cpu_power_and_online_cap_verifiers(self):
        # 1. NotEnoughCpu
        cpu_err = {"service": "dogmaIM", "method": "SetModuleOnline", "args": "(1001, 434)", "error": "UserError('NotEnoughCpu', {'moduleCpu': 25.0, 'cpuLeft': 10.0})"}
        self._assert_fail_closed(
            cpu_err,
            {"ship_state": {"cpu_output": 200.0, "cpu_load": 190.0, "modules": [{"item_id": 434, "cpu": 25.0}]}},
            {"ship_state": {"cpu_output": 200.0, "cpu_load": 100.0, "modules": [{"item_id": 434, "cpu": 25.0}]}},
        )
        # Contradicted cpuLeft must fail closed even if load matches shortage
        self.assertFalse(
            self.oracle.is_expected_user_error(
                cpu_err,
                "",
                ui_state={"ship_state": {"cpu_output": 200.0, "cpu_load": 150.0, "modules": [{"item_id": 434, "cpu": 25.0}]}},
            )
        )

        # 2. NotEnoughPower
        pg_err = {"service": "dogmaIM", "method": "SetModuleOnline", "args": "(1001, 435)", "error": "UserError('NotEnoughPower', {'modulePower': 40.0, 'powerLeft': 12.0})"}
        self._assert_fail_closed(
            pg_err,
            {"ship_state": {"power_output": 100.0, "power_load": 88.0, "modules": [{"item_id": 435, "power": 40.0}]}},
            {"ship_state": {"power_output": 100.0, "power_load": 30.0, "modules": [{"item_id": 435, "power": 40.0}]}},
        )

        # 3. NotEnoughCapacitorToOnline (ONLY in space < 75%; NEVER docked!)
        cap_online_err = "UserError('NotEnoughCapacitorToOnline', {})"
        self._assert_fail_closed(
            cap_online_err,
            {"session": {"solarsystemid": 30000142, "shipid": 1001}, "space": {"in_space": True}, "ship_state": {"capacitor_gj": 70.0, "max_capacitor_gj": 100.0}},
            {"session": {"solarsystemid": 30000142, "shipid": 1001}, "space": {"in_space": True}, "ship_state": {"capacitor_gj": 80.0, "max_capacitor_gj": 100.0}},
        )
        # Docked with < 75% cap MUST still fail closed!
        self.assertFalse(
            self.oracle.is_expected_user_error(
                cap_online_err,
                "",
                ui_state={"session": {"stationid": 60003760}, "space": {"in_space": False}, "ship_state": {"capacitor_gj": 10.0, "max_capacitor_gj": 100.0}},
            )
        )

    def test_module_state_and_charge_verifiers(self):
        # 4. ModuleOffline (and wire alias ModuleNotOnline)
        self._assert_fail_closed(
            {"service": "dogmaIM", "method": "Activate", "args": "(434, 16)", "error": "UserError('ModuleNotOnline', {})"},
            {"ship_state": {"modules": [{"item_id": 434, "online": False}]}},
            {"ship_state": {"modules": [{"item_id": 434, "online": True}]}},
        )

        # 5. ModuleIsReloading
        self._assert_fail_closed(
            {"service": "dogmaIM", "method": "Activate", "args": "(434, 16)", "error": "UserError('ModuleIsReloading', {})"},
            {"ship_state": {"modules": [{"item_id": 434, "is_reloading": True}, {"item_id": 435, "is_reloading": False}]}},
            {"ship_state": {"modules": [{"item_id": 434, "is_reloading": False}]}},
        )

        # 6. ModuleAlreadyActive (wire alias EffectAlreadyActive2)
        self._assert_fail_closed(
            {"service": "dogmaIM", "method": "Activate", "args": "(434, 16)", "error": "UserError('EffectAlreadyActive2', {'moduleName': (4, 5975)})"},
            {"space": {"in_space": True}, "ship_state": {"modules": [{"item_id": 434, "type_id": 5975, "is_active": True}]}},
            {"space": {"in_space": True}, "ship_state": {"modules": [{"item_id": 434, "type_id": 5975, "is_active": False}]}},
        )
        # Docked MUST fail closed for ModuleAlreadyActive
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"error": "UserError('ModuleAlreadyActive', {})"},
                "",
                ui_state={"session": {"stationid": 60003760}, "space": {"in_space": False}, "ship_state": {"modules": [{"item_id": 434, "is_active": True}]}},
            )
        )

        # 7. ModuleInReactivationDelay (wire alias ModuleReactivationDelayed)
        self._assert_fail_closed(
            {"service": "dogmaIM", "method": "Activate", "args": "(434, 16)", "error": "UserError('ModuleReactivationDelayed', {})"},
            {"space": {"in_space": True}, "ship_state": {"modules": [{"item_id": 434, "in_reactivation_delay": True}]}},
            {"space": {"in_space": True}, "ship_state": {"modules": [{"item_id": 434, "in_reactivation_delay": False}]}},
        )

        # 8 & 9. CannotUnfitInSpace / CannotFitInSpace
        for key in ("CannotUnfitInSpace", "CannotFitInSpace"):
            err = f"UserError('{key}', {{}})"
            self._assert_fail_closed(
                err,
                {"space": {"in_space": True, "nearby_balls": [{"item_id": 901, "group_id": 1246, "distance_m": 4200.0}]}},
                {"space": {"in_space": True, "nearby_balls": [{"item_id": 901, "group_id": 1246, "distance_m": 1500.0}]}},
            )
            # Docked MUST fail closed!
            self.assertFalse(
                self.oracle.is_expected_user_error(
                    err,
                    "",
                    ui_state={"session": {"stationid": 60003760}, "space": {"in_space": False, "nearby_balls": []}},
                )
            )

        # 10. CannotLoadNotEnoughCharges
        reload_err = {
            "service": "dogmaIM",
            "method": "LoadChargesToModule",
            "args": "(434, 218)",
            "error": "UserError('CannotLoadNotEnoughCharges', {'chargeTypeID': 218})",
        }
        self._assert_fail_closed(
            reload_err,
            {
                "space": {"in_space": True},
                "inventory_state": {"cargo_item_quantities": {"34": 10}},
                "ship_state": {"modules": [{"item_id": 434, "takes_charge": True, "charge_type_id": 218}]},
            },
            {
                "space": {"in_space": True},
                "inventory_state": {"cargo_item_quantities": {"218": 40}},
                "ship_state": {"modules": [{"item_id": 434, "takes_charge": True, "charge_type_id": 218}]},
            },
        )
        # Missing cargo_item_quantities MUST fail closed
        self.assertFalse(
            self.oracle.is_expected_user_error(
                reload_err,
                "",
                ui_state={"space": {"in_space": True}, "inventory_state": {}},
            )
        )

    def test_nav_warp_dock_and_timer_verifiers(self):
        # 11. FleetCannotDoInStation
        self._assert_fail_closed(
            "UserError('FleetCannotDoInStation', {})",
            {"session": {"stationid": 60003760}, "space": {"in_space": False}},
            {"session": {"solarsystemid": 30000142, "shipid": 1001}, "space": {"in_space": True}},
        )

        # 12. CantActivateInWarp (wire DeniedActivateInWarp; aligning mode==1 MUST fail closed!)
        warp_err = "UserError('DeniedActivateInWarp', {})"
        self._assert_fail_closed(
            warp_err,
            {"space": {"in_space": True, "ego": {"mode": 3, "in_warp": True}}},
            {"space": {"in_space": True, "ego": {"mode": 0, "in_warp": False}}},
        )
        # Aligning mode==1 MUST fail closed even if stale in_warp=True is present!
        self.assertFalse(
            self.oracle.is_expected_user_error(
                warp_err,
                "",
                ui_state={"space": {"in_space": True, "ego": {"mode": 1, "in_warp": True}}},
            )
        )
        # ShipInWarp aligning mode==1 guard too
        self.assertFalse(
            self.oracle.is_expected_user_error(
                "UserError('ShipInWarp', {})",
                "",
                ui_state={"space": {"in_space": True, "ego": {"mode": 1, "signal_in_warp": True, "in_warp": True}}},
            )
        )

        # 13. WeaponsTimerActive (wire CantDockAfterAggression)
        self._assert_fail_closed(
            "UserError('CantDockAfterAggression', {})",
            {"space": {"in_space": True}, "timers_state": {"weapons_timer_active": True, "weapons_timer_state": "weaponsTimerStateActive"}},
            {"space": {"in_space": True}, "timers_state": {"weapons_timer_active": True, "weapons_timer_state": "weaponsTimerStateIdle"}},
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                "UserError('WeaponsTimerActive', {})",
                "",
                ui_state={"space": {"in_space": True}, "timers_state": {"weapons_timer_active": False}},
            )
        )

        # 14 & 15. CantDockWhileModuleActive & CantMoveWhileModuleActive
        dock_mod_err = "UserError('CantDockWhileModuleActive', {'moduleType': (4, 33400)})"
        self._assert_fail_closed(
            dock_mod_err,
            {"space": {"in_space": True}, "ship_state": {"modules": [{"item_id": 701, "type_id": 33400, "is_active": True, "blocks_dock": True}]}},
            {"space": {"in_space": True}, "ship_state": {"modules": [{"item_id": 701, "type_id": 33400, "is_active": False, "blocks_dock": True}]}},
        )
        self._assert_fail_closed(
            "UserError('CantMoveWhileModuleActive', {})",
            {"space": {"in_space": True}, "ship_state": {"modules": [{"item_id": 701, "type_id": 33400, "name": "Bastion Module I", "is_active": True, "blocks_move": True}]}},
            {"space": {"in_space": True}, "ship_state": {"modules": [{"item_id": 701, "type_id": 33400, "name": "Bastion Module I", "is_active": False, "blocks_move": True}]}},
        )

        # 16. WarpScrambled
        self._assert_fail_closed(
            "UserError('WarpScrambled', {})",
            {"space": {"in_space": True, "ego": {"mode": 0}}, "ship_state": {"warp_scramble_status": 2.0}},
            {"space": {"in_space": True, "ego": {"mode": 0}}, "ship_state": {"warp_scramble_status": 0.0}},
        )

        # 17. SessionChangeTimerActive
        self._assert_fail_closed(
            "UserError('SessionChangeTimerActive', {})",
            {"timers_state": {"session_change_timer_active": True, "session_change_remaining_s": 5.5}},
            {"timers_state": {"session_change_timer_active": False, "session_change_remaining_s": 0.0}},
        )

        # 18. WarpDistanceTooClose
        self._assert_fail_closed(
            {"service": "beyonce", "method": "CmdWarpToStuff", "args": "('item', 40009076, 0)", "error": "UserError('WarpDistanceTooClose', {})"},
            {"space": {"in_space": True, "nearby_balls": [{"item_id": 40009076, "distance_m": 80000.0}]}},
            {"space": {"in_space": True, "nearby_balls": [{"item_id": 40009076, "distance_m": 220000.0}]}},
        )

        # 19. NotCloseEnoughToJump (and anti-selected_item check)
        jump_err = {"service": "beyonce", "method": "CmdStargateJump", "args": "(50000012,)", "error": "UserError('NotCloseEnoughToJump', {'maxdist': 2500})"}
        self._assert_fail_closed(
            jump_err,
            {"space": {"in_space": True, "nearby_balls": [{"item_id": 50000012, "group_id": 10, "distance_m": 4100.0}]}},
            {"space": {"in_space": True, "nearby_balls": [{"item_id": 50000012, "group_id": 10, "distance_m": 1800.0}]}},
        )
        # Arbitrary overview selected_item MUST NOT bypass target resolution!
        self.assertFalse(
            self.oracle.is_expected_user_error(
                "UserError('NotCloseEnoughToJump', {'maxdist': 2500})",
                "",
                ui_state={
                    "space": {
                        "in_space": True,
                        "selected_item": {"item_id": 99999999, "distance_m": 50000.0},
                        "nearby_balls": [
                            {"item_id": 50000012, "group_id": 10, "distance_m": 4000.0},
                            {"item_id": 50000013, "group_id": 10, "distance_m": 4500.0},
                        ],
                    }
                },
            )
        )

        # 20. OutsideDockingPerimeter (and wire alias DockingApproach)
        for dock_key in ("OutsideDockingPerimeter", "DockingApproach"):
            dock_err = {"service": "stationSvc", "method": "Dock", "args": "(60003760,)", "error": f"UserError('{dock_key}', {{}})"}
            self._assert_fail_closed(
                dock_err,
                {"space": {"in_space": True, "nearby_balls": [{"item_id": 60003760, "category_id": 3, "distance_m": 3200.0}]}},
                {"space": {"in_space": True, "nearby_balls": [{"item_id": 60003760, "category_id": 3, "distance_m": 1200.0}]}},
            )

    def test_hook_collects_track3b_dogma_depot_cargo_and_timer_telemetry(self):
        import builtins
        import sys
        import types
        from unittest import mock
        from test_playtester_hook_and_site import _load_hook_with_py2_stubs

        hook = _load_hook_with_py2_stubs()

        mod_item = types.SimpleNamespace(
            itemID=9001,
            typeID=5975,
            flagID=27,
            locationID=1001,
            categoryID=7,
            activeEffects={16: True, 10: True},
            cpu=30.0,
            power=12.0,
            capacity=20.0,
            isReloading=True,
            inReactivationDelay=True,
        )
        ship_item = types.SimpleNamespace(
            itemID=1001,
            typeID=587,
            capacity=100.0,
            charge=70.0,
            cpuOutput=200.0,
            cpuLoad=165.0,
            powerOutput=50.0,
            powerLoad=42.0,
            warpScrambleStatus=2.0,
            modules=[mod_item],
        )

        class FakeStateManager(object):
            invItems = {1001: ship_item, 9001: mod_item}

            def GetSublocation(self, _sid, _fid):
                return None

            def GetItem(self, key, *_args):
                if key == 1001:
                    return ship_item
                if key == 9001:
                    return mod_item
                return None

            def GetAttribute(self, key, attr_name):
                if key == 1001:
                    return {
                        "cpuOutput": 200.0,
                        "cpuLoad": 165.0,
                        "powerOutput": 50.0,
                        "powerLoad": 42.0,
                        "warpScrambleStatus": 2.0,
                        "capacitorCapacity": 100.0,
                        "charge": 70.0,
                    }.get(attr_name)
                if key == 9001:
                    return {"cpu": 30.0, "power": 12.0, "capacitorNeed": 15.0}.get(attr_name)
                return None

            def GetTypeAttribute2(self, type_id, attr_id):
                return None

        sm_mgr = FakeStateManager()
        fake_godma = types.SimpleNamespace(stateManager=sm_mgr, GetItem=sm_mgr.GetItem, GetStateManager=lambda: sm_mgr)
        fake_inv = types.SimpleNamespace(
            inventories={
                (1001, None): types.SimpleNamespace(
                    GetCapacity=lambda flag=None: types.SimpleNamespace(capacity=400.0, used=100.0),
                    items=[types.SimpleNamespace(itemID=701, typeID=218, quantity=25, flagID=5)],
                )
            }
        )
        # 20 close non-depot balls + 1 Mobile Depot (groupID=1246) further out: Depot MUST be preserved!
        slims = {
            8000 + i: types.SimpleNamespace(itemID=8000 + i, typeID=587, groupID=25, categoryID=6, name=f"Frig-{i}")
            for i in range(20)
        }
        slims[8999] = types.SimpleNamespace(itemID=8999, typeID=33474, groupID=1246, categoryID=22, name="Mobile Depot")
        balls = {bid: types.SimpleNamespace(id=bid, mode=0, radius=40.0, x=(1000.0 + i * 10.0), y=0.0, z=0.0) for i, bid in enumerate(sorted(slims))}
        balls[1001] = types.SimpleNamespace(id=1001, mode=0, radius=40.0, x=0.0, y=0.0, z=0.0)
        fake_michelle = types.SimpleNamespace(
            GetBallpark=lambda: types.SimpleNamespace(balls=balls, slimItems=slims, ego=1001, GetBall=lambda k: balls.get(k))
        )
        fake_crimewatch = types.SimpleNamespace(
            HaveWeaponsTimer=lambda: True,
            GetWeaponsTimers=lambda: (101, 180000000),
        )
        fake_blue = types.SimpleNamespace(os=types.SimpleNamespace(GetSimTime=lambda: 100000000))
        fake_sm = types.SimpleNamespace(
            services={
                "godma": fake_godma,
                "invCache": fake_inv,
                "michelle": fake_michelle,
                "crimewatchSvc": fake_crimewatch,
            },
            GetService=lambda name: fake_sm.services.get(name),
        )
        sess = types.SimpleNamespace(
            clientID=0,
            userid=1,
            charid=42,
            shipid=1001,
            stationid=None,
            structureid=None,
            solarsystemid=30000142,
            solarsystemid2=30000142,
            nextSessionChange=180000000,
            mutating=False,
            changing=False,
        )
        with mock.patch.dict(builtins.__dict__, {"session": sess, "sm": fake_sm}, clear=False), \
             mock.patch.dict(sys.modules, {"blue": fake_blue, "uthread": None}, clear=False), \
             mock.patch.object(hook, "__builtin__", types.SimpleNamespace(session=sess, sm=fake_sm)), \
             mock.patch.object(hook, "_get_uicore", return_value=None):
            snap = hook._get_state_snapshot(fake_sm)

        ship = snap["ship_state"]
        self.assertEqual(ship["cpu_output"], 200.0)
        self.assertEqual(ship["cpu_load"], 165.0)
        self.assertEqual(ship["power_output"], 50.0)
        self.assertEqual(ship["power_load"], 42.0)
        self.assertEqual(ship["warp_scramble_status"], 2.0)
        mod = ship["modules"][0]
        self.assertIs(mod["online"], True)
        self.assertIs(mod["is_active"], True)
        self.assertIs(mod["is_reloading"], True)
        self.assertIs(mod["in_reactivation_delay"], True)
        self.assertEqual(mod["cpu"], 30.0)
        self.assertEqual(mod["power"], 12.0)
        self.assertEqual(snap["inventory_state"]["cargo_item_quantities"].get(218, snap["inventory_state"]["cargo_item_quantities"].get("218")), 25)
        self.assertIs(snap["timers_state"]["session_change_timer_active"], True)
        self.assertAlmostEqual(snap["timers_state"]["session_change_remaining_s"], 8.0, places=1)
        self.assertIs(snap["timers_state"]["weapons_timer_active"], True)
        self.assertEqual(snap["timers_state"]["weapons_timer_state"], 101)
        depot_ids = {b.get("item_id") for b in snap["space"]["nearby_balls"] if b.get("group_id") == 1246}
        self.assertIn(8999, depot_ids)

    def test_bf_t3b_01_through_08_review_regressions(self):
        import builtins
        import sys
        import types
        from unittest import mock
        from test_playtester_hook_and_site import _load_hook_with_py2_stubs

        hook = _load_hook_with_py2_stubs()

        # BF-T3B-01: Channel 5 bug_report and BENIGN_FLIGHT_FLOW_MARKERS never bypass DockingApproach or CantDockWhileModuleActive inside 2500m
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            qdir = root / "queue"
            sdir = root / "step_1"
            qdir.mkdir()
            sdir.mkdir()
            shot = root / "shot.png"
            shot.write_bytes(b"png")
            tb = root / "tb.log"
            tb.write_text("", encoding="utf-8")
            srv = root / "srv.log"
            srv.write_text("", encoding="utf-8")
            mem = playtester.PlaytesterMemory(root, git_head="deadbeef")
            oracle = playtester.PlaytesterBugOracle(root, qdir, mem, sync_github=False)
            decision = {
                "action": {"type": "dock", "target": "60000394", "expected_ui_and_state_change": "Dock succeeds"},
                "bug_report": {
                    "should_file": True,
                    "title": "DockingApproach rejected inside 1200m perimeter",
                    "actual_behavior": "UserError('DockingApproach', {}) even though distance_m=1200",
                    "expected_behavior": "Should dock cleanly inside 2500m",
                },
            }
            queued = oracle.evaluate_step(
                step_num=1,
                git_head="deadbeef",
                decision=decision,
                exec_res={
                    "action_ok": False,
                    "action_error": "DockingApproach",
                    "flight_recorder": {
                        "macho_exceptions": [{"service": "stationSvc", "method": "Dock", "args": "(60000394,)", "error": "UserError('DockingApproach', {})"}]
                    },
                },
                ui_snapshot={"session": {"solarsystemid": 30000142, "shipid": 1001}, "space": {"in_space": True, "nearby_balls": [{"item_id": 60000394, "category_id": 3, "distance_m": 1200.0}]}},
                screenshot_path=shot,
                burst_paths=[],
                traceback_log=tb,
                server_log=srv,
                step_dir=sdir,
            )
            self.assertGreaterEqual(len(queued), 1)

        # BF-T3B-02 & BF-T3B-03: SetModuleOnline/TakeModuleOffline/LoadAmmo parse args[1] (not ship args[0]), and fail closed on zero-cost/missing/contradicted module
        cpu_contradict = {
            "service": "dogmaIM",
            "method": "SetModuleOnline",
            "args": "(1001, 434)",
            "error": "UserError('NotEnoughCpu', {'moduleCpu': 25.0, 'cpuLeft': 10.0})",
        }
        self.assertFalse(
            self.oracle.is_expected_user_error(
                cpu_contradict,
                "",
                ui_state={"ship_state": {"cpu_output": 200.0, "cpu_load": 190.0, "modules": [{"item_id": 434, "cpu": 5.0}]}},
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                cpu_contradict,
                "",
                ui_state={"ship_state": {"cpu_output": 200.0, "cpu_load": 190.0, "modules": [{"item_id": 434, "cpu": 0.0}]}},
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                cpu_contradict,
                "",
                ui_state={"ship_state": {"cpu_output": 200.0, "cpu_load": 190.0, "modules": [{"item_id": 434}]}},
            )
        )
        self.assertTrue(
            self.oracle.is_expected_user_error(
                {"service": "dogmaIM", "method": "LoadAmmo", "args": "(1001, [434], [901])", "error": "UserError('ModuleIsReloading', {})"},
                "",
                ui_state={"ship_state": {"modules": [{"item_id": 434, "is_reloading": True}, {"item_id": 435, "is_reloading": False}]}},
            )
        )
        self.assertTrue(
            self.oracle.is_expected_user_error(
                {"service": "dogmaIM", "method": "TakeModuleOffline", "args": "(1001, 434)", "error": "UserError('ModuleOffline', {})"},
                "",
                ui_state={"ship_state": {"modules": [{"item_id": 434, "online": False}, {"item_id": 435, "online": True}]}},
            )
        )

        # BF-T3B-04: m^3 vs count partial reload, docked missing hangar fail-closed, and snapshot merge preservation
        heavy_cap_err = {
            "service": "dogmaIM",
            "method": "LoadAmmo",
            "args": "(1001, [434], [901])",
            "error": "UserError('CannotLoadNotEnoughCharges', {'chargeTypeID': 218})",
        }
        self.assertFalse(
            self.oracle.is_expected_user_error(
                heavy_cap_err,
                "",
                ui_state={
                    "space": {"in_space": True},
                    "inventory_state": {"cargo_item_quantities": {"218": 20}},
                    "ship_state": {"modules": [{"item_id": 434, "takes_charge": True, "charge_capacity": 400.0, "charge_quantity": 0, "charge_type_id": 218}]},
                },
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                heavy_cap_err,
                "",
                ui_state={
                    "session": {"stationid": 60003760},
                    "space": {"in_space": False},
                    "inventory_state": {"cargo_item_quantities": {}},
                },
            )
        )
        merged = playtester._merge_ui_state_snapshots(
            {"inventory_state": {"cargo_capacity_m3": None}},
            {"inventory_state": {"cargo_capacity_m3": 400.0, "cargo_item_quantities": {"218": 5}, "hangar_item_quantities": {"218": 10}}},
        )
        self.assertEqual(merged["inventory_state"]["cargo_item_quantities"], {"218": 5})
        self.assertEqual(merged["inventory_state"]["hangar_item_quantities"], {"218": 10})

        # BF-T3B-05: bound-object moniker/bound_object/N=... nav RPC target_id extraction
        for svc_name in ("moniker", "bound_object", "N=1:123"):
            jump_moniker = {"service": svc_name, "method": "CmdStargateJump", "args": "(50000012,)", "error": "UserError('NotCloseEnoughToJump', {})"}
            self.assertFalse(
                self.oracle.is_expected_user_error(
                    jump_moniker,
                    "",
                    ui_state={"space": {"in_space": True, "nearby_balls": [{"item_id": 50000012, "group_id": 10, "distance_m": 1500.0}, {"item_id": 50000099, "group_id": 10, "distance_m": 9000.0}]}},
                )
            )
            self.assertTrue(
                self.oracle.is_expected_user_error(
                    jump_moniker,
                    "",
                    ui_state={"space": {"in_space": True, "nearby_balls": [{"item_id": 50000012, "group_id": 10, "distance_m": 4200.0}, {"item_id": 50000099, "group_id": 10, "distance_m": 1000.0}]}},
                )
            )

        # BF-T3B-06: V24 integer weaponsTimerState 100 (idle) vs 101/102 (active) and space.in_space required
        self.assertFalse(
            self.oracle.is_expected_user_error(
                "UserError('WeaponsTimerActive', {})",
                "",
                ui_state={"space": {"in_space": True}, "timers_state": {"weapons_timer_active": True, "weapons_timer_state": 100}},
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                "UserError('WeaponsTimerActive', {})",
                "",
                ui_state={"timers_state": {"weapons_timer_active": True, "weapons_timer_state": 101}},
            )
        )
        self.assertTrue(
            self.oracle.is_expected_user_error(
                "UserError('WeaponsTimerActive', {})",
                "",
                ui_state={"space": {"in_space": True}, "timers_state": {"weapons_timer_active": True, "weapons_timer_state": 102}},
            )
        )

        # BF-T3B-07: blocking-module scoping, server maxdist<2500 floor, ShipInWarp align guard, fitting nearby_balls required, hook active/reactivation/idle 100
        self.assertFalse(
            self.oracle.is_expected_user_error(
                "UserError('CantMoveWhileModuleActive', {})",
                "",
                ui_state={"space": {"in_space": True}, "ship_state": {"modules": [{"item_id": 701, "type_id": 434, "name": "1MN Afterburner II", "is_active": True, "blocks_move": False}]}},
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                "UserError('NotCloseEnoughToJump', {'maxdist': 500})",
                "",
                ui_state={"space": {"in_space": True, "nearby_balls": [{"item_id": 50000012, "group_id": 10, "distance_m": 1200.0}]}},
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                "UserError('ShipInWarp', {})",
                "",
                ui_state={"space": {"in_space": True, "ego": {"mode": 1, "has_warp_dest_cache": True, "fx_activations": ["effects.Warping"]}}},
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                "UserError('CannotUnfitInSpace', {})",
                "",
                ui_state={"space": {"in_space": True, "overview_entries": []}},
            )
        )

        # Hook BF-T3B-06 & BF-T3B-07 checks: passive slot effects + opaque widget/expired reactivationTimer + idle weaponsTimerState=100
        passive_mod = types.SimpleNamespace(
            itemID=9002,
            typeID=434,
            flagID=27,
            locationID=1001,
            categoryID=7,
            activeEffects={11: True, 16: True, 40: True, 42: True, "online": True, 10: {"isActive": False}},
            reactivationTimer=134000000050000000,
            disallowDocking=0.0,
            siegeModeWarpStatus=0.0,
        )
        widget_mod = types.SimpleNamespace(
            itemID=9003,
            typeID=434,
            flagID=28,
            locationID=1001,
            categoryID=7,
            activeEffects={16: True, 10: types.SimpleNamespace()},
            reactivationTimer=types.SimpleNamespace(),
            disallowDocking=0.0,
            siegeModeWarpStatus=0.0,
        )
        ship_passive = types.SimpleNamespace(itemID=1001, typeID=587, capacity=100.0, charge=100.0, modules=[passive_mod, widget_mod])

        class PassiveStateMgr(object):
            invItems = {1001: ship_passive, 9002: passive_mod, 9003: widget_mod}
            def GetSublocation(self, _s, _f): return None
            def GetItem(self, k, *_a): return self.invItems.get(k)
            def GetAttribute(self, k, a): return {"disallowDocking": 0.0, "siegeModeWarpStatus": 0.0}.get(a) if k in (9002, 9003) else None
            def GetTypeAttribute2(self, _t, _a): return None

        sm_p = PassiveStateMgr()
        fake_cw_idle = types.SimpleNamespace(GetWeaponsTimers=lambda: (100, 0))
        fake_blue_p = types.SimpleNamespace(os=types.SimpleNamespace(GetSimTime=lambda: 134000000100000000))
        fake_sm_p = types.SimpleNamespace(
            services={
                "godma": types.SimpleNamespace(stateManager=sm_p, GetItem=sm_p.GetItem, GetStateManager=lambda: sm_p),
                "crimewatchSvc": fake_cw_idle,
            },
            GetService=lambda n: fake_sm_p.services.get(n),
        )
        sess_p = types.SimpleNamespace(clientID=0, userid=1, charid=42, shipid=1001, stationid=None, structureid=None, solarsystemid=30000142, solarsystemid2=30000142)
        with mock.patch.dict(builtins.__dict__, {"session": sess_p, "sm": fake_sm_p}, clear=False), \
             mock.patch.dict(sys.modules, {"blue": fake_blue_p, "uthread": None}, clear=False), \
             mock.patch.object(hook, "__builtin__", types.SimpleNamespace(session=sess_p, sm=fake_sm_p)), \
             mock.patch.object(hook, "_get_uicore", return_value=None):
            snap_p = hook._get_state_snapshot(fake_sm_p)
        mods_by_id = {m["item_id"]: m for m in snap_p["ship_state"]["modules"]}
        m_p = mods_by_id[9002]
        self.assertIs(m_p["is_active"], False)
        self.assertIs(m_p["in_reactivation_delay"], False)
        self.assertIs(m_p["blocks_dock"], False)
        self.assertIs(m_p["blocks_move"], False)
        m_w = mods_by_id[9003]
        self.assertIs(m_w["is_active"], False)
        self.assertNotIn("in_reactivation_delay", m_w)
        self.assertIs(snap_p["timers_state"]["weapons_timer_active"], False)
        self.assertEqual(snap_p["timers_state"]["weapons_timer_state"], 100)

        # BF-T3B-08 & BF-T3B-R2-02: WarpDistanceTooClose dispatches actively and extracts warp_target_id, action["distance"], and space_command target names
        ok_wd, det_wd = self.oracle.classify_expected_user_error(
            "UserError('WarpDistanceTooClose', {})",
            "",
            ui_state={"space": {"in_space": True, "nearby_balls": [{"item_id": 40009076, "name": "Jita IV - Moon 4", "distance_m": 152000.0}]}},
            action={"type": "space_command", "target": "warp_to Jita IV - Moon 4", "distance": 10000.0},
            flight_recorder={"warp_target_id": 40009076},
        )
        self.assertTrue(ok_wd)
        self.assertEqual((det_wd or {}).get("key"), "WarpDistanceTooClose")
        self.assertAlmostEqual((det_wd or {}).get("effective_distance_m"), 142000.0, places=1)
        # Same target with distance=0 (effective 152km >= 150km) MUST fail closed!
        self.assertFalse(
            self.oracle.is_expected_user_error(
                "UserError('WarpDistanceTooClose', {})",
                "",
                ui_state={"space": {"in_space": True, "nearby_balls": [{"item_id": 40009076, "distance_m": 152000.0}]}},
                action={"type": "click_widget", "item_id": 40009076},
                flight_recorder={"warp_target_id": 40009076},
            )
        )

    def test_bf_t3b_r2_01_03_04_05_hook_live_formats_and_verifiers(self):
        import builtins
        import sys
        import types
        from unittest import mock
        from test_playtester_hook_and_site import _load_hook_with_py2_stubs

        hook = _load_hook_with_py2_stubs()
        now_ft = 134000000100000000

        # BF-T3B-R2-01 (zero timer, tuple reactivation timer) + R2-03 (10-element V24 activeEffects list) + R2-04 (independent disallowDocking / siegeModeWarpStatus + evetypes.GetName fallback)
        mod_list_active = types.SimpleNamespace(
            itemID=9101,
            typeID=21096,
            flagID=27,
            locationID=1001,
            categoryID=7,
            activeEffects={
                16: [9101, 42, 1001, None, None, [], 16, now_ft - 50000000, 1000.0, 1000],
                10: [9101, 42, 1001, None, None, [], 10, now_ft - 20000000, 10000.0, 1000],
            },
            reactivationTimer=(now_ft - 10000000, 5000.0),
        )
        mod_react_zero = types.SimpleNamespace(
            itemID=9102,
            typeID=434,
            flagID=28,
            locationID=1001,
            categoryID=7,
            activeEffects={
                11: [9102, 42, 1001, None, None, [], 11, now_ft, 0.0, 0],
                10: [9102, 42, 1001, None, None, [], 10, now_ft - 90000000, 1000.0, 0],
            },
            reactivationTimer=0,
        )
        ship_r2 = types.SimpleNamespace(itemID=1001, typeID=587, capacity=100.0, charge=100.0, modules=[mod_list_active, mod_react_zero])

        class R2StateMgr(object):
            invItems = {1001: ship_r2, 9101: mod_list_active, 9102: mod_react_zero}
            def GetSublocation(self, _s, _f): return None
            def GetItem(self, k, *_a): return self.invItems.get(k)
            def GetAttribute(self, k, a):
                if k == 9101 and a == "disallowDocking":
                    return 1.0
                if k == 9102 and a == "siegeModeWarpStatus":
                    return 0.0
                return None
            def GetTypeAttribute2(self, _t, _a): return None

        sm_r2 = R2StateMgr()
        fake_blue = types.SimpleNamespace(os=types.SimpleNamespace(GetSimTime=lambda: now_ft))
        fake_evetypes = types.SimpleNamespace(GetName=lambda tid: "Cynosural Field Generator I" if tid == 21096 else "1MN Afterburner II")
        fake_sm = types.SimpleNamespace(
            services={"godma": types.SimpleNamespace(stateManager=sm_r2, GetItem=sm_r2.GetItem, GetStateManager=lambda: sm_r2)},
            GetService=lambda n: fake_sm.services.get(n),
        )
        sess_r2 = types.SimpleNamespace(clientID=0, userid=1, charid=42, shipid=1001, stationid=None, structureid=None, solarsystemid=30000142, solarsystemid2=30000142)
        with mock.patch.dict(builtins.__dict__, {"session": sess_r2, "sm": fake_sm}, clear=False), \
             mock.patch.dict(sys.modules, {"blue": fake_blue, "evetypes": fake_evetypes, "uthread": None}, clear=False), \
             mock.patch.object(hook, "__builtin__", types.SimpleNamespace(session=sess_r2, sm=fake_sm)), \
             mock.patch.object(hook, "_get_uicore", return_value=None):
            snap_r2 = hook._get_state_snapshot(fake_sm)

        mods_r2 = {m["item_id"]: m for m in snap_r2["ship_state"]["modules"]}
        m1 = mods_r2[9101]
        self.assertIs(m1["is_active"], True)
        self.assertIs(m1["in_reactivation_delay"], True)
        self.assertEqual(m1["name"], "Cynosural Field Generator I")
        self.assertIs(m1["blocks_dock"], True)
        self.assertNotIn("blocks_move", m1)
        m2 = mods_r2[9102]
        self.assertIs(m2["is_active"], False)
        self.assertIs(m2["in_reactivation_delay"], False)
        self.assertIs(m2["blocks_move"], False)
        self.assertNotIn("blocks_dock", m2)

        # Cyno without siegeModeWarpStatus attribute still passes CantMoveWhileModuleActive via evetypes name fallback!
        self.assertTrue(
            self.oracle.is_expected_user_error(
                "UserError('CantMoveWhileModuleActive', {})",
                "",
                ui_state={"space": {"in_space": True}, "ship_state": snap_r2["ship_state"]},
            )
        )
        # BF-T3B-R2-04: Unnamed non-blocking module MUST fail closed even when moduleType is supplied!
        self.assertFalse(
            self.oracle.is_expected_user_error(
                "UserError('CantDockWhileModuleActive', {'moduleType': (4, 434)})",
                "",
                ui_state={"space": {"in_space": True}, "ship_state": {"modules": [{"item_id": 701, "type_id": 434, "is_active": True}]}},
            )
        )
        # BF-T3B-R2-05: Missing session/space location state MUST fail closed for CannotLoadNotEnoughCharges!
        self.assertFalse(
            self.oracle.is_expected_user_error(
                "UserError('CannotLoadNotEnoughCharges', {'chargeTypeID': 218})",
                "",
                ui_state={"inventory_state": {"cargo_item_quantities": {}}},
            )
        )


class TestTrack3cStateCheckedUserErrorVerifiers(unittest.TestCase):
    """Fail-closed Track 3c verifiers & zero-RPC Py2.7 hook telemetry checks (#1539)."""

    def setUp(self) -> None:
        self.oracle = playtester.PlaytesterBugOracle

    def _assert_fail_closed(self, err_obj, confirming_state, neg_states, *, action=None, flight_recorder=None):
        self.assertFalse(
            self.oracle.is_expected_user_error(err_obj, "", ui_state=None, action=action, flight_recorder=flight_recorder),
            f"Expected ui_state=None fail-closed for {err_obj!r}",
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(err_obj, "", ui_state={}, action=action, flight_recorder=flight_recorder),
            f"Expected empty ui_state fail-closed for {err_obj!r}",
        )
        for idx, neg in enumerate(neg_states):
            self.assertFalse(
                self.oracle.is_expected_user_error(err_obj, "", ui_state=neg, action=action, flight_recorder=flight_recorder),
                f"Expected negative state #{idx} fail-closed for {err_obj!r}",
            )
        ok, det = self.oracle.classify_expected_user_error(
            err_obj, "", ui_state=confirming_state, action=action, flight_recorder=flight_recorder
        )
        self.assertTrue(ok, f"Expected confirming state pass for {err_obj!r}: det={det!r}")
        self.assertIsInstance(det, dict)
        self.assertIs(det.get("verified"), True, det)
        return det

    def test_track3c_inventory_docking_and_ship_state_verifiers(self):
        # 1. InventoryNotAccessible & inventory-RPC AccessDenied (non-inventory AccessDenied stays rejected!)
        inacc_err = {
            "service": "invbroker",
            "method": "GetInventoryFromId",
            "args": "(88001,)",
            "error": "UserError('AccessDenied', {})",
        }
        self._assert_fail_closed(
            inacc_err,
            {
                "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                "space": {"in_space": True, "nearby_balls": [{"item_id": 88001, "category_id": 2, "group_id": 12, "distance_m": 4500.0}]},
            },
            [
                # Active ship itself MUST fail closed!
                {
                    "session": {"charid": 42, "shipid": 88001, "solarsystemid": 30000142},
                    "space": {"in_space": True, "ballpark_ready": True, "nearby_balls": []},
                },
                # Own container within 2500m MUST fail closed!
                {
                    "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                    "space": {"in_space": True, "ballpark_ready": True, "nearby_balls": [{"item_id": 88001, "owner_id": 42, "distance_m": 1200.0}]},
                },
            ],
        )
        non_inv_access_denied = {
            "service": "walletMgr",
            "method": "GiveCash",
            "args": "(88001, 100.0)",
            "error": "UserError('AccessDenied', {})",
        }
        self.assertFalse(
            self.oracle.is_expected_user_error(
                non_inv_access_denied,
                "",
                ui_state={
                    "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                    "space": {"in_space": True, "ballpark_ready": True, "nearby_balls": [{"item_id": 88001, "distance_m": 4500.0}]},
                },
            )
        )
        self._assert_fail_closed(
            {"service": "invbroker", "method": "GetInventoryFromId", "args": "(88002,)", "error": "UserError('InventoryNotAccessible', {})"},
            {
                "session": {"charid": 42, "stationid": 60003760},
                "inventory_state": {
                    "hangar_item_count": 1,
                    "hangar_containers_seen": ["StationHangar"],
                    "station_inventory_complete": True,
                    "item_metadata_truncated": False,
                    "item_metadata_by_id": {"555": {"type_id": 34}},
                },
            },
            [
                {"session": {"charid": 42, "stationid": 60003760, "shipid": 88002}},
                {"session": {"charid": 42, "stationid": 88002}},
            ],
        )

        # 2. DockingRequestDenied
        dock_err = {"service": "station", "method": "Dock", "args": "(60003760,)", "error": "UserError('DockingRequestDenied', {})"}
        self._assert_fail_closed(
            dock_err,
            {
                "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                "space": {
                    "in_space": True,
                    "security_status": 0.9,
                    "nearby_balls": [{"item_id": 60003760, "category_id": 3, "group_id": 15, "distance_m": 1000.0}],
                },
                "ship_state": {"ship_group_id": 25},
                "timers_state": {"criminal_timer_active": True},
            },
            [
                # Normal subcap without timers at NPC station MUST fail closed
                {
                    "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                    "space": {
                        "in_space": True,
                        "nearby_balls": [{"item_id": 60003760, "category_id": 3, "group_id": 15, "distance_m": 1000.0}],
                    },
                    "ship_state": {"ship_group_id": 25},
                    "timers_state": {"criminal_timer_active": False, "weapons_timer_active": False},
                },
            ],
        )
        # Capital ship at NPC station is also confirmed denial
        self.assertTrue(
            self.oracle.is_expected_user_error(
                dock_err,
                "",
                ui_state={
                    "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                    "space": {
                        "in_space": True,
                        "nearby_balls": [{"item_id": 60003760, "category_id": 3, "group_id": 15, "distance_m": 1000.0}],
                    },
                    "ship_state": {"ship_group_id": 659},
                },
            )
        )

        # 3. AlreadyHaveShipInStation
        self._assert_fail_closed(
            "UserError('AlreadyHaveShipInStation', {})",
            {
                "session": {"charid": 42, "stationid": 60003760, "shipid": 1001},
                "space": {"in_space": False},
                "inventory_state": {"hangar_has_corvette": True, "hangar_ship_group_ids": [237]},
            },
            [
                {
                    "session": {"charid": 42, "stationid": 60003760, "shipid": 1001},
                    "space": {"in_space": False},
                    "inventory_state": {"hangar_has_corvette": False, "hangar_ship_group_ids": [25]},
                },
            ],
        )

        # 4. CannotPlaceActiveShipInAnotherHangar
        self._assert_fail_closed(
            {"service": "invbroker", "method": "Add", "args": "(1001,)", "error": "UserError('CannotPlaceActiveShipInAnotherHangar', {})"},
            {"session": {"charid": 42, "shipid": 1001, "stationid": 60003760}},
            [
                {"session": {"charid": 42, "shipid": 2002, "stationid": 60003760}},
            ],
        )

    def test_track3c_targeting_warp_and_combat_verifiers(self):
        # 5. TargetNotFound
        self._assert_fail_closed(
            {"service": "target", "method": "AddTarget", "args": "(99001,)", "error": "UserError('TargetNotFound', {})"},
            {
                "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                "space": {"in_space": True, "ballpark_ready": True, "nearby_balls": []},
                "locked_targets": [],
            },
            [
                # Still present in grid -> fail closed
                {
                    "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                    "space": {"in_space": True, "ballpark_ready": True, "nearby_balls": [{"item_id": 99001, "distance_m": 8000.0}]},
                    "locked_targets": [],
                },
            ],
        )

        # 6. TargetingFailed + wire alias UnableToTarget (must reject if already locked #749!)
        self._assert_fail_closed(
            {"service": "target", "method": "AddTarget", "args": "(99002,)", "error": "UserError('UnableToTarget', {})"},
            {
                "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                "space": {
                    "in_space": True,
                    "ego": {},
                    "nearby_balls": [{"item_id": 99002, "distance_m": 12000.0}],
                },
                "ship_state": {"max_locked_targets": 2, "max_target_range_m": 40000.0},
                "locked_targets": [9001, 9002],
            },
            [
                {
                    "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                    "space": {
                        "in_space": True,
                        "ego": {},
                        "nearby_balls": [{"item_id": 99002, "distance_m": 12000.0}],
                    },
                    "ship_state": {"max_locked_targets": 4, "max_target_range_m": 40000.0},
                    "locked_targets": [9001],
                },
                # Already locked MUST fail closed (#749)
                {
                    "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                    "space": {
                        "in_space": True,
                        "ego": {"is_cloaked": True},
                        "nearby_balls": [{"item_id": 99002, "distance_m": 12000.0}],
                    },
                    "ship_state": {"max_locked_targets": 4, "max_target_range_m": 40000.0},
                    "locked_targets": [99002],
                },
            ],
        )

        # 7. InvalidTarget (including self-target / mining laser on non-asteroid)
        self._assert_fail_closed(
            {"error": "UserError('InvalidTargetForModule', {'targetID': 7701})"},
            {
                "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                "space": {"in_space": True, "nearby_balls": [{"item_id": 7701, "category_id": 6, "group_id": 25, "distance_m": 5000.0}]},
                "ship_state": {"modules": [{"item_id": 501, "group_id": 54, "name": "Miner I"}]},
            },
            [
                {
                    "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                    "space": {"in_space": True, "nearby_balls": [{"item_id": 7701, "category_id": 25, "group_id": 450, "distance_m": 5000.0}]},
                    "ship_state": {"modules": [{"item_id": 501, "group_id": 54, "name": "Miner I"}]},
                },
            ],
            action={"type": "activate_module", "target": "ModuleButton_501", "target_id": 7701},
        )

        # 8. WarpDestinationGone & wire InvalidWarpDestination
        self._assert_fail_closed(
            {"service": "michelle", "method": "CmdWarpToStuff", "args": "('item', 44001, 0.0)", "error": "UserError('InvalidWarpDestination', {})"},
            {
                "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                "space": {"in_space": True, "ballpark_ready": True, "nearby_balls": []},
                "bookmarks_state": {"count": 0, "names": [], "items": [], "truncated": False},
            },
            [
                {
                    "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                    "space": {"in_space": True, "ballpark_ready": True, "nearby_balls": [{"item_id": 44001, "distance_m": 250000.0}]},
                    "bookmarks_state": {"count": 0, "names": [], "items": [], "truncated": False},
                },
            ],
        )

        # 9. CannotFireDoomsdayAtOwnShip ("Cannot fire doomsday at own ship")
        self._assert_fail_closed(
            {"service": "dogmaIM", "method": "Activate", "args": "(501, 'doomsday', 1001)", "error": "UserError('CustomInfo', {'info': 'Cannot fire doomsday at own ship'})"},
            {"session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142}, "space": {"in_space": True}},
            [{"session": {"charid": 42, "shipid": 2002, "solarsystemid": 30000142}, "space": {"in_space": True}}],
        )

        # 10. LanceFiringLockActive
        self._assert_fail_closed(
            "UserError('LanceFiringLockActive', {})",
            {"session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142}, "space": {"in_space": True, "ego": {"lance_caster_lock": True}}, "timers_state": {"lance_firing_lock_active": True}},
            [{"session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142}, "space": {"in_space": True, "ego": {"lance_caster_lock": True}}, "timers_state": {"lance_firing_lock_active": False}}],
        )

    def test_track3c_fitting_drone_bay_and_refit_verifiers(self):
        # 11. NotEnoughDroneBaySpace
        self._assert_fail_closed(
            "UserError('NotEnoughDroneBaySpace', {'volume': 25.0, 'available': 10.0})",
            {"inventory_state": {"drone_bay_capacity_m3": 25.0, "drone_bay_used_m3": 15.0, "drone_bay_free_m3": 10.0}},
            [{"inventory_state": {"drone_bay_capacity_m3": 50.0, "drone_bay_used_m3": 15.0, "drone_bay_free_m3": 35.0}}],
            action={"type": "move_drone", "volume_m3": 25.0},
        )

        # 12. NotEnoughSpecialBaySpace
        self._assert_fail_closed(
            {"service": "invbroker", "method": "Add", "args": "(701, 1001, 134)", "error": "UserError('NotEnoughSpecialBaySpace', {'volume': 6000.0, 'available': 5000.0})"},
            {
                "inventory_state": {
                    "special_bays": {"134": {"flag_id": 134, "capacity_m3": 10000.0, "used_m3": 5000.0, "free_m3": 5000.0}},
                    "item_metadata_by_id": {"701": {"type_id": 34, "unit_volume_m3": 6000.0, "quantity": 1}},
                }
            },
            [
                {
                    "inventory_state": {
                        "special_bays": {"134": {"flag_id": 134, "capacity_m3": 15000.0, "used_m3": 5000.0, "free_m3": 10000.0}},
                        "item_metadata_by_id": {"701": {"type_id": 34, "unit_volume_m3": 6000.0, "quantity": 1}},
                    }
                }
            ],
        )

        # 13. NoDroneManagementAbilitiesLeft (including launch_count exceeding remaining slots)
        self._assert_fail_closed(
            {"service": "michelle", "method": "LaunchDrones", "args": "([801, 802, 803],)", "error": "UserError('NoDroneManagementAbilitiesLeft', {})"},
            {
                "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                "space": {"in_space": True, "active_drones_count": 3},
                "ship_state": {"ship_id": 1001, "max_active_drones": 5},
            },
            [
                {
                    "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                    "space": {"in_space": True, "active_drones_count": 1},
                    "ship_state": {"ship_id": 1001, "max_active_drones": 5},
                },
            ],
        )

        # 14. IncompatibleAmmo
        self._assert_fail_closed(
            {"service": "dogmaIM", "method": "LoadAmmo", "args": "(1001, [501], 24519)", "error": "UserError('IncompatibleAmmo', {})"},
            {
                "ship_state": {"modules": [{"item_id": 501, "takes_charge": True, "charge_size": 1, "charge_group_ids": [85]}]},
            },
            [
                {
                    "ship_state": {"modules": [{"item_id": 501, "takes_charge": True, "charge_size": 3, "charge_group_ids": [85]}]},
                },
            ],
            action={"type": "load_ammo", "charge_group_id": 85, "charge_size": 3},
        )
        # Also confirm incompatible charge group rejects cleanly and compatible charge fails closed
        self.assertTrue(
            self.oracle.is_expected_user_error(
                {"service": "dogmaIM", "method": "LoadAmmo", "args": "(1001, [501], 24519)", "error": "UserError('IncompatibleAmmo', {})"},
                "",
                ui_state={"ship_state": {"modules": [{"item_id": 501, "takes_charge": True, "charge_size": 1, "charge_group_ids": [85]}]}},
                action={"type": "load_ammo", "charge_group_id": 86, "charge_size": 1},
            )
        )

        # 15. CantFitToMany
        self._assert_fail_closed(
            {"error": "UserError('MaxGroupFittedExceeded', {'groupID': 60})"},
            {"ship_state": {"modules": [{"item_id": 501, "group_id": 60, "max_group_fitted": 1}]}},
            [{"ship_state": {"modules": [{"item_id": 501, "group_id": 60, "max_group_fitted": 2}]}}],
            action={"type": "fit", "group_id": 60},
        )

        # 16. FittingValidationFailed (calibration + slots)
        self._assert_fail_closed(
            "UserError('CustomInfo', {'info': 'FittingValidationFailed: Insufficient calibration'})",
            {"ship_state": {"upgrade_capacity": 400.0, "upgrade_load": 400.0, "modules": []}},
            [{"ship_state": {"upgrade_capacity": 400.0, "upgrade_load": 100.0, "modules": []}}],
        )

        # 17. FittingHasSkillPrerequisites
        self._assert_fail_closed(
            "UserError('FittingHasSkillPrerequisites', {})",
            {"fitting_item_required_skills": {"3300": 4}, "skills_state": {"trained_skill_levels": {"3300": 2}}},
            [{"fitting_item_required_skills": {"3300": 4}, "skills_state": {"trained_skill_levels": {"3300": 5}}}],
        )

        # 18. CannotRefitWithWeaponsTimer (must fail closed docked or idle!)
        self._assert_fail_closed(
            "UserError('CannotRefitWithWeaponsTimer', {})",
            {
                "session": {"charid": 42, "solarsystemid": 30000142, "shipid": 1001},
                "space": {"in_space": True},
                "timers_state": {"weapons_timer_active": True, "weapons_timer_state": 102},
            },
            [
                {
                    "session": {"charid": 42, "stationid": 60003760, "shipid": 1001},
                    "space": {"in_space": False},
                    "timers_state": {"weapons_timer_active": True, "weapons_timer_state": 102},
                },
                {
                    "session": {"charid": 42, "solarsystemid": 30000142, "shipid": 1001},
                    "space": {"in_space": True},
                    "timers_state": {"weapons_timer_active": True, "weapons_timer_state": 100},
                },
            ],
        )

    def test_track3c_skills_verifiers_and_flight_recorder_enforcement(self):
        # 19. SkillPrerequisiteNotMet
        self._assert_fail_closed(
            "UserError('SkillPrerequisiteNotMet', {})",
            {"skills_state": {"trained_skill_levels": {"3300": 2}, "skill_required_skills": {"3301": {"3300": 3}}}},
            [{"skills_state": {"trained_skill_levels": {"3300": 4}, "skill_required_skills": {"3301": {"3300": 3}}}}],
            action={"skill_type_id": 3301},
        )

        # 20. QueueCannotPlaceSkillBeforeRequirements
        self._assert_fail_closed(
            "UserError('QueueCannotPlaceSkillBeforeRequirements', {})",
            {
                "skills_state": {
                    "trained_skill_levels": {"3300": 1},
                    "queue_len": 0,
                    "queue_items": [],
                    "skill_required_skills": {"3301": {"3300": 3}},
                }
            },
            [
                {
                    "skills_state": {
                        "trained_skill_levels": {"3300": 1},
                        "queue_len": 1,
                        "queue_items": [{"type_id": 3300, "level": 3}],
                        "skill_required_skills": {"3301": {"3300": 3}},
                    }
                },
            ],
            action={"skill_type_id": 3301, "queue_position": 1},
        )

        # 21. SkillAlreadyKnown (and SkillAlreadyInjected alias)
        self._assert_fail_closed(
            {"service": "skills", "method": "InjectSkillIntoBrain", "args": "([701],)", "error": "UserError('SkillAlreadyInjected', {})"},
            {
                "skills_state": {"trained_skill_levels": {"3300": 1}, "injected_skill_types": [3300]},
                "inventory_state": {"item_metadata_by_id": {"701": {"type_id": 3300}}},
            },
            [
                {
                    "skills_state": {"trained_skill_levels": {"3300": 1}, "injected_skill_types": [3300]},
                    "inventory_state": {"item_metadata_by_id": {"701": {"type_id": 3305}}},
                },
            ],
        )

        # Flight recorder analyzer MUST flag unverified retired errors (no BENIGN_FLIGHT_FLOW_MARKERS leak)
        for unv_code in (
            "SkillAlreadyKnown",
            "TargetNotFound",
            "DockingRequestDenied",
            "CantFitToMany",
        ):
            calls = [
                {"service": "svc", "method": "Op", "seq": 50 + idx, "ts": 500.0 + idx, "status": "ERR", "error": f"UserError('{unv_code}', {{}})"}
                for idx in range(4)
            ]
            anoms = self.oracle.analyze_flight_recorder_anomalies(calls, ui_state=None)
            self.assertEqual(len(anoms), 1, unv_code)
            self.assertEqual(anoms[0]["kind"], "flight_recorder_rpc_anomaly", unv_code)

    def test_track3c_hook_collects_drone_special_bay_hangar_ship_and_dogma_fields(self):
        hook = _load_py2_harness_module("evomu_playtester_hook.py", stub_helpers=True)
        get_inv_mock = mock.Mock(side_effect=AssertionError("GetInventoryFromId must never be called"))

        ship_id = 2002
        char_id = 42

        class _FakeItem(object):
            def __init__(self, itemID, typeID, locationID, flagID, categoryID=None, groupID=None, quantity=1, attrs=None):
                self.itemID = itemID
                self.typeID = typeID
                self.locationID = locationID
                self.flagID = flagID
                if categoryID is not None:
                    self.categoryID = categoryID
                if groupID is not None:
                    self.groupID = groupID
                self.quantity = quantity
                for k, v in (attrs or {}).items():
                    setattr(self, k, v)

        ship_obj = _FakeItem(
            ship_id,
            587,
            30000142,
            0,
            categoryID=6,
            groupID=25,
            attrs={
                "charge": 100.0,
                "capacitorCapacity": 200.0,
                "maxLockedTargets": 6,
                "hiSlots": 4,
                "medSlots": 3,
                "lowSlots": 3,
                "rigSlots": 3,
                "turretSlotsLeft": 1,
                "launcherSlotsLeft": 1,
                "upgradeCapacity": 400.0,
                "upgradeLoad": 150.0,
                "droneCapacity": 25.0,
                "droneBandwidth": 25.0,
                "droneBandwidthUsed": 10.0,
            },
        )
        char_obj = _FakeItem(char_id, 1373, 60003760, 0, attrs={"maxLockedTargets": 4, "maxActiveDrones": 3})
        dcu_mod = _FakeItem(
            5501,
            2048,
            ship_id,
            11,
            categoryID=7,
            groupID=60,
            attrs={"maxGroupFitted": 1, "maxTypeFitted": 1, "requiredSkill1": 3392, "requiredSkill1Level": 1},
        )
        turret_mod = _FakeItem(
            5502,
            561,
            ship_id,
            27,
            categoryID=7,
            groupID=55,
            attrs={"capacity": 10.0, "chargeSize": 1, "chargeGroup1": 85},
        )
        rig_mod = _FakeItem(5503, 31790, ship_id, 92, categoryID=7, groupID=773, attrs={})

        class _StateMgr:
            invItems = {ship_id: ship_obj, char_id: char_obj, 5501: dcu_mod, 5502: turret_mod, 5503: rig_mod}

            def GetAttribute(self, iid, attr_name):
                rec = self.invItems.get(iid)
                return getattr(rec, attr_name, None) if rec is not None else None

            def GetType(self, tid):
                if tid == 3301:
                    return types.SimpleNamespace(requiredSkill1=3300, requiredSkill1Level=3)
                return None

        sm_mgr = _StateMgr()
        fake_godma = types.SimpleNamespace(stateManager=sm_mgr)

        class _ListedCont(object):
            def __init__(self, listed, items, caps_by_flag):
                self.listed = listed
                self.cachedItems = {i.itemID: i for i in items}
                self._caps = caps_by_flag

            def GetCapacity(self, flag=None):
                c, u = self._caps[flag]
                return types.SimpleNamespace(capacity=c, used=u)

        cargo_cont = _ListedCont({5, 87, 134}, [
            _FakeItem(701, 218, ship_id, 5, categoryID=8, groupID=85, quantity=10, attrs={"volume": 0.01}),
            _FakeItem(702, 2454, ship_id, 87, categoryID=18, groupID=100, quantity=2, attrs={"volume": 5.0}),
            _FakeItem(703, 1230, ship_id, 134, categoryID=25, groupID=450, quantity=100, attrs={"volume": 0.1}),
        ], {5: (100.0, 0.1), 87: (25.0, 10.0), 134: (5000.0, 10.0)})
        hangar_cont = _ListedCont({4}, [
            _FakeItem(801, 588, 60003760, 4, categoryID=6, groupID=237, quantity=1),
        ], {})
        fake_ic = types.SimpleNamespace(
            inventories={(ship_id, None): cargo_cont, (60003760, 4): hangar_cont},
            GetInventoryFromId=get_inv_mock,
        )
        fake_slims = {
            ship_id: types.SimpleNamespace(itemID=ship_id, typeID=587, groupID=25, categoryID=6),
            9001: types.SimpleNamespace(itemID=9001, typeID=2454, groupID=100, categoryID=18, ownerID=char_id, controllerID=ship_id),
            9002: types.SimpleNamespace(itemID=9002, typeID=2454, groupID=100, categoryID=18, ownerID=99999),
            9003: types.SimpleNamespace(itemID=9003, typeID=587, groupID=25, categoryID=6, name="CloakedShip", isCloaked=True),
        }
        fake_balls = {k: types.SimpleNamespace(id=k, mode=0, radius=20.0, x=100.0, y=0.0, z=0.0, isCloaked=(k == 9003)) for k in fake_slims}
        fake_michelle = types.SimpleNamespace(
            GetBallpark=lambda: types.SimpleNamespace(balls=fake_balls, slimItems=fake_slims, ego=ship_id, GetBall=lambda k: fake_balls.get(k))
        )
        fake_queue = [types.SimpleNamespace(trainingTypeID=3301 if i == 11 else 3300, trainingToLevel=1) for i in range(15)]
        fake_sk = types.SimpleNamespace(GetSkills=lambda: {3300: types.SimpleNamespace(trainedSkillLevel=2, trainedSkillPoints=1415.0)})
        fake_sq = types.SimpleNamespace(GetQueue=lambda: fake_queue)
        fake_fx = types.SimpleNamespace(GetAllBallActivationNames=lambda _sid: ["effects.Cloaking", "effects.Lance"])
        fake_cw = types.SimpleNamespace(HaveWeaponsTimer=lambda: True, GetWeaponsTimers=lambda: (101, 0), IsCriminal=lambda: True)
        fake_blue = types.SimpleNamespace(os=types.SimpleNamespace(GetSimTime=lambda: 100000000))
        fake_sm = types.SimpleNamespace(
            services={
                "godma": fake_godma,
                "invCache": fake_ic,
                "michelle": fake_michelle,
                "skills": fake_sk,
                "skillqueue": fake_sq,
                "fxSequencer": fake_fx,
                "crimewatchSvc": fake_cw,
            },
            GetService=lambda name: fake_sm.services.get(name),
        )
        sess = types.SimpleNamespace(
            userid=1, charid=char_id, shipid=ship_id, stationid=None, structureid=None, solarsystemid=30000142, mutating=False
        )
        # Re-point hangar container key to active ship/station so hangar check runs when stationid set too, first in-space snapshot:
        with mock.patch.dict(builtins.__dict__, {"session": sess, "sm": fake_sm}, clear=False), \
             mock.patch.dict(sys.modules, {"blue": fake_blue, "uthread": None}, clear=False), \
             mock.patch.object(hook, "__builtin__", types.SimpleNamespace(session=sess, sm=fake_sm)), \
             mock.patch.object(hook, "_get_uicore", return_value=None):
            snap = hook._get_state_snapshot(fake_sm)

        get_inv_mock.assert_not_called()
        ss = snap["ship_state"]
        self.assertEqual(ss["ship_group_id"], 25)
        self.assertEqual(ss["max_locked_targets"], 4)
        self.assertEqual(ss["max_active_drones"], 3)
        self.assertEqual(ss["hi_slots"], 4)
        self.assertEqual(ss["rig_slots"], 3)
        self.assertEqual(ss["upgrade_capacity"], 400.0)
        self.assertEqual(ss["upgrade_load"], 150.0)
        mods = {m["item_id"]: m for m in ss["modules"]}
        self.assertEqual(mods[5501]["max_group_fitted"], 1)
        self.assertEqual(mods[5501]["required_skills"], {"3392": 1})
        self.assertEqual(mods[5502]["charge_size"], 1)
        self.assertEqual(mods[5502]["charge_group_ids"], [85])
        self.assertIn(5503, mods)
        self.assertEqual(snap["space"]["active_drones_count"], 1)
        self.assertIs(snap["space"]["ego"]["is_cloaked"], True)
        self.assertIs(snap["space"]["ego"]["lance_caster_lock"], True)
        self.assertIs(snap["timers_state"]["criminal_timer_active"], True)
        self.assertIs(snap["timers_state"]["lance_firing_lock_active"], True)
        self.assertEqual(len(snap["skills_state"]["queue_items"]), 15)
        self.assertIn(3300, snap["skills_state"]["injected_skill_types"])
        self.assertEqual(snap["skills_state"]["skill_required_skills"]["3301"], {"3300": 3})
        inv = snap["inventory_state"]
        self.assertEqual(inv["drone_bay_free_m3"], 15.0)
        self.assertEqual(inv["special_bays"]["134"]["free_m3"], 4990.0)

        # Docked snapshot collects hangar_has_corvette and hangar_ship_group_ids
        sess_dock = types.SimpleNamespace(userid=1, charid=char_id, shipid=ship_id, stationid=60003760, structureid=None, solarsystemid=None, mutating=False)
        with mock.patch.dict(builtins.__dict__, {"session": sess_dock, "sm": fake_sm}, clear=False), \
             mock.patch.dict(sys.modules, {"blue": fake_blue, "uthread": None}, clear=False), \
             mock.patch.object(hook, "__builtin__", types.SimpleNamespace(session=sess_dock, sm=fake_sm)), \
             mock.patch.object(hook, "_get_uicore", return_value=None):
            snap_dock = hook._get_state_snapshot(fake_sm)
        self.assertIs(snap_dock["inventory_state"]["hangar_has_corvette"], True)
        self.assertIn(237, snap_dock["inventory_state"]["hangar_ship_group_ids"])

    def test_track3c_r1_review_regressions_bf_t3c_01_to_08_and_p2(self):
        # BF-T3C-01 + P2-8: DockingRequestDenied requires active blocking module (not passive/offline),
        # excludes Capsules (group 29), and checks security_status >= 0.45 for criminal timers.
        dock_err = {"service": "station", "method": "Dock", "args": "(60003760,)", "error": "UserError('DockingRequestDenied', {})"}
        base_dock_space = {
            "in_space": True,
            "ballpark_ready": True,
            "nearby_balls": [{"item_id": 60003760, "category_id": 3, "group_id": 15, "distance_m": 1000.0}],
        }
        self._assert_fail_closed(
            dock_err,
            {
                "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                "space": base_dock_space,
                "ship_state": {"ship_group_id": 25, "modules": [{"item_id": 501, "blocks_dock": True, "is_active": True}]},
            },
            [
                {
                    "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                    "space": base_dock_space,
                    "ship_state": {"ship_group_id": 25, "modules": [{"item_id": 501, "blocks_dock": True, "is_active": False}]},
                },
                {
                    "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                    "space": {
                        "in_space": True,
                        "ballpark_ready": True,
                        "nearby_balls": [{"item_id": 60003760, "category_id": 3, "group_id": 15, "distance_m": 1000.0, "security_status": 0.9}],
                    },
                    "ship_state": {"ship_group_id": 29},
                    "timers_state": {"criminal_timer_active": True, "weapons_timer_active": False},
                },
                {
                    "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                    "space": {
                        "in_space": True,
                        "ballpark_ready": True,
                        "nearby_balls": [{"item_id": 60003760, "category_id": 3, "group_id": 15, "distance_m": 1000.0, "security_status": 0.0}],
                    },
                    "ship_state": {"ship_group_id": 25},
                    "timers_state": {"criminal_timer_active": True},
                },
            ],
        )
        self.assertTrue(
            self.oracle.is_expected_user_error(
                dock_err,
                "",
                ui_state={
                    "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                    "space": {
                        "in_space": True,
                        "ballpark_ready": True,
                        "nearby_balls": [{"item_id": 60003760, "category_id": 3, "group_id": 15, "distance_m": 1000.0, "security_status": 0.9}],
                    },
                    "ship_state": {"ship_group_id": 25},
                    "timers_state": {"criminal_timer_active": True},
                },
            )
        )

        # BF-T3C-02: InvalidTarget keeps Upwell Structures (cat 65) and Wrecks/Containers (cat 2) targetable,
        # and separates Gas Cloud Harvesters (group 737 -> target group 711) from ore/ice miners.
        self._assert_fail_closed(
            {"error": "UserError('InvalidTargetForModule', {'targetID': 7701})"},
            {
                "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                "space": {"in_space": True, "ballpark_ready": True, "nearby_balls": [{"item_id": 7701, "category_id": 25, "group_id": 450, "distance_m": 5000.0}]},
                "ship_state": {"modules": [{"item_id": 501, "group_id": 737, "name": "Gas Cloud Scoop I"}]},
            },
            [
                {
                    "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                    "space": {"in_space": True, "ballpark_ready": True, "nearby_balls": [{"item_id": 7701, "category_id": 2, "group_id": 711, "distance_m": 5000.0}]},
                    "ship_state": {"modules": [{"item_id": 501, "group_id": 737, "name": "Gas Cloud Scoop I"}]},
                },
                {
                    "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                    "space": {"in_space": True, "ballpark_ready": True, "nearby_balls": [{"item_id": 7701, "category_id": 65, "group_id": 1657, "distance_m": 5000.0}]},
                    "ship_state": {"modules": [{"item_id": 501, "group_id": 55, "name": "125mm Gatling AutoCannon I"}]},
                },
                {
                    "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                    "space": {"in_space": True, "ballpark_ready": True, "nearby_balls": [{"item_id": 7701, "category_id": 2, "group_id": 12, "distance_m": 5000.0}]},
                    "ship_state": {"modules": [{"item_id": 501, "group_id": 55, "name": "125mm Gatling AutoCannon I"}]},
                },
            ],
            action={"type": "activate_module", "target": "ModuleButton_501", "target_id": 7701},
        )

        # BF-T3C-04 & BF-T3C-05: Add(moved_item, ship_id, 5) does not treat moved_item as inaccessible container;
        # docked requires hangar_containers_seen & untruncated item_metadata_by_id; space absence fails closed on
        # ballpark_ready=False, truncated flags, or membership in ballpark_item_ids; bookmarks_state.truncated fails closed.
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "invbroker", "method": "Add", "args": "(9901, 1001, 5)", "error": "UserError('InventoryNotAccessible', {})"},
                "",
                ui_state={
                    "session": {"charid": 42, "shipid": 1001, "stationid": 60003760},
                    "inventory_state": {
                        "hangar_containers_seen": ["StationHangar"],
                        "item_metadata_by_id": {},
                        "item_metadata_truncated": False,
                    },
                },
            )
        )
        for bad_space in (
            {"in_space": True, "ballpark_ready": False, "nearby_balls": []},
            {"in_space": True, "ballpark_ready": True, "nearby_balls_truncated": True, "nearby_balls": []},
            {"in_space": True, "ballpark_ready": True, "nearby_balls_truncated": True, "ballpark_ids_truncated": True, "ballpark_item_ids": [], "nearby_balls": []},
            {"in_space": True, "ballpark_ready": True, "ballpark_item_ids": [99001], "nearby_balls": []},
        ):
            self.assertFalse(
                self.oracle.is_expected_user_error(
                    {"service": "target", "method": "AddTarget", "args": "(99001,)", "error": "UserError('TargetNotFound', {})"},
                    "",
                    ui_state={"session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142}, "space": bad_space, "locked_targets": []},
                )
            )
        # 120..500 balls: nearby_balls truncated, untruncated ballpark_item_ids still proves absence!
        self.assertTrue(
            self.oracle.is_expected_user_error(
                {"service": "target", "method": "AddTarget", "args": "(99001,)", "error": "UserError('TargetNotFound', {})"},
                "",
                ui_state={
                    "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                    "space": {
                        "in_space": True,
                        "ballpark_ready": True,
                        "nearby_balls_truncated": True,
                        "ballpark_ids_truncated": False,
                        "ballpark_item_ids": [1001],
                        "nearby_balls": [],
                    },
                    "locked_targets": [],
                },
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "michelle", "method": "CmdWarpToStuff", "args": "('item', 44001, 0.0)", "error": "UserError('WarpDestinationGone', {})"},
                "",
                ui_state={
                    "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                    "space": {"in_space": True, "ballpark_ready": True, "nearby_balls": []},
                    "bookmarks_state": {"count": 1, "names": ["Safe"], "items": [], "truncated": True},
                },
            )
        )
        merged = playtester._merge_ui_state_snapshots(
            {
                "inventory_state": {"hangar_item_count": 0},
                "skills_state": {"queue_items": []},
            },
            {
                "inventory_state": {"hangar_containers_seen": ["StationHangar"], "item_metadata_truncated": True},
                "skills_state": {"queue_items": [{"type_id": 3300, "level": 1}]},
            },
        )
        self.assertEqual(merged["inventory_state"]["hangar_containers_seen"], ["StationHangar"])
        self.assertIs(merged["inventory_state"]["item_metadata_truncated"], True)
        self.assertEqual(merged["skills_state"]["queue_items"], [])

        # BF-T3C-06 & BF-T3C-07: QueueCannotPlaceSkillBeforeRequirements SaveSkillQueue + unknown position + empty trained_skill_levels
        self._assert_fail_closed(
            {"service": "skillqueue", "method": "SaveSkillQueue", "args": "([(3301, 1), (3300, 3)],)", "error": "UserError('QueueCannotPlaceSkillBeforeRequirements', {})"},
            {
                "skills_state": {
                    "trained_skill_levels": {"3300": 2},
                    "queue_items": [{"type_id": 3300, "level": 3}, {"type_id": 3301, "level": 1}],
                    "skill_required_skills": {"3301": {"3300": 3}},
                },
            },
            [
                {
                    "skills_state": {
                        "trained_skill_levels": {"3300": 3},
                        "queue_items": [{"type_id": 3300, "level": 3}],
                        "skill_required_skills": {"3301": {"3300": 3}},
                    },
                },
            ],
        )
        # Unknown queue_position MUST fail closed instead of assuming position 0; explicit position 0 passes
        unk_pos_state = {
            "skills_state": {
                "trained_skill_levels": {"3300": 2},
                "queue_len": 1,
                "queue_items": [{"type_id": 3300, "level": 3}],
                "skill_required_skills": {"3301": {"3300": 3}},
            },
        }
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "skillqueue", "method": "AddSkill", "args": "(3301, 1)", "error": "UserError('QueueCannotPlaceSkillBeforeRequirements', {})"},
                "",
                ui_state=unk_pos_state,
                action={"type": "queue_skill", "skill_type_id": 3301},
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "skillqueue", "method": "AddSkill", "args": "(3301, 1)", "error": "UserError('QueueCannotPlaceSkillBeforeRequirements', {})"},
                "",
                ui_state=unk_pos_state,
                action={"type": "queue_skill", "skill_type_id": 3301, "queue_position": 1},
            )
        )
        self.assertTrue(
            self.oracle.is_expected_user_error(
                {"service": "skillqueue", "method": "AddSkill", "args": "(3301, 1)", "error": "UserError('QueueCannotPlaceSkillBeforeRequirements', {})"},
                "",
                ui_state=unk_pos_state,
                action={"type": "queue_skill", "skill_type_id": 3301, "queue_position": 0},
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "skillqueue", "method": "SaveSkillQueue", "args": "([(3300, 3), (3301, 1)],)", "error": "UserError('QueueCannotPlaceSkillBeforeRequirements', {})"},
                "",
                ui_state={
                    "skills_state": {
                        "trained_skill_levels": {"3300": 2},
                        "queue_len": 0,
                        "queue_items": [],
                        "skill_required_skills": {"3301": {"3300": 3}},
                    },
                },
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "skillqueue", "method": "AddToEndOfSkillQueue", "args": "(3301, 1)", "error": "UserError('QueueCannotPlaceSkillBeforeRequirements', {})"},
                "",
                ui_state={
                    "skills_state": {
                        "trained_skill_levels": {},
                        "total_trained_skills": 5,
                        "queue_len": 1,
                        "queue_items": [{"type_id": 3300, "level": 3}],
                        "skill_required_skills": {"3301": {"3300": 3}},
                    },
                },
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "skillqueue", "method": "AddToEndOfSkillQueue", "args": "(3301, 1)", "error": "UserError('QueueCannotPlaceSkillBeforeRequirements', {})"},
                "",
                ui_state={
                    "skills_state": {
                        "trained_skill_levels": {"3300": 2},
                        "total_trained_skills": 1,
                        "queue_len": 1,
                        "queue_items": [{"type_id": 3300, "level": 3}],
                        "skill_required_skills": {"3301": {"3300": 3}},
                    },
                },
            )
        )
        self.assertTrue(
            self.oracle.is_expected_user_error(
                {"service": "skillqueue", "method": "AddToEndOfSkillQueue", "args": "(3301, 1)", "error": "UserError('QueueCannotPlaceSkillBeforeRequirements', {})"},
                "",
                ui_state={
                    "skills_state": {
                        "trained_skill_levels": {},
                        "total_trained_skills": 0,
                        "queue_len": 0,
                        "queue_items": [],
                        "skill_required_skills": {"3301": {"3300": 3}},
                    },
                },
            )
        )

        # BF-T3C-08: IncompatibleAmmo metadata lookup & BayCapacityShortfall split-stack safety
        self._assert_fail_closed(
            {"service": "dogmaIM", "method": "LoadAmmo", "args": "(1001, [501], 24519)", "error": "UserError('IncompatibleAmmo', {})"},
            {
                "ship_state": {"modules": [{"item_id": 501, "takes_charge": True, "charge_size": 1, "charge_group_ids": [85]}]},
                "inventory_state": {"item_metadata_by_id": {"901": {"type_id": 24519, "group_id": 85, "charge_size": 3}}},
            },
            [
                {
                    "ship_state": {"modules": [{"item_id": 501, "takes_charge": True, "charge_size": 1, "charge_group_ids": [85]}]},
                    "inventory_state": {"item_metadata_by_id": {"901": {"type_id": 24519, "group_id": 85, "charge_size": 1}}},
                },
            ],
        )
        self._assert_fail_closed(
            {"service": "invbroker", "method": "Add", "args": "(701, 1001, 5)", "error": "UserError('NotEnoughCargoSpace', {})"},
            {
                "inventory_state": {
                    "cargo_free_m3": 5.0,
                    "item_metadata_by_id": {"701": {"type_id": 34, "unit_volume_m3": 2.0, "quantity": 10}},
                },
            },
            [
                {
                    "inventory_state": {
                        "cargo_free_m3": 20.0,
                        "item_metadata_by_id": {"701": {"type_id": 34, "unit_volume_m3": 2.0, "quantity": 10}},
                    },
                },
            ],
            action={"type": "move_cargo", "item_id": 701, "quantity": 5},
        )
        # Missing move quantity on multi-unit stack MUST fail closed, while singleton quantity == 1 still confirms
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "invbroker", "method": "Add", "args": "(701, 1001, 5)", "error": "UserError('NotEnoughCargoSpace', {})"},
                "",
                ui_state={
                    "inventory_state": {
                        "cargo_free_m3": 5.0,
                        "item_metadata_by_id": {"701": {"type_id": 34, "unit_volume_m3": 2.0, "quantity": 10}},
                    },
                },
            )
        )
        self.assertTrue(
            self.oracle.is_expected_user_error(
                {"service": "invbroker", "method": "Add", "args": "(701, 1001, 5)", "error": "UserError('NotEnoughCargoSpace', {})"},
                "",
                ui_state={
                    "inventory_state": {
                        "cargo_free_m3": 5.0,
                        "item_metadata_by_id": {"701": {"type_id": 34, "unit_volume_m3": 8.0, "quantity": 1}},
                    },
                },
            )
        )

        # P2-1, P2-2, P2-3, P2-7 regressions
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"error": "UserError('MaxGroupFittedExceeded', {'groupID': 60, 'maxgroupfitted': 0})"},
                "",
                ui_state={"ship_state": {"modules": [{"item_id": 501, "group_id": 60, "max_group_fitted": 1}]}},
                action={"type": "fit", "item_id": 501, "group_id": 60},
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                "UserError('LanceFiringLockActive', {})",
                "",
                ui_state={"session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142}, "space": {"in_space": True, "ego": {"in_reactivation_delay": True}}},
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                "UserError('FittingHasSkillPrerequisites', {})",
                "",
                ui_state={
                    "ship_state": {"modules": [{"item_id": 501, "type_id": 2048, "required_skills": {"3392": 1}}, {"item_id": 502, "type_id": 2048, "required_skills": {"3392": 1}}]},
                    "skills_state": {"trained_skill_levels": {"3392": 0}, "total_trained_skills": 1},
                },
            )
        )
        doomsday_hl = "Unhandled exception in <TaskletExt ctxt='moduleButton.OnStateChange'>"
        doomsday_tb = (
            "  File \"eve/client/script/ui/inflight/shipModuleButton.py\", line 90, in OnStateChange\n"
            "  File \"eve/client/script/ui/inflight/shipModuleButton.py\", line 120, in ActivateEffect\n"
            "UserError: ('CustomInfo', {'info': 'Cannot fire doomsday at own ship'})\n"
        )
        self.assertFalse(
            playtester.PlaytesterBugOracle._is_unhandled_tasklet_traceback(
                doomsday_hl,
                doomsday_tb,
                ui_state={"session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142}, "space": {"in_space": True}},
                action={"type": "activate_module", "target_id": 1001},
            )
        )
        self.assertTrue(
            playtester.PlaytesterBugOracle._is_unhandled_tasklet_traceback(
                doomsday_hl,
                doomsday_tb,
                ui_state={"session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142}, "space": {"in_space": True}},
                action={"type": "activate_module", "target_id": 9999},
            )
        )

        # Hook regressions: BF-T3C-05/08, P2-4, P2-5, P2-9
        hook = _load_py2_harness_module("evomu_playtester_hook.py", stub_helpers=True)
        get_inv_mock = mock.Mock(side_effect=AssertionError("GetInventoryFromId must never be called"))
        ship_id = 2002
        char_id = 42

        class _HookItem(object):
            def __init__(self, itemID, typeID, locationID, flagID, attr_map=None, quantity=1):
                self.itemID = itemID
                self.typeID = typeID
                self.locationID = locationID
                self.flagID = flagID
                self.quantity = quantity
                self._attr_map = dict(attr_map or {})

        h_ship = _HookItem(ship_id, 587, 30000142, 0, attr_map={1152: 225.0, 1153: 999.0, "upgradeCapacity": 400.0, "hiSlots": 4})
        h_mod = _HookItem(5501, 2048, ship_id, 11, attr_map={"requiredSkill5": 3395, "requiredSkill5Level": 2, "requiredSkill6": 3396, "requiredSkill6Level": 4})
        h_cargo = _HookItem(701, 218, ship_id, 5, quantity=1, attr_map={"volume": 0.01})

        class _HookStateMgr(object):
            invItems = {ship_id: h_ship, 5501: h_mod}

            def GetAttribute(self, iid, attr_key):
                rec = self.invItems.get(iid)
                return rec._attr_map.get(attr_key) if rec is not None else None

            def GetType(self, tid):
                if tid == 218:
                    return types.SimpleNamespace(chargeSize=2)
                return None

        class _HookCont(object):
            def __init__(self, listed, items):
                self.listed = listed
                self.cachedItems = {i.itemID: i for i in items}

            def GetCapacity(self, flag=None):
                if flag is None:
                    return types.SimpleNamespace(capacity=150.0, used=10.0)
                return types.SimpleNamespace(capacity=150.0, used=10.0)

        fake_ic = types.SimpleNamespace(
            inventories={(ship_id, None): _HookCont({5}, [h_cargo])},
            GetInventoryFromId=get_inv_mock,
        )
        fake_slims = {ship_id: types.SimpleNamespace(itemID=ship_id, typeID=587, groupID=25, categoryID=6)}
        fake_balls = {ship_id: types.SimpleNamespace(id=ship_id, mode=0, radius=20.0, x=0.0, y=0.0, z=0.0)}
        for idx in range(520):
            bid = 10000 + idx
            fake_slims[bid] = types.SimpleNamespace(itemID=bid, typeID=587, groupID=25, categoryID=6, ownerID=9999)
            fake_balls[bid] = types.SimpleNamespace(id=bid, mode=0, radius=20.0, x=1000.0 + idx, y=0.0, z=0.0)
        fake_michelle = types.SimpleNamespace(
            GetBallpark=lambda: types.SimpleNamespace(balls=fake_balls, slimItems=fake_slims, ego=ship_id, GetBall=lambda k: fake_balls.get(k))
        )
        fake_fx = types.SimpleNamespace(GetAllBallActivationNames=lambda _sid: [])
        fake_blue = types.SimpleNamespace(os=types.SimpleNamespace(GetSimTime=lambda: 100000000))
        fake_bms = [types.SimpleNamespace(bookmarkID=i, memo="BM %d" % i, itemID=30000142) for i in range(210)]
        fake_bm_svc = types.SimpleNamespace(GetBookmarks=lambda: {b.bookmarkID: b for b in fake_bms})
        fake_dloc = types.SimpleNamespace(
            GetAccurateAttributeValue=lambda iid, aid: (
                _HookStateMgr.invItems[iid]._attr_map.get(aid) if iid in _HookStateMgr.invItems else None
            )
        )
        fake_sm = types.SimpleNamespace(
            services={
                "godma": types.SimpleNamespace(stateManager=_HookStateMgr()),
                "clientDogmaIM": types.SimpleNamespace(GetDogmaLocation=lambda: fake_dloc),
                "invCache": fake_ic,
                "michelle": fake_michelle,
                "fxSequencer": fake_fx,
                "bookmarkSvc": fake_bm_svc,
            },
            GetService=lambda name: fake_sm.services.get(name),
        )
        sess = types.SimpleNamespace(userid=1, charid=char_id, shipid=ship_id, stationid=None, structureid=None, solarsystemid=30000142, mutating=False)
        with mock.patch.dict(builtins.__dict__, {"session": sess, "sm": fake_sm}, clear=False), \
             mock.patch.dict(sys.modules, {"blue": fake_blue, "uthread": None}, clear=False), \
             mock.patch.object(hook, "__builtin__", types.SimpleNamespace(session=sess, sm=fake_sm)), \
             mock.patch.object(hook, "_get_uicore", return_value=None):
            snap = hook._get_state_snapshot(fake_sm)
        get_inv_mock.assert_not_called()
        self.assertEqual(snap["ship_state"]["upgrade_load"], 225.0)
        mod5501 = {m["item_id"]: m for m in snap["ship_state"]["modules"]}[5501]
        self.assertEqual(mod5501["required_skills"], {"3395": 2, "3396": 4})
        self.assertEqual(snap["inventory_state"]["item_metadata_by_id"]["701"]["charge_size"], 2)
        self.assertIs(snap["inventory_state"]["item_metadata_truncated"], False)
        self.assertIs(snap["timers_state"]["lance_firing_lock_active"], False)
        self.assertIs(snap["space"]["ballpark_ready"], True)
        self.assertIs(snap["space"]["ballpark_ids_truncated"], True)
        self.assertIs(snap["space"]["nearby_balls_truncated"], True)
        self.assertEqual(len(snap["space"]["ballpark_item_ids"]), 500)
        self.assertIs(snap["bookmarks_state"]["truncated"], True)
        self.assertEqual(len(snap["bookmarks_state"]["items"]), 200)

    def test_track3c_r2_review_regressions_bf_t3c_r2_01_to_05_and_p2(self):
        # BF-T3C-R2-01: Criminal DockingRequestDenied fails closed when security_status or ship_group_id is absent,
        # and accepts space["security_status"] >= 0.45 when ball omits it.
        dock_err = {"service": "station", "method": "Dock", "args": "(60003760,)", "error": "UserError('DockingRequestDenied', {})"}
        for bad_ui in (
            {
                "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                "space": {"in_space": True, "nearby_balls": [{"item_id": 60003760, "category_id": 3, "group_id": 15, "distance_m": 1000.0}]},
                "ship_state": {"ship_group_id": 25},
                "timers_state": {"criminal_timer_active": True},
            },
            {
                "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                "space": {"in_space": True, "security_status": 0.9, "nearby_balls": [{"item_id": 60003760, "category_id": 3, "group_id": 15, "distance_m": 1000.0}]},
                "ship_state": {},
                "timers_state": {"criminal_timer_active": True},
            },
            {
                "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                "space": {"in_space": True, "security_status": 0.4, "nearby_balls": [{"item_id": 60003760, "category_id": 3, "group_id": 15, "distance_m": 1000.0}]},
                "ship_state": {"ship_group_id": 25},
                "timers_state": {"criminal_timer_active": True},
            },
        ):
            self.assertFalse(self.oracle.is_expected_user_error(dock_err, "", ui_state=bad_ui))
        self.assertTrue(
            self.oracle.is_expected_user_error(
                dock_err,
                "",
                ui_state={
                    "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                    "space": {"in_space": True, "security_status": 0.9, "nearby_balls": [{"item_id": 60003760, "category_id": 3, "group_id": 15, "distance_m": 1000.0}]},
                    "ship_state": {"ship_group_id": 25},
                    "timers_state": {"criminal_timer_active": True},
                },
            )
        )

        # BF-T3C-R2-02: Atomic hangar merge in _merge_ui_state_snapshots + own_locs char_id + docked AccessDenied / incomplete station fail closed
        merged_atomic = playtester._merge_ui_state_snapshots(
            {
                "inventory_state": {
                    "cargo_item_count": 1,
                    "item_metadata_by_id": {"701": {"type_id": 218}},
                    "item_metadata_truncated": False,
                },
            },
            {
                "inventory_state": {
                    "hangar_containers_seen": ["StationHangar"],
                    "station_inventory_complete": True,
                    "item_metadata_by_id": {"88002": {"type_id": 23}},
                    "item_metadata_truncated": False,
                },
            },
        )
        self.assertIn("701", merged_atomic["inventory_state"]["item_metadata_by_id"])
        self.assertIn("88002", merged_atomic["inventory_state"]["item_metadata_by_id"])
        # Container present in fallback hangar metadata must NOT be falsely exempted after merge
        self.assertFalse(
            self.oracle.is_expected_user_error(
                "UserError('InventoryNotAccessible', {'itemID': 88002})",
                "",
                ui_state={"session": {"charid": 42, "stationid": 60003760}, **merged_atomic},
            )
        )
        # Truncated fallback forces truncated=True and station_inventory_complete=False after merge
        merged_trunc = playtester._merge_ui_state_snapshots(
            {
                "inventory_state": {
                    "cargo_item_count": 1,
                    "item_metadata_by_id": {"701": {"type_id": 218}},
                    "item_metadata_truncated": False,
                },
            },
            {
                "inventory_state": {
                    "hangar_containers_seen": ["StationHangar"],
                    "station_inventory_complete": True,
                    "item_metadata_by_id": {"555": {"type_id": 34}},
                    "item_metadata_truncated": True,
                },
            },
        )
        self.assertIs(merged_trunc["inventory_state"]["item_metadata_truncated"], True)
        self.assertIs(merged_trunc["inventory_state"]["station_inventory_complete"], False)
        # Fallback hangar_containers_seen WITHOUT item_metadata_by_id or truncation fails closed cleanly
        merged_no_fmeta = playtester._merge_ui_state_snapshots(
            {
                "inventory_state": {
                    "cargo_item_count": 1,
                    "item_metadata_by_id": {"701": {"type_id": 218}},
                    "item_metadata_truncated": False,
                },
            },
            {"inventory_state": {"hangar_containers_seen": ["StationHangar"]}},
        )
        self.assertIsNone(merged_no_fmeta["inventory_state"].get("hangar_containers_seen"))

        complete_docked_inv = {
            "session": {"charid": 42, "stationid": 60003760},
            "inventory_state": {
                "hangar_containers_seen": ["StationHangar"],
                "station_inventory_complete": True,
                "item_metadata_truncated": False,
                "item_metadata_by_id": {"555": {"type_id": 34}},
            },
        }
        # char_id in own_locs fails closed; AccessDenied while docked fails closed unless explicitly inaccessible; missing station_inventory_complete fails closed
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "invbroker", "method": "GetInventoryFromId", "args": "(42,)", "error": "UserError('InventoryNotAccessible', {})"},
                "",
                ui_state=complete_docked_inv,
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "invbroker", "method": "GetInventoryFromId", "args": "(88002,)", "error": "UserError('AccessDenied', {})"},
                "",
                ui_state=complete_docked_inv,
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "invbroker", "method": "GetInventoryFromId", "args": "(88002,)", "error": "UserError('InventoryNotAccessible', {})"},
                "",
                ui_state={
                    "session": {"charid": 42, "stationid": 60003760},
                    "inventory_state": {
                        "hangar_containers_seen": ["StationHangar"],
                        "station_inventory_complete": False,
                        "item_metadata_truncated": False,
                        "item_metadata_by_id": {"555": {"type_id": 34}},
                    },
                },
            )
        )

        # BF-T3C-R2-03: FittingValidationFailed requires explicit slot-exhaustion cue AND complete core racks (hi/med/low)
        full_racks_ui = {
            "ship_state": {
                "hi_slots": 2,
                "med_slots": 1,
                "low_slots": 1,
                "rig_slots": 1,
                "modules": [
                    {"item_id": 1, "flag_id": 27},
                    {"item_id": 2, "flag_id": 28},
                    {"item_id": 3, "flag_id": 19},
                    {"item_id": 4, "flag_id": 11},
                    {"item_id": 5, "flag_id": 92},
                ],
            },
        }
        self.assertTrue(
            self.oracle.is_expected_user_error(
                "UserError('CustomInfo', {'info': 'FittingValidationFailed: No free fitting slot available'})",
                "",
                ui_state=full_racks_ui,
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                "UserError('CustomInfo', {'info': 'FittingValidationFailed: Internal error'})",
                "",
                ui_state=full_racks_ui,
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                "UserError('CustomInfo', {'info': 'FittingValidationFailed: No slots'})",
                "",
                ui_state={"ship_state": {"hi_slots": 2, "modules": [{"item_id": 1, "flag_id": 27}, {"item_id": 2, "flag_id": 28}]}},
            )
        )

        # BF-T3C-R2-04: WarpDestinationGone fails closed for off-grid / non-local warp RPCs & subkinds
        absent_grid_ui = {
            "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
            "space": {"in_space": True, "ballpark_ready": True, "nearby_balls": []},
            "bookmarks_state": {"count": 0, "names": [], "items": [], "truncated": False},
        }
        for offgrid_rpc in (
            {"service": "michelle", "method": "WarpToMember", "args": "(90000099, 0.0)", "error": "UserError('WarpDestinationGone', {})"},
            {"service": "michelle", "method": "WarpToAgentInSpace", "args": "(3008416, 0.0)", "error": "UserError('WarpDestinationGone', {})"},
            {"service": "michelle", "method": "WarpToLocation", "args": "(50001, 0.0)", "error": "UserError('WarpDestinationGone', {})"},
            {"service": "michelle", "method": "CmdWarpToStuff", "args": "('fleet', 90000099, 0.0)", "error": "UserError('WarpDestinationGone', {})"},
            {"service": "michelle", "method": "CmdWarpToStuff", "args": "('anomaly', 50002, 0.0)", "error": "UserError('WarpDestinationGone', {})"},
            {"service": "michelle", "method": "CmdWarpToStuff", "args": "('mission', 50003, 0.0)", "error": "UserError('WarpDestinationGone', {})"},
        ):
            self.assertFalse(self.oracle.is_expected_user_error(offgrid_rpc, "", ui_state=absent_grid_ui))
        self.assertTrue(
            self.oracle.is_expected_user_error(
                {"service": "michelle", "method": "CmdWarpToStuff", "args": "('bookmark', 77701, 0.0)", "error": "UserError('WarpDestinationGone', {})"},
                "",
                ui_state=absent_grid_ui,
            )
        )
        self.assertTrue(
            playtester.PlaytesterBugOracle.is_ignorable_client_traceback(
                "NotifyOnWarpCancelled",
                "  File \"eve/client/script/ui/services/menuSvc.py\", line 1120, in WarpToItem\nUserError: User error, msg=WarpDestinationGone, dict={'targetID': 44001}\n",
                ui_state=absent_grid_ui,
                action={"type": "warp_to", "target_id": 44001},
            )
        )
        self.assertFalse(
            playtester.PlaytesterBugOracle.is_ignorable_client_traceback(
                "NotifyOnWarpCancelled",
                "  File \"eve/client/script/ui/services/menuSvc.py\", line 1120, in WarpToItem\nUserError: User error, msg=WarpDestinationGone, dict={'targetID': 44001}\n",
                ui_state=absent_grid_ui,
            )
        )
        for offgrid_fn in ("WarpToMember", "WarpToLocation"):
            self.assertFalse(
                playtester.PlaytesterBugOracle.is_ignorable_client_traceback(
                    "NotifyOnWarpCancelled",
                    f"  File \"eve/client/script/ui/services/menuSvc.py\", line 1120, in {offgrid_fn}\nUserError: User error, msg=WarpDestinationGone, dict={{'targetID': 44001}}\n",
                    ui_state=absent_grid_ui,
                )
            )

        # BF-T3C-R2-05: Skill queue truncation (>50 items) fails closed on append/tail/scan; SaveSkillQueue doesn't misattribute error reqs to idx 0
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "skillqueue", "method": "AddToEndOfSkillQueue", "args": "(3301, 1)", "error": "UserError('QueueCannotPlaceSkillBeforeRequirements', {})"},
                "",
                ui_state={
                    "skills_state": {
                        "trained_skill_levels": {"3300": 2},
                        "queue_len": 55,
                        "queue_items": [{"type_id": 3400, "level": 1}],
                        "skill_required_skills": {"3301": {"3300": 3}},
                    },
                },
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {
                    "service": "skillqueue",
                    "method": "SaveSkillQueue",
                    "args": "([(3300, 3), (3301, 1)],)",
                    "error": "UserError('QueueCannotPlaceSkillBeforeRequirements', {'requiredSkills': {'3300': 3}})",
                },
                "",
                ui_state={
                    "skills_state": {
                        "trained_skill_levels": {"3300": 2},
                        "queue_items": [],
                        "skill_required_skills": {},
                    },
                },
            )
        )

        # R2 P2 regressions: CannotPlaceActiveShip explicit item_id vs dvals.shipid; HeavyStasisGrappler 1672 & lance targetable on subcap;
        # Titan Doomsday 588 rejects subcap; TargetingFailed self-target & bool False==0 guards; skill level 1..5 clamp
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {
                    "service": "invbroker",
                    "method": "Add",
                    "args": "(9999, 60003760, 4)",
                    "error": "UserError('CannotPlaceActiveShipInAnotherHangar', {'shipID': 1001})",
                },
                "",
                ui_state={"session": {"charid": 42, "shipid": 1001, "stationid": 60003760}},
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"error": "UserError('InvalidTargetForModule', {})"},
                "",
                ui_state={
                    "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                    "space": {"in_space": True, "ballpark_ready": True, "nearby_balls": [{"item_id": 7701, "category_id": 6, "group_id": 25, "distance_m": 5000.0}]},
                    "ship_state": {"modules": [{"item_id": 501, "group_id": 1672, "name": "Heavy Stasis Grappler II"}]},
                },
                action={"type": "activate_module", "target": "ModuleButton_501", "target_id": 7701},
            )
        )
        self.assertTrue(
            self.oracle.is_expected_user_error(
                {"error": "UserError('InvalidTargetForModule', {})"},
                "",
                ui_state={
                    "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                    "space": {"in_space": True, "ballpark_ready": True, "nearby_balls": [{"item_id": 7701, "category_id": 6, "group_id": 25, "distance_m": 5000.0}]},
                    "ship_state": {"modules": [{"item_id": 501, "group_id": 588, "name": "Aurora Ominae"}]},
                },
                action={"type": "activate_module", "target": "ModuleButton_501", "target_id": 7701},
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "target", "method": "AddTarget", "args": "(1001,)", "error": "UserError('TargetingFailed', {})"},
                "",
                ui_state={
                    "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                    "space": {"in_space": True, "ballpark_ready": True, "nearby_balls": []},
                    "locked_targets": [],
                },
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "target", "method": "AddTarget", "args": "(99002,)", "error": "UserError('TargetingFailed', {})"},
                "",
                ui_state={
                    "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                    "space": {"in_space": True, "ballpark_ready": True, "nearby_balls": [{"item_id": 99002, "distance_m": 5000.0}]},
                    "ship_state": {"max_locked_targets": False},
                    "locked_targets": [],
                },
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                "UserError('SkillPrerequisiteNotMet', {'skill': 3300, 'level': 9})",
                "",
                ui_state={"skills_state": {"trained_skill_levels": {"3300": 5}, "total_trained_skills": 1}},
            )
        )

        # Hook R2 regressions: outgoing ECM FX not is_ecm_jammed, static security_status emitted,
        # bay dedup in _collect_cached_bay_capacity, deliveries + nested container -> station_inventory_complete
        hook = _load_py2_harness_module("evomu_playtester_hook.py", stub_helpers=True)
        get_inv_mock = mock.Mock(side_effect=AssertionError("GetInventoryFromId must never be called"))
        ship_id = 2002
        char_id = 42
        drone_item = types.SimpleNamespace(itemID=702, typeID=2454, locationID=ship_id, flagID=87, categoryID=18, groupID=100, quantity=2, volume=5.0)
        sub_item = types.SimpleNamespace(itemID=802, typeID=34, locationID=801, flagID=4, categoryID=4, groupID=18, quantity=10)
        cont_item = types.SimpleNamespace(itemID=801, typeID=17366, locationID=60003760, flagID=4, categoryID=2, groupID=448, quantity=-1, singleton=1)

        class _R2Cont(object):
            def __init__(self, listed, items):
                self.listed = listed
                self.cachedItems = {i.itemID: i for i in items}

        fake_ic_space = types.SimpleNamespace(
            inventories={(ship_id, 87): _R2Cont({87}, [drone_item]), (ship_id, None): _R2Cont({87}, [drone_item])},
            GetInventoryFromId=get_inv_mock,
        )
        fake_cfg = types.SimpleNamespace(mapSystemCache={30000142: types.SimpleNamespace(securityStatus=0.9459)})
        fake_fx = types.SimpleNamespace(GetAllBallActivationNames=lambda _sid: ["effects.ECM"])
        fake_slims = {ship_id: types.SimpleNamespace(itemID=ship_id, typeID=587, groupID=25, categoryID=6)}
        fake_balls = {ship_id: types.SimpleNamespace(id=ship_id, mode=0, radius=20.0, x=0.0, y=0.0, z=0.0)}
        fake_michelle = types.SimpleNamespace(
            GetBallpark=lambda: types.SimpleNamespace(balls=fake_balls, slimItems=fake_slims, ego=ship_id, GetBall=lambda k: fake_balls.get(k))
        )
        fake_sm = types.SimpleNamespace(
            services={
                "godma": types.SimpleNamespace(stateManager=types.SimpleNamespace(invItems={})),
                "invCache": fake_ic_space,
                "michelle": fake_michelle,
                "fxSequencer": fake_fx,
            },
            GetService=lambda name: fake_sm.services.get(name),
        )
        sess_sp = types.SimpleNamespace(userid=1, charid=char_id, corpid=1000125, shipid=ship_id, stationid=None, structureid=None, solarsystemid=30000142, mutating=False)
        with mock.patch.dict(builtins.__dict__, {"session": sess_sp, "sm": fake_sm, "cfg": fake_cfg}, clear=False), \
             mock.patch.dict(sys.modules, {"blue": types.SimpleNamespace(os=types.SimpleNamespace(GetSimTime=lambda: 1000)), "uthread": None}, clear=False), \
             mock.patch.object(hook, "__builtin__", types.SimpleNamespace(session=sess_sp, sm=fake_sm, cfg=fake_cfg)), \
             mock.patch.object(hook, "_get_uicore", return_value=None):
            snap_sp = hook._get_state_snapshot(fake_sm)
        self.assertEqual(snap_sp["space"]["security_status"], 0.9459)
        self.assertNotIn("is_ecm_jammed", snap_sp["space"]["ego"])

        fake_ic_dock = types.SimpleNamespace(
            inventories={
                (60003760, 4): _R2Cont({4}, [cont_item]),
                (60003760, 62): _R2Cont({62}, []),
                (10004, 4): _R2Cont({4}, []),
                (ship_id, None): _R2Cont({None}, []),
                (801, None): _R2Cont({None}, [sub_item]),
            },
            GetInventoryFromId=get_inv_mock,
        )
        fake_sm_dock = types.SimpleNamespace(
            services={"invCache": fake_ic_dock},
            GetService=lambda name: fake_sm_dock.services.get(name),
        )
        sess_dk = types.SimpleNamespace(userid=1, charid=char_id, corpid=1000125, shipid=ship_id, stationid=60003760, structureid=None, solarsystemid=None, mutating=False)
        with mock.patch.dict(builtins.__dict__, {"session": sess_dk, "sm": fake_sm_dock, "cfg": fake_cfg}, clear=False), \
             mock.patch.dict(sys.modules, {"blue": None, "uthread": None}, clear=False), \
             mock.patch.object(hook, "__builtin__", types.SimpleNamespace(session=sess_dk, sm=fake_sm_dock, cfg=fake_cfg)), \
             mock.patch.object(hook, "_get_uicore", return_value=None):
            snap_dk = hook._get_state_snapshot(fake_sm_dock)
        self.assertIn("802", snap_dk["inventory_state"]["item_metadata_by_id"])
        self.assertIs(snap_dk["inventory_state"]["station_inventory_complete"], True)
        get_inv_mock.assert_not_called()

    def test_track3c_r3_review_regressions_bf_t3c_r3_01_to_07_and_p2(self):
        # BF-T3C-R3-01: Skill requirements come strictly from local telemetry, never uncorroborated server dvals/error text
        self.assertFalse(
            self.oracle.is_expected_user_error(
                "UserError('SkillPrerequisiteNotMet', {'skill': 99999, 'level': 5})",
                "",
                ui_state={"skills_state": {"trained_skill_levels": {"3300": 5}}},
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                "UserError('SkillPrerequisiteNotMet', {'requiredSkills': {'99999': 5}})",
                "",
                ui_state={
                    "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                    "ship_state": {"modules": [{"item_id": 501, "type_id": 3100, "name": "Blaster II"}]},
                    "inventory_state": {"item_metadata_by_id": {"501": {"type_id": 3100, "required_skills": {"3300": 1}}}},
                    "skills_state": {"trained_skill_levels": {"3300": 5}},
                },
                action={"type": "activate_module", "target": "ModuleButton_501"},
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                "UserError('FittingHasSkillPrerequisites', {'moduleName': 'Light Neutron Blaster II', 'skill': 99999, 'level': 5})",
                "",
                ui_state={
                    "ship_state": {
                        "modules": [{"item_id": 501, "type_id": 3100, "name": "Light Neutron Blaster II", "required_skills": {"3300": 1}}],
                    },
                    "skills_state": {"trained_skill_levels": {"3300": 5}},
                },
                action={"type": "activate_module", "target": "ModuleButton_501"},
            )
        )
        self.assertTrue(
            self.oracle.is_expected_user_error(
                "UserError('FittingHasSkillPrerequisites', {'moduleName': 'Light Neutron Blaster II'})",
                "",
                ui_state={
                    "ship_state": {"modules": [{"item_id": 501, "type_id": 3100, "name": "Light Neutron Blaster II"}]},
                    "skills_state": {
                        "trained_skill_levels": {"3300": 3},
                        "item_required_skills": {"3100": {"3300": 5}},
                    },
                },
                action={"type": "activate_module", "target": "ModuleButton_501"},
            )
        )
        self.assertTrue(
            self.oracle.is_expected_user_error(
                "UserError('CustomInfo', {'info': 'FittingValidationFailed: Missing required skill'})",
                "",
                ui_state={
                    "ship_state": {
                        "hi_slots": 2,
                        "med_slots": 1,
                        "low_slots": 1,
                        "modules": [{"item_id": 501, "type_id": 3100, "name": "Light Neutron Blaster II"}],
                    },
                    "skills_state": {
                        "trained_skill_levels": {"3300": 3},
                        "item_required_skills": {"3100": {"3300": 5}},
                    },
                },
                action={"type": "activate_module", "target": "ModuleButton_501"},
            )
        )

        # BF-T3C-R3-02: TargetingFailed rejects ego.is_tethered, rejects ECM target == jammer ID or missing ecm_jammer_ids
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "target", "method": "AddTarget", "args": "(99002,)", "error": "UserError('TargetingFailed', {})"},
                "",
                ui_state={
                    "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                    "space": {
                        "in_space": True,
                        "ballpark_ready": True,
                        "ego": {"is_tethered": True},
                        "nearby_balls": [{"item_id": 99002, "distance_m": 5000.0}],
                    },
                    "ship_state": {"max_locked_targets": 5},
                    "locked_targets": [],
                },
            )
        )
        self.assertTrue(
            self.oracle.is_expected_user_error(
                {"service": "target", "method": "AddTarget", "args": "(99002,)", "error": "UserError('TargetingFailed', {})"},
                "",
                ui_state={
                    "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                    "space": {
                        "in_space": True,
                        "ballpark_ready": True,
                        "ego": {},
                        "nearby_balls": [{"item_id": 99002, "distance_m": 5000.0, "is_tethered": True}],
                    },
                    "ship_state": {"max_locked_targets": 5},
                    "locked_targets": [],
                },
            )
        )
        for bad_ecm_ui in (
            {"is_ecm_jammed": True, "ecm_jammer_ids": [99002]},
            {"is_ecm_jammed": True},
        ):
            self.assertFalse(
                self.oracle.is_expected_user_error(
                    {"service": "target", "method": "AddTarget", "args": "(99002,)", "error": "UserError('TargetingFailed', {})"},
                    "",
                    ui_state={
                        "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                        "space": {
                            "in_space": True,
                            "ballpark_ready": True,
                            "ego": bad_ecm_ui,
                            "nearby_balls": [{"item_id": 99002, "distance_m": 5000.0}],
                        },
                        "ship_state": {"max_locked_targets": 5},
                        "locked_targets": [],
                    },
                )
            )
        self.assertTrue(
            self.oracle.is_expected_user_error(
                {"service": "target", "method": "AddTarget", "args": "(99003,)", "error": "UserError('TargetingFailed', {})"},
                "",
                ui_state={
                    "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                    "space": {
                        "in_space": True,
                        "ballpark_ready": True,
                        "ego": {"is_ecm_jammed": True, "ecm_jammer_ids": [99002]},
                        "nearby_balls": [{"item_id": 99003, "distance_m": 5000.0}],
                    },
                    "ship_state": {"max_locked_targets": 5},
                    "locked_targets": [],
                },
            )
        )

        # BF-T3C-R3-03: InvalidTargetForModule rejects group 588 vs Upwell structures (cat 65), Lances/AoE, and unnamed group 588
        for mod_dict, tgt_ball in (
            ({"item_id": 501, "group_id": 588, "type_id": 24550, "name": "Aurora Ominae"}, {"item_id": 7701, "category_id": 65, "group_id": 1657, "distance_m": 5000.0}),
            ({"item_id": 501, "group_id": 588, "type_id": 77398, "name": "Valkyrie Disruptive Lance"}, {"item_id": 7701, "category_id": 6, "group_id": 25, "distance_m": 5000.0}),
            ({"item_id": 501, "group_id": 588, "name": "Bosonic Field Generator"}, {"item_id": 7701, "category_id": 6, "group_id": 25, "distance_m": 5000.0}),
            ({"item_id": 501, "group_id": 588, "name": ""}, {"item_id": 7701, "category_id": 6, "group_id": 25, "distance_m": 5000.0}),
        ):
            self.assertFalse(
                self.oracle.is_expected_user_error(
                    {"error": "UserError('InvalidTargetForModule', {})"},
                    "",
                    ui_state={
                        "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                        "space": {"in_space": True, "ballpark_ready": True, "nearby_balls": [tgt_ball]},
                        "ship_state": {"modules": [mod_dict]},
                    },
                    action={"type": "activate_module", "target": "ModuleButton_501", "target_id": 7701},
                )
            )
        self.assertTrue(
            self.oracle.is_expected_user_error(
                {"error": "UserError('InvalidTargetForModule', {})"},
                "",
                ui_state={
                    "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                    "space": {"in_space": True, "ballpark_ready": True, "nearby_balls": [{"item_id": 7701, "category_id": 6, "group_id": 25, "distance_m": 5000.0}]},
                    "ship_state": {"modules": [{"item_id": 501, "group_id": 588, "type_id": 24550, "name": "Aurora Ominae"}]},
                },
                action={"type": "activate_module", "target": "ModuleButton_501", "target_id": 7701},
            )
        )

        # BF-T3C-R3-04: InventoryNotAccessible space metadata/completeness & foreign non-anchored containers
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "invbroker", "method": "GetInventoryFromId", "args": "(77001,)", "error": "UserError('InventoryNotAccessible', {})"},
                "",
                ui_state={
                    "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                    "space": {"in_space": True, "ballpark_ready": True, "nearby_balls": []},
                    "inventory_state": {
                        "active_ship_inventory_complete": True,
                        "item_metadata_truncated": False,
                        "item_metadata_by_id": {"77001": {"type_id": 34}},
                    },
                },
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "invbroker", "method": "GetInventoryFromId", "args": "(77001,)", "error": "UserError('InventoryNotAccessible', {})"},
                "",
                ui_state={
                    "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                    "space": {"in_space": True, "ballpark_ready": True, "nearby_balls": []},
                    "inventory_state": {
                        "active_ship_inventory_complete": False,
                        "item_metadata_truncated": False,
                        "item_metadata_by_id": {},
                    },
                },
            )
        )
        self.assertTrue(
            self.oracle.is_expected_user_error(
                {"service": "invbroker", "method": "GetInventoryFromId", "args": "(77001,)", "error": "UserError('InventoryNotAccessible', {})"},
                "",
                ui_state={
                    "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                    "space": {"in_space": True, "ballpark_ready": True, "nearby_balls": []},
                    "inventory_state": {
                        "active_ship_inventory_complete": True,
                        "item_metadata_truncated": False,
                        "item_metadata_by_id": {},
                    },
                },
            )
        )
        for foreign_ball, expected in (
            ({"item_id": 88010, "category_id": 2, "group_id": 186, "owner_id": 999}, False),
            ({"item_id": 88010, "category_id": 2, "group_id": 12, "owner_id": 999}, False),
            ({"item_id": 88010, "category_id": 6, "group_id": 25, "owner_id": 999}, False),
            ({"item_id": 88010, "category_id": 2, "group_id": 340, "owner_id": 999}, False),
            ({"item_id": 88010, "category_id": 2, "group_id": 340, "owner_id": 999, "password_locked": True}, True),
        ):
            self.assertIs(
                self.oracle.is_expected_user_error(
                    {"service": "invbroker", "method": "GetInventoryFromId", "args": "(88010,)", "error": "UserError('InventoryNotAccessible', {})"},
                    "",
                    ui_state={
                        "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                        "space": {"in_space": True, "nearby_balls": [foreign_ball]},
                        "inventory_state": {"active_ship_inventory_complete": False, "item_metadata_by_id": {}},
                    },
                ),
                expected,
            )

        # BF-T3C-R3-05: DockingRequestDenied rejects reinforced Upwell structure (cat 65, reinforced=True)
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "structureDocking", "method": "Dock", "args": "(1000001, 1001)", "error": "UserError('DockingRequestDenied', {})"},
                "",
                ui_state={
                    "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                    "space": {
                        "in_space": True,
                        "security_status": 0.9,
                        "nearby_balls": [{"item_id": 1000001, "category_id": 65, "group_id": 1657, "reinforced": True, "distance_m": 1000.0}],
                    },
                    "ship_state": {"ship_group_id": 25},
                    "timers_state": {},
                },
            )
        )

        # BF-T3C-R3-06: IncompatibleAmmo fails closed when takes_charge is None (unknown)
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "dogmaIM", "method": "LoadAmmo", "args": "(1001, [501], 24519)", "error": "UserError('IncompatibleAmmo', {})"},
                "",
                ui_state={
                    "ship_state": {"modules": [{"item_id": 501, "takes_charge": None}]},
                    "inventory_state": {"item_metadata_by_id": {"901": {"type_id": 24519, "group_id": 85, "charge_size": 1}}},
                },
            )
        )

        # BF-T3C-R3-07: FittingValidationFailed isolates reason_low, requires specific rejection phrase & matched_mod upgrade_cost
        fit_racks = [
            {"item_id": 1, "flag_id": 27},
            {"item_id": 2, "flag_id": 28},
            {"item_id": 3, "flag_id": 19},
            {"item_id": 4, "flag_id": 11},
            {"item_id": 5, "flag_id": 92},
        ]
        self.assertFalse(
            self.oracle.is_expected_user_error(
                "UserError('FittingValidationFailed', {'moduleName': 'Mining Laser Upgrade I', 'reason': 'Internal error'})",
                "",
                ui_state={
                    "ship_state": {
                        "hi_slots": 2,
                        "med_slots": 1,
                        "low_slots": 2,
                        "rig_slots": 1,
                        "upgrade_capacity": 400.0,
                        "upgrade_load": 400.0,
                        "modules": fit_racks + [{"item_id": 501, "name": "Mining Laser Upgrade I", "upgrade_cost": 50.0}],
                    },
                },
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                "UserError('FittingValidationFailed', {'moduleName': 'Mining Laser Upgrade I'})",
                "",
                ui_state={
                    "ship_state": {
                        "hi_slots": 2,
                        "med_slots": 1,
                        "low_slots": 2,
                        "rig_slots": 1,
                        "upgrade_capacity": 400.0,
                        "upgrade_load": 400.0,
                        "modules": fit_racks + [{"item_id": 501, "name": "Mining Laser Upgrade I", "upgrade_cost": 50.0}],
                    },
                },
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                "UserError('FittingValidationFailed', {'moduleName': 'CPU Co-Processor I', 'reason': 'MaxTypeFittedExceeded'})",
                "",
                ui_state={
                    "ship_state": {
                        "hi_slots": 2,
                        "med_slots": 1,
                        "low_slots": 2,
                        "rig_slots": 1,
                        "cpu_output": 100.0,
                        "cpu_load": 100.0,
                        "modules": fit_racks + [{"item_id": 501, "name": "CPU Co-Processor I"}],
                    },
                },
            )
        )
        self.assertTrue(
            self.oracle.is_expected_user_error(
                "UserError('FittingValidationFailed', {'moduleName': 'Mining Laser Upgrade I', 'reason': 'Insufficient calibration'})",
                "",
                ui_state={
                    "ship_state": {
                        "hi_slots": 2,
                        "med_slots": 1,
                        "low_slots": 2,
                        "rig_slots": 1,
                        "upgrade_capacity": 400.0,
                        "upgrade_load": 400.0,
                        "modules": fit_racks + [{"item_id": 501, "name": "Mining Laser Upgrade I", "upgrade_cost": 50.0}],
                    },
                },
            )
        )
        self.assertTrue(
            self.oracle.is_expected_user_error(
                "UserError('CustomInfo', {'info': 'FittingValidationFailed: Insufficient CPU'})",
                "",
                ui_state={
                    "ship_state": {
                        "hi_slots": 2,
                        "med_slots": 1,
                        "low_slots": 2,
                        "rig_slots": 1,
                        "cpu_output": 100.0,
                        "cpu_load": 100.0,
                        "modules": fit_racks,
                    },
                },
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                "UserError('CustomInfo', {'info': 'FittingValidationFailed: Internal error'})",
                "",
                ui_state={
                    "ship_state": {
                        "hi_slots": 2,
                        "med_slots": 1,
                        "low_slots": 2,
                        "rig_slots": 1,
                        "cpu_output": 100.0,
                        "cpu_load": 100.0,
                        "modules": fit_racks,
                    },
                },
            )
        )

        # R3 P2 regressions: P2-1 LanceFiringLockActive ignores doomsday; P2-2 NotEnoughCargoSpace rejects inflated dvals;
        # P2-3 WarpDestinationGone rejects signature/WH ID range; P2-4 NoDroneManagementAbilitiesLeft DCU fails closed without max_active_drones
        self.assertFalse(
            self.oracle.is_expected_user_error(
                "UserError('LanceFiringLockActive', {})",
                "",
                ui_state={
                    "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                    "space": {"in_space": True},
                    "ship_state": {"modules": [{"item_id": 501, "name": "Doomsday Weapon", "is_active": True}]},
                },
            )
        )
        self.assertTrue(
            self.oracle.is_expected_user_error(
                "UserError('LanceFiringLockActive', {})",
                "",
                ui_state={
                    "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                    "space": {"in_space": True},
                    "ship_state": {"modules": [{"item_id": 501, "name": "Valkyrie Disruptive Lance I", "is_active": True}]},
                },
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "invbroker", "method": "Add", "args": "(901, 1001, 5)", "error": "UserError('NotEnoughCargoSpace', {'volume': 9999.0})"},
                "",
                ui_state={
                    "inventory_state": {
                        "cargo_capacity_m3": 100.0,
                        "cargo_used_m3": 50.0,
                        "item_metadata_by_id": {"901": {"type_id": 34, "unit_volume_m3": 10.0, "quantity": 1}},
                    },
                },
            )
        )
        self.assertTrue(
            self.oracle.is_expected_user_error(
                {"service": "invbroker", "method": "Add", "args": "(901, 1001, 5)", "error": "UserError('NotEnoughCargoSpace', {'volume': 10.0})"},
                "",
                ui_state={
                    "inventory_state": {
                        "cargo_capacity_m3": 100.0,
                        "cargo_used_m3": 95.0,
                        "item_metadata_by_id": {"901": {"type_id": 34, "unit_volume_m3": 10.0, "quantity": 1}},
                    },
                },
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "michelle", "method": "CmdWarpToStuff", "args": "('bookmark', 760000001, 0.0)", "error": "UserError('WarpDestinationGone', {})"},
                "",
                ui_state={
                    "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                    "space": {"in_space": True, "ballpark_ready": True, "nearby_balls": []},
                    "bookmarks_state": {"count": 0, "names": [], "items": [], "truncated": False},
                },
            )
        )
        # BF-T3C-R4-06: Genuine DCU check exercises space.in_space + active_drones_count + DroneSkill(3436)
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "michelle", "method": "CmdLaunchDrones", "args": "([701],)", "error": "UserError('NoDroneManagementAbilitiesLeft', {})"},
                "",
                ui_state={
                    "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                    "space": {"in_space": True, "active_drones_count": 5},
                    "ship_state": {"modules": [{"item_id": 501, "group_id": 407, "name": "Drone Control Unit I"}]},
                    "skills_state": {"trained_skill_levels": {"3436": 5}},
                },
            )
        )
        self.assertTrue(
            self.oracle.is_expected_user_error(
                {"service": "michelle", "method": "CmdLaunchDrones", "args": "([701],)", "error": "UserError('NoDroneManagementAbilitiesLeft', {})"},
                "",
                ui_state={
                    "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                    "space": {"in_space": True, "active_drones_count": 5},
                    "ship_state": {"modules": []},
                    "skills_state": {"trained_skill_levels": {"3436": 5}},
                },
            )
        )

        # Hook R3 regressions: ecm_jammer_ids extraction, lance-only lance_caster_lock, tri-state takes_charge,
        # Upwell 173 deliveries + StationItems 10004 + non-active ship flag completeness + space active_ship_inventory_complete
        hook = _load_py2_harness_module("evomu_playtester_hook.py", stub_helpers=True)
        get_inv_mock = mock.Mock(side_effect=AssertionError("GetInventoryFromId must never be called"))
        ship_id = 2002
        char_id = 42

        class _R3Cont(object):
            def __init__(self, listed, items):
                self.listed = listed
                self.cachedItems = {i.itemID: i for i in items}

        cargo_cont = types.SimpleNamespace(itemID=810, typeID=17366, locationID=ship_id, flagID=5, categoryID=2, groupID=448, quantity=-1, singleton=1)
        cargo_sub = types.SimpleNamespace(itemID=811, typeID=34, locationID=810, flagID=5, categoryID=4, groupID=18, quantity=5)
        fake_cfg = types.SimpleNamespace(mapSystemCache={30000142: types.SimpleNamespace(securityStatus=0.9)})
        fake_fx = types.SimpleNamespace(GetAllBallActivationNames=lambda _sid: ["effects.SuperweaponDoomsday"])
        fake_target = types.SimpleNamespace(jammers={99004: set(), 99002: set()})
        fake_michelle = types.SimpleNamespace(
            GetBallpark=lambda: types.SimpleNamespace(
                balls={ship_id: types.SimpleNamespace(id=ship_id, mode=0, radius=20.0, x=0.0, y=0.0, z=0.0)},
                slimItems={ship_id: types.SimpleNamespace(itemID=ship_id, typeID=587, groupID=25, categoryID=6)},
                ego=ship_id,
                GetBall=lambda k: None,
            )
        )
        fake_godma_items = {
            501: types.SimpleNamespace(itemID=501, locationID=ship_id, typeID=587, flagID=27, groupID=25, categoryID=7, name="Mystery Mod", capacity=None, chargeGroup1=None),
            502: types.SimpleNamespace(itemID=502, locationID=ship_id, typeID=2048, flagID=11, groupID=328, categoryID=7, name="Damage Control II", capacity=0.0, chargeGroup1=None),
        }
        drone_in_bay = types.SimpleNamespace(itemID=702, typeID=2454, locationID=ship_id, flagID=87, categoryID=18, groupID=100, quantity=2)
        fake_ic_incomplete_sp = types.SimpleNamespace(
            inventories={(ship_id, 87): _R3Cont({87}, [drone_in_bay])},
            GetInventoryFromId=get_inv_mock,
        )
        fake_sm_sp1 = types.SimpleNamespace(
            services={
                "godma": types.SimpleNamespace(stateManager=types.SimpleNamespace(invItems=fake_godma_items)),
                "invCache": fake_ic_incomplete_sp,
                "michelle": fake_michelle,
                "fxSequencer": fake_fx,
                "target": fake_target,
            },
            GetService=lambda name: fake_sm_sp1.services.get(name),
        )
        sess_sp = types.SimpleNamespace(userid=1, charid=char_id, corpid=1000125, shipid=ship_id, stationid=None, structureid=None, solarsystemid=30000142, mutating=False)
        with mock.patch.dict(builtins.__dict__, {"session": sess_sp, "sm": fake_sm_sp1, "cfg": fake_cfg}, clear=False), \
             mock.patch.dict(sys.modules, {"blue": types.SimpleNamespace(os=types.SimpleNamespace(GetSimTime=lambda: 1000)), "uthread": None}, clear=False), \
             mock.patch.object(hook, "__builtin__", types.SimpleNamespace(session=sess_sp, sm=fake_sm_sp1, cfg=fake_cfg)), \
             mock.patch.object(hook, "_get_uicore", return_value=None):
            snap_sp1 = hook._get_state_snapshot(fake_sm_sp1)
        self.assertEqual(snap_sp1["space"]["ego"].get("ecm_jammer_ids"), [99002, 99004])
        self.assertFalse(snap_sp1["space"]["ego"].get("lance_caster_lock", False))
        self.assertIs(snap_sp1["inventory_state"]["active_ship_inventory_complete"], False)
        mods_by_id = {m["item_id"]: m for m in snap_sp1["ship_state"]["modules"]}
        self.assertIsNone(mods_by_id[501]["takes_charge"])
        self.assertIs(mods_by_id[502]["takes_charge"], False)

        # In space with active cargo + nested container complete, jammedBy fallback & lance FX
        fake_sm_sp1.services["target"] = types.SimpleNamespace(jammers=None, jammedBy=[99005])
        fake_sm_sp1.services["fxSequencer"] = types.SimpleNamespace(GetAllBallActivationNames=lambda _sid: ["effects.SuperweaponLance"])
        fake_sm_sp1.services["invCache"] = types.SimpleNamespace(
            inventories={(ship_id, None): _R3Cont({None}, [cargo_cont]), (810, None): _R3Cont({None}, [cargo_sub])},
            GetInventoryFromId=get_inv_mock,
        )
        with mock.patch.dict(builtins.__dict__, {"session": sess_sp, "sm": fake_sm_sp1, "cfg": fake_cfg}, clear=False), \
             mock.patch.dict(sys.modules, {"blue": types.SimpleNamespace(os=types.SimpleNamespace(GetSimTime=lambda: 1000)), "uthread": None}, clear=False), \
             mock.patch.object(hook, "__builtin__", types.SimpleNamespace(session=sess_sp, sm=fake_sm_sp1, cfg=fake_cfg)), \
             mock.patch.object(hook, "_get_uicore", return_value=None):
            snap_sp2 = hook._get_state_snapshot(fake_sm_sp1)
        self.assertEqual(snap_sp2["space"]["ego"].get("ecm_jammer_ids"), [99005])
        self.assertIs(snap_sp2["space"]["ego"].get("lance_caster_lock"), True)
        self.assertIs(snap_sp2["inventory_state"]["active_ship_inventory_complete"], True)
        self.assertIn("811", snap_sp2["inventory_state"]["item_metadata_by_id"])

        # Upwell structure with deliveries flags 173+187 + unscoped active ship completes (StationItems 10004 not required for structure)
        fake_ic_upwell = types.SimpleNamespace(
            inventories={
                (1000001, 4): _R3Cont({4}, []),
                (1000001, 173): _R3Cont({173}, []),
                (1000001, 187): _R3Cont({187}, []),
                (ship_id, None): _R3Cont({None}, []),
            },
            GetInventoryFromId=get_inv_mock,
        )
        sess_upwell = types.SimpleNamespace(userid=1, charid=char_id, corpid=1000125, shipid=ship_id, stationid=None, structureid=1000001, solarsystemid=30000142, mutating=False)
        fake_sm_upwell = types.SimpleNamespace(services={"invCache": fake_ic_upwell}, GetService=lambda name: fake_sm_upwell.services.get(name))
        with mock.patch.dict(builtins.__dict__, {"session": sess_upwell, "sm": fake_sm_upwell, "cfg": fake_cfg}, clear=False), \
             mock.patch.dict(sys.modules, {"blue": None, "uthread": None}, clear=False), \
             mock.patch.object(hook, "__builtin__", types.SimpleNamespace(session=sess_upwell, sm=fake_sm_upwell, cfg=fake_cfg)), \
             mock.patch.object(hook, "_get_uicore", return_value=None):
            snap_up = hook._get_state_snapshot(fake_sm_upwell)
        self.assertIs(snap_up["inventory_state"]["station_inventory_complete"], True)

        # NPC station missing StationItems (10004) forces station_inventory_complete=False
        fake_ic_no_items = types.SimpleNamespace(
            inventories={
                (60003760, 4): _R3Cont({4}, []),
                (60003760, 62): _R3Cont({62}, []),
                (ship_id, None): _R3Cont({None}, []),
            },
            GetInventoryFromId=get_inv_mock,
        )
        sess_dk = types.SimpleNamespace(userid=1, charid=char_id, corpid=1000125, shipid=ship_id, stationid=60003760, structureid=None, solarsystemid=None, mutating=False)
        fake_sm_dk0 = types.SimpleNamespace(services={"invCache": fake_ic_no_items}, GetService=lambda name: fake_sm_dk0.services.get(name))
        with mock.patch.dict(builtins.__dict__, {"session": sess_dk, "sm": fake_sm_dk0, "cfg": fake_cfg}, clear=False), \
             mock.patch.dict(sys.modules, {"blue": None, "uthread": None}, clear=False), \
             mock.patch.object(hook, "__builtin__", types.SimpleNamespace(session=sess_dk, sm=fake_sm_dk0, cfg=fake_cfg)), \
             mock.patch.object(hook, "_get_uicore", return_value=None):
            snap_dk_no_items = hook._get_state_snapshot(fake_sm_dk0)
        self.assertIs(snap_dk_no_items["inventory_state"]["station_inventory_complete"], False)

        # Single-flag non-active ship (805, 5) forces station_inventory_complete=False
        non_active_ship = types.SimpleNamespace(itemID=805, typeID=587, locationID=60003760, flagID=4, categoryID=6, groupID=25, quantity=-1, singleton=1)
        fake_ic_partial_dock = types.SimpleNamespace(
            inventories={
                (60003760, 4): _R3Cont({4}, [non_active_ship]),
                (60003760, 62): _R3Cont({62}, []),
                (10004, 4): _R3Cont({4}, []),
                (ship_id, None): _R3Cont({None}, []),
                (805, 5): _R3Cont({5}, []),
            },
            GetInventoryFromId=get_inv_mock,
        )
        fake_sm_dk = types.SimpleNamespace(services={"invCache": fake_ic_partial_dock}, GetService=lambda name: fake_sm_dk.services.get(name))
        with mock.patch.dict(builtins.__dict__, {"session": sess_dk, "sm": fake_sm_dk, "cfg": fake_cfg}, clear=False), \
             mock.patch.dict(sys.modules, {"blue": None, "uthread": None}, clear=False), \
             mock.patch.object(hook, "__builtin__", types.SimpleNamespace(session=sess_dk, sm=fake_sm_dk, cfg=fake_cfg)), \
             mock.patch.object(hook, "_get_uicore", return_value=None):
            snap_dk_bad = hook._get_state_snapshot(fake_sm_dk)
        self.assertIs(snap_dk_bad["inventory_state"]["station_inventory_complete"], False)
        get_inv_mock.assert_not_called()

    def test_track3c_r4_review_regressions_bf_t3c_r4_01_to_06_and_p2(self):
        # BF-T3C-R4-01: Remove all uncorroborated server dvals/error-text fallbacks across skill, ammo, and fitting verifiers
        poisoned_skills_ui = {
            "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
            "inventory_state": {"item_metadata_by_id": {"701": {"type_id": 3305}}},
            "ship_state": {
                "hi_slots": 2,
                "med_slots": 1,
                "low_slots": 1,
                "rig_slots": 1,
                "modules": [{"item_id": 501, "type_id": 3100, "name": "Blaster II", "required_skills": {"3300": 1}}],
            },
            "skills_state": {
                "trained_skill_levels": {"3300": 5},
                "injected_skill_types": [3300],
                "skill_required_skills": {"99999": {"3300": 9}, "3305": {"3300": 1}},
                "item_required_skills": {"99999": {"88888": 5}, "3100": {"3300": 1}},
                "queue_items": [],
            },
        }
        for bad_skill_err in (
            {"service": "skills", "method": "AddSkill", "args": "(3305, 1)", "error": "UserError('SkillPrerequisiteNotMet', {'typeID': 99999})"},
            "UserError('FittingHasSkillPrerequisites', {'typeID': 99999})",
            "UserError('FittingValidationFailed', {'moduleName': 'Blaster II', 'reason': 'Missing required skill', 'moduleTypeID': 99999})",
            {"service": "skillqueue", "method": "AddToEndOfSkillQueue", "args": "(3305, 1)", "error": "UserError('QueueCannotPlaceSkillBeforeRequirements', {'skillTypeID': 99999})"},
        ):
            self.assertFalse(
                self.oracle.is_expected_user_error(
                    bad_skill_err,
                    "",
                    ui_state=poisoned_skills_ui,
                    action={"type": "activate_module", "target": "ModuleButton_501", "skill_type_id": 3305, "item_id": 701},
                )
            )

        # BF-T3C-R4-01(a): SkillAlreadyKnown resolves InjectSkillIntoBrain item_id via imeta; dvals cannot override or invent
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "skills", "method": "InjectSkillIntoBrain", "args": "([701],)", "error": "UserError('SkillAlreadyKnown', {'typeID': 3300, 'skillTypeID': 3300})"},
                "",
                ui_state=poisoned_skills_ui,
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                "UserError('SkillAlreadyKnown', {'skill': 3300, 'typeID': 3300})",
                "",
                ui_state=poisoned_skills_ui,
            )
        )

        # BF-T3C-R4-01(b): IncompatibleAmmo never trusts server dvals charge_category_id/charge_group_id/charge_size
        for ammo_dvals in (
            "{'charge_category_id': 4}",
            "{'charge_group_id': 999}",
            "{'charge_size': 4}",
        ):
            self.assertFalse(
                self.oracle.is_expected_user_error(
                    {"service": "dogmaIM", "method": "LoadAmmo", "args": "(1001, [501], 24519)", "error": f"UserError('IncompatibleAmmo', {ammo_dvals})"},
                    "",
                    ui_state={"ship_state": {"modules": [{"item_id": 501, "takes_charge": True, "charge_size": 1, "charge_group_ids": [85]}]}},
                )
            )

        # BF-T3C-R4-01(c): CantFitToMany never trusts server dvals groupID/typeID or raw_err regex 'group 60'
        for cant_err in (
            {"service": "dogmaIM", "method": "TryFit", "args": "([701],)", "error": "UserError('MaxGroupFittedExceeded', {'groupID': 60, 'typeID': 2048})"},
            {"service": "dogmaIM", "method": "TryFit", "args": "([701],)", "error": "UserError('CustomInfo', {'info': 'CantFitToMany: Only 1 allowed in group 60'})"},
        ):
            self.assertFalse(
                self.oracle.is_expected_user_error(
                    cant_err,
                    "",
                    ui_state={
                        "ship_state": {"modules": [{"item_id": 501, "group_id": 60, "type_id": 2048, "max_group_fitted": 1, "max_type_fitted": 1}]},
                        "inventory_state": {"item_metadata_by_id": {}},
                    },
                )
            )

        # BF-T3C-R4-02: Partial ship bay listing, partial Upwell deliveries (173 only), stale merge & own_locs
        hook = _load_py2_harness_module("evomu_playtester_hook.py", stub_helpers=True)
        get_inv_mock = mock.Mock(side_effect=AssertionError("GetInventoryFromId must never be called"))
        ship_id = 2002
        char_id = 42

        class _R4Cont(object):
            def __init__(self, listed, items):
                self.listed = listed
                self.cachedItems = {i.itemID: i for i in items}

        fake_cfg = types.SimpleNamespace(mapSystemCache={30000142: types.SimpleNamespace(securityStatus=0.9)})
        # Partial cargo-only listing listed={5} on (ship_id, None) keeps active_ship_inventory_complete & station_inventory_complete False
        cargo_it = types.SimpleNamespace(itemID=812, typeID=34, locationID=ship_id, flagID=5, categoryID=4, groupID=18, quantity=1)
        fake_ic_partial_ship = types.SimpleNamespace(
            inventories={
                (60003760, 4): _R4Cont({4}, []),
                (60003760, 62): _R4Cont({62}, []),
                (10004, 4): _R4Cont({4}, []),
                (ship_id, None): _R4Cont({5}, [cargo_it]),
            },
            GetInventoryFromId=get_inv_mock,
        )
        sess_dk = types.SimpleNamespace(userid=1, charid=char_id, corpid=1000125, shipid=ship_id, stationid=60003760, structureid=None, solarsystemid=None, mutating=False)
        fake_sm_p = types.SimpleNamespace(services={"invCache": fake_ic_partial_ship}, GetService=lambda name: fake_sm_p.services.get(name))
        with mock.patch.dict(builtins.__dict__, {"session": sess_dk, "sm": fake_sm_p, "cfg": fake_cfg}, clear=False), \
             mock.patch.dict(sys.modules, {"blue": None, "uthread": None}, clear=False), \
             mock.patch.object(hook, "__builtin__", types.SimpleNamespace(session=sess_dk, sm=fake_sm_p, cfg=fake_cfg)), \
             mock.patch.object(hook, "_get_uicore", return_value=None):
            snap_p_ship = hook._get_state_snapshot(fake_sm_p)
        self.assertIs(snap_p_ship["inventory_state"]["active_ship_inventory_complete"], False)
        self.assertIs(snap_p_ship["inventory_state"]["station_inventory_complete"], False)

        # Upwell structure with ONLY flag 173 (missing 187) keeps station_inventory_complete=False even when active ship is unscoped
        fake_ic_173_only = types.SimpleNamespace(
            inventories={
                (1000001, 4): _R4Cont({4}, []),
                (1000001, 173): _R4Cont({173}, []),
                (ship_id, None): _R4Cont({None}, []),
            },
            GetInventoryFromId=get_inv_mock,
        )
        sess_up = types.SimpleNamespace(userid=1, charid=char_id, corpid=1000125, shipid=ship_id, stationid=None, structureid=1000001, solarsystemid=30000142, mutating=False)
        fake_sm_up = types.SimpleNamespace(services={"invCache": fake_ic_173_only}, GetService=lambda name: fake_sm_up.services.get(name))
        with mock.patch.dict(builtins.__dict__, {"session": sess_up, "sm": fake_sm_up, "cfg": fake_cfg}, clear=False), \
             mock.patch.dict(sys.modules, {"blue": None, "uthread": None}, clear=False), \
             mock.patch.object(hook, "__builtin__", types.SimpleNamespace(session=sess_up, sm=fake_sm_up, cfg=fake_cfg)), \
             mock.patch.object(hook, "_get_uicore", return_value=None):
            snap_173 = hook._get_state_snapshot(fake_sm_up)
        self.assertIs(snap_173["inventory_state"]["active_ship_inventory_complete"], True)
        self.assertIs(snap_173["inventory_state"]["station_inventory_complete"], False)

        # Hook subsystem_slots attr 1367 on ship
        t3c_godma = types.SimpleNamespace(
            itemID=ship_id,
            maxSubSystems=4,
            invItems={},
        )
        fake_sm_t3c = types.SimpleNamespace(
            services={
                "godma": types.SimpleNamespace(stateManager=types.SimpleNamespace(invItems={ship_id: t3c_godma})),
            },
            GetService=lambda name: fake_sm_t3c.services.get(name),
        )
        with mock.patch.dict(builtins.__dict__, {"session": sess_dk, "sm": fake_sm_t3c, "cfg": fake_cfg}, clear=False), \
             mock.patch.dict(sys.modules, {"blue": None, "uthread": None}, clear=False), \
             mock.patch.object(hook, "__builtin__", types.SimpleNamespace(session=sess_dk, sm=fake_sm_t3c, cfg=fake_cfg)), \
             mock.patch.object(hook, "_get_uicore", return_value=None):
            snap_t3c = hook._get_state_snapshot(fake_sm_t3c)
        self.assertEqual(snap_t3c["ship_state"].get("subsystem_slots"), 4)

        # Merge must NEVER propagate stale fallback station_inventory_complete=True when primary omitted hangar scan
        merged_no_stale = playtester._merge_ui_state_snapshots(
            {"inventory_state": {"active_ship_inventory_complete": False, "cargo_item_count": 1}},
            {"inventory_state": {"hangar_containers_seen": ["StationHangar"], "station_inventory_complete": True, "item_metadata_by_id": {"555": {"type_id": 34}}, "item_metadata_truncated": False}},
        )
        self.assertIsNot(merged_no_stale["inventory_state"].get("station_inventory_complete"), True)

        # own_locs includes solarsystemid in space + built-ins 10002, 10012, 10014, 10015
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "invbroker", "method": "GetInventoryFromId", "args": "(30000142,)", "error": "UserError('InventoryNotAccessible', {})"},
                "",
                ui_state={
                    "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                    "space": {"in_space": True, "ballpark_ready": True, "nearby_balls": []},
                    "inventory_state": {"active_ship_inventory_complete": True, "item_metadata_truncated": False, "item_metadata_by_id": {}},
                },
            )
        )
        for builtin_cid in (10002, 10012, 10014, 10015):
            self.assertFalse(
                self.oracle.is_expected_user_error(
                    {"service": "invbroker", "method": "GetInventoryFromId", "args": f"({builtin_cid},)", "error": "UserError('InventoryNotAccessible', {})"},
                    "",
                    ui_state={
                        "session": {"charid": 42, "shipid": 1001, "stationid": 60003760},
                        "inventory_state": {
                            "hangar_containers_seen": ["StationHangar"],
                            "station_inventory_complete": True,
                            "item_metadata_truncated": False,
                            "item_metadata_by_id": {},
                        },
                    },
                )
            )

        # BF-T3C-R4-03: InventoryNotAccessible category-aware access radii (3000m ships, 5000m structures, 2500m cargo/wreck)
        for ball, expected in (
            ({"item_id": 88020, "category_id": 6, "group_id": 27, "distance_m": 2700.0}, False),
            ({"item_id": 88020, "category_id": 6, "group_id": 27, "distance_m": 3200.0}, True),
            ({"item_id": 88020, "category_id": 22, "group_id": 1246, "distance_m": 4000.0}, False),
            ({"item_id": 88020, "category_id": 65, "group_id": 1657, "distance_m": 4000.0}, False),
            ({"item_id": 88020, "category_id": 65, "group_id": 1657, "distance_m": 5200.0}, True),
            ({"item_id": 88020, "category_id": 2, "group_id": 12, "distance_m": 2700.0}, True),
            ({"item_id": 88020, "distance_m": 4500.0}, False),
            ({"item_id": 88020, "distance_m": 5200.0}, True),
        ):
            self.assertIs(
                self.oracle.is_expected_user_error(
                    {"service": "invbroker", "method": "GetInventoryFromId", "args": "(88020,)", "error": "UserError('InventoryNotAccessible', {})"},
                    "",
                    ui_state={
                        "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                        "space": {"in_space": True, "nearby_balls": [ball]},
                    },
                ),
                expected,
                ball,
            )

        # BF-T3C-R4-04: Stack upper bound (uvol * src_qty), missing imeta fail-closed when free_m3 > 0.1, MultiAdd summing
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "invbroker", "method": "Add", "args": "(701, 1001, 5)", "error": "UserError('NotEnoughCargoSpace', {'volume': 9999.0})"},
                "",
                ui_state={
                    "inventory_state": {
                        "cargo_free_m3": 50.0,
                        "item_metadata_by_id": {"701": {"type_id": 34, "unit_volume_m3": 2.0, "quantity": 10}},
                    },
                },
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "invbroker", "method": "Add", "args": "(701, 1001, 5)", "error": "UserError('NotEnoughCargoSpace', {'volume': 9999.0})"},
                "",
                ui_state={"inventory_state": {"cargo_free_m3": 5.0, "item_metadata_by_id": {}}},
            )
        )
        self.assertTrue(
            self.oracle.is_expected_user_error(
                {"service": "invbroker", "method": "MultiAdd", "args": "([701, 702], 1001, 5)", "error": "UserError('NotEnoughCargoSpace', {'volume': 8.0})"},
                "",
                ui_state={
                    "inventory_state": {
                        "cargo_free_m3": 5.0,
                        "item_metadata_by_id": {
                            "701": {"type_id": 34, "unit_volume_m3": 4.0, "quantity": 1},
                            "702": {"type_id": 34, "unit_volume_m3": 4.0, "quantity": 1},
                        },
                    },
                },
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "invbroker", "method": "MultiAdd", "args": "([701, 702], 1001, 5)", "error": "UserError('NotEnoughCargoSpace', {'volume': 99.0})"},
                "",
                ui_state={
                    "inventory_state": {
                        "cargo_free_m3": 5.0,
                        "item_metadata_by_id": {
                            "701": {"type_id": 34, "unit_volume_m3": 2.0, "quantity": 1},
                            "702": {"type_id": 34, "unit_volume_m3": 2.0, "quantity": 1},
                        },
                    },
                },
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "invbroker", "method": "MultiAdd", "args": "([701, 702], 1001, 5)", "error": "UserError('NotEnoughCargoSpace', {'volume': 99.0})"},
                "",
                ui_state={
                    "inventory_state": {
                        "cargo_free_m3": 5.0,
                        "item_metadata_by_id": {"701": {"type_id": 34, "unit_volume_m3": 4.0, "quantity": 1}},
                    },
                },
            )
        )

        # BF-T3C-R4-05 + P2-3: Client bay_flag priority over error text, mandatory rig_slots & T3C subsystem_slots, 'rig' slot_name fallback
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "invbroker", "method": "Add", "args": "(701, 1001, 11)", "error": "UserError('CustomInfo', {'info': 'FittingValidationFailed: No high slots available'})"},
                "",
                ui_state={
                    "ship_state": {
                        "hi_slots": 1,
                        "med_slots": 1,
                        "low_slots": 2,
                        "rig_slots": 1,
                        "modules": [{"item_id": 1, "flag_id": 27}],
                    },
                },
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                "UserError('CustomInfo', {'info': 'FittingValidationFailed: No slots'})",
                "",
                ui_state={
                    "ship_state": {
                        "hi_slots": 1,
                        "med_slots": 1,
                        "low_slots": 1,
                        "modules": [{"item_id": 1, "flag_id": 27}, {"item_id": 2, "flag_id": 19}, {"item_id": 3, "flag_id": 11}],
                    },
                },
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                "UserError('CustomInfo', {'info': 'FittingValidationFailed: No slots'})",
                "",
                ui_state={
                    "ship_state": {
                        "ship_group_id": 963,
                        "hi_slots": 1,
                        "med_slots": 1,
                        "low_slots": 1,
                        "rig_slots": 1,
                        "modules": [
                            {"item_id": 1, "flag_id": 27},
                            {"item_id": 2, "flag_id": 19},
                            {"item_id": 3, "flag_id": 11},
                            {"item_id": 4, "slot_name": "Rig Slot 1"},
                        ],
                    },
                },
            )
        )
        self.assertTrue(
            self.oracle.is_expected_user_error(
                "UserError('CustomInfo', {'info': 'FittingValidationFailed: No slots'})",
                "",
                ui_state={
                    "ship_state": {
                        "ship_group_id": 963,
                        "hi_slots": 1,
                        "med_slots": 1,
                        "low_slots": 1,
                        "rig_slots": 1,
                        "subsystem_slots": 2,
                        "modules": [
                            {"item_id": 1, "flag_id": 27},
                            {"item_id": 2, "flag_id": 19},
                            {"item_id": 3, "flag_id": 11},
                            {"item_id": 4, "slot_name": "Rig Slot 1"},
                            {"item_id": 5, "flag_id": 125},
                            {"item_id": 6, "slot_name": "Subsystem Slot 2"},
                        ],
                    },
                },
            )
        )

        # R4 P2-2 & P2-4: CannotPlaceActiveShip never trusts dvals.shipid; QueueCannotPlaceSkill never falls back to stale q_items
        self.assertFalse(
            self.oracle.is_expected_user_error(
                "UserError('CannotPlaceActiveShipInAnotherHangar', {'shipID': 1001, 'itemID': 1001})",
                "",
                ui_state={"session": {"charid": 42, "shipid": 1001, "stationid": 60003760}},
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "skillqueue", "method": "AddSkill", "args": "(3302, 1)", "error": "UserError('QueueCannotPlaceSkillBeforeRequirements', {})"},
                "",
                ui_state={
                    "skills_state": {
                        "trained_skill_levels": {"3300": 1},
                        "queue_items": [{"type_id": 3301, "level": 1}, {"type_id": 3300, "level": 3}],
                        "skill_required_skills": {"3301": {"3300": 3}},
                    },
                },
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                "UserError('QueueCannotPlaceSkillBeforeRequirements', {})",
                "",
                ui_state={
                    "skills_state": {
                        "trained_skill_levels": {"3300": 1},
                        "queue_items": [{"type_id": 3301, "level": 1}, {"type_id": 3300, "level": 3}],
                        "skill_required_skills": {"3301": {"3300": 3}},
                    },
                },
            )
        )

    def test_track3c_r5_review_regressions_bf_t3c_r5_01_to_08(self):
        # BF-T3C-R5-01: Never trust server dvals['qty']/['quantity'] in _verify_bay_capacity_shortfall;
        # extract Add args_tuple[3] (qty) and reject explicit_qty > src_qty
        stack_imeta = {"701": {"type_id": 34, "unit_volume_m3": 2.0, "quantity": 10}}
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "invbroker", "method": "Add", "args": "(701, 1001, 5)", "error": "UserError('NotEnoughCargoSpace', {'qty': 100, 'volume': 200.0})"},
                "",
                ui_state={"inventory_state": {"cargo_free_m3": 50.0, "item_metadata_by_id": stack_imeta}},
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "invbroker", "method": "Add", "args": "(701, 1001, 87)", "error": "UserError('NotEnoughDroneBaySpace', {'quantity': 100, 'volume': 200.0})"},
                "",
                ui_state={"inventory_state": {"drone_bay_free_m3": 50.0, "item_metadata_by_id": stack_imeta}},
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "invbroker", "method": "Add", "args": "(701, 1001, 134)", "error": "UserError('NotEnoughSpecialBaySpace', {'qty': 100, 'volume': 200.0})"},
                "",
                ui_state={
                    "inventory_state": {
                        "special_bays": {"134": {"flag_id": 134, "free_m3": 50.0}},
                        "item_metadata_by_id": stack_imeta,
                    },
                },
            )
        )
        # Valid 4th arg qty=10 (20.0 m3) with free_m3=10.0 passes; qty=11 (> src_qty=10) fails closed
        self.assertTrue(
            self.oracle.is_expected_user_error(
                {"service": "invbroker", "method": "Add", "args": "(701, 1001, 5, 10)", "error": "UserError('NotEnoughCargoSpace', {})"},
                "",
                ui_state={"inventory_state": {"cargo_free_m3": 10.0, "item_metadata_by_id": stack_imeta}},
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "invbroker", "method": "Add", "args": "(701, 1001, 5, 11)", "error": "UserError('NotEnoughCargoSpace', {})"},
                "",
                ui_state={"inventory_state": {"cargo_free_m3": 10.0, "item_metadata_by_id": stack_imeta}},
            )
        )

        # BF-T3C-R5-02: Untrusted server dvals must never override client target_name/active_target_id or invent absent IDs
        warp_grid_ui = {
            "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
            "space": {
                "in_space": True,
                "ballpark_ready": True,
                "nearby_balls": [{"item_id": 60003760, "name": "Jita 4-4", "distance_m": 500000.0}],
            },
            "bookmarks_state": {"count": 0, "names": [], "items": [], "truncated": False},
        }
        self.assertFalse(
            self.oracle.is_expected_user_error(
                "UserError('WarpDestinationGone', {'destination': 'Bogus', 'destinationID': 999999})",
                "",
                ui_state=warp_grid_ui,
                action={"type": "warp_to", "target": "Jita 4-4"},
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "dogmaIM", "method": "Activate", "args": "(501, 'proj')", "error": "UserError('InvalidTarget', {'shipID': 1001, 'targetID': 1001})"},
                "",
                ui_state={
                    "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                    "space": {
                        "in_space": True,
                        "active_target_id": 99001,
                        "nearby_balls": [{"item_id": 99001, "category_id": 11, "group_id": 550, "distance_m": 8000.0}],
                    },
                    "ship_state": {"modules": [{"item_id": 501, "group_id": 74, "name": "Light Neutron Blaster II"}]},
                },
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "dogmaIM", "method": "Activate", "args": "(501, 'doomsday')", "error": "UserError('CannotFireDoomsdayAtOwnShip', {'targetID': 1001})"},
                "",
                ui_state={
                    "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                    "space": {"in_space": True, "active_target_id": 99001},
                },
            )
        )
        # Circular absence checks fail closed when no client target/container ID is provided (server dvals ignored)
        for abs_err, abs_ui in (
            (
                {"service": "invbroker", "method": "Add", "args": "(701, 1001, 5)", "error": "UserError('InventoryNotAccessible', {'containerID': 999999, 'inventoryID': 999999, 'locationID': 999999})"},
                {
                    "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                    "space": {"in_space": True, "ballpark_ready": True, "nearby_balls": []},
                    "inventory_state": {"active_ship_inventory_complete": True, "item_metadata_truncated": False, "item_metadata_by_id": {}},
                },
            ),
            (
                {"service": "target", "method": "ClearTargets", "args": "()", "error": "UserError('TargetNotFound', {'targetID': 999999})"},
                {
                    "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                    "space": {"in_space": True, "ballpark_ready": True, "nearby_balls": []},
                    "locked_targets": [],
                },
            ),
            (
                {"service": "dogmaIM", "method": "Activate", "args": "(501, 'eff')", "error": "UserError('TargetingFailed', {'targetID': 999999})"},
                {
                    "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                    "space": {"in_space": True, "ballpark_ready": True, "nearby_balls": []},
                    "ship_state": {"max_locked_targets": 5},
                    "locked_targets": [],
                },
            ),
            (
                {"service": "michelle", "method": "WarpToStuff", "args": "()", "error": "UserError('WarpDestinationGone', {'destinationID': 999999})"},
                {
                    "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                    "space": {"in_space": True, "ballpark_ready": True, "nearby_balls": []},
                    "bookmarks_state": {"count": 0, "names": [], "items": [], "truncated": False},
                },
            ),
        ):
            self.assertFalse(self.oracle.is_expected_user_error(abs_err, "", ui_state=abs_ui), abs_err)

        # BF-T3C-R5-03: Non-module RPCs (AddTarget, CmdOrbit) must never trigger single-module compatibility rules
        miner_ui = {
            "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
            "space": {
                "in_space": True,
                "nearby_balls": [{"item_id": 99001, "category_id": 11, "group_id": 550, "distance_m": 8000.0}],
            },
            "ship_state": {"modules": [{"item_id": 501, "group_id": 54, "name": "Civilian Miner"}]},
        }
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "target", "method": "AddTarget", "args": "(99001,)", "error": "UserError('InvalidTarget', {})"},
                "",
                ui_state=miner_ui,
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "michelle", "method": "CmdOrbit", "args": "(99001, 5000.0)", "error": "UserError('InvalidTarget', {})"},
                "",
                ui_state=miner_ui,
            )
        )

        # BF-T3C-R5-04: NoDroneManagementAbilitiesLeft ignores forged dvals['count'] and extracts CmdLaunchDrones / action drone_ids
        drone_cap_ui = {
            "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
            "space": {"in_space": True, "active_drones_count": 1},
            "ship_state": {"max_active_drones": 5, "modules": []},
            "skills_state": {"trained_skill_levels": {"3436": 5}},
        }
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "michelle", "method": "CmdLaunchDrones", "args": "([801],)", "error": "UserError('NoDroneManagementAbilitiesLeft', {'count': 5})"},
                "",
                ui_state=drone_cap_ui,
            )
        )
        self.assertTrue(
            self.oracle.is_expected_user_error(
                {"service": "michelle", "method": "CmdLaunchDrones", "args": "([801, 802, 803, 804, 805],)", "error": "UserError('NoDroneManagementAbilitiesLeft', {})"},
                "",
                ui_state=drone_cap_ui,
            )
        )

        # BF-T3C-R5-05: NotEnoughSpecialBaySpace requires client bay_flag (never trusts dvals['flag'] or sole cached bay)
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "invbroker", "method": "Add", "args": "(701, 1001)", "error": "UserError('NotEnoughSpecialBaySpace', {'flag': 134, 'bayFlag': 134, 'volume': 50.0})"},
                "",
                ui_state={
                    "inventory_state": {
                        "special_bays": {"134": {"flag_id": 134, "free_m3": 0.0}},
                        "item_metadata_by_id": {"701": {"type_id": 34, "unit_volume_m3": 50.0, "quantity": 1}},
                    },
                },
            )
        )

        # BF-T3C-R5-06: FittingValidationFailed never trusts server err_rack when client rack is absent/different; uses imeta.slot_rack
        fit_r5_ui = {
            "ship_state": {
                "hi_slots": 2,
                "med_slots": 2,
                "low_slots": 3,
                "rig_slots": 2,
                "subsystem_slots": 0,
                "modules": [{"item_id": 1, "flag_id": 27}, {"item_id": 2, "flag_id": 28}],
            },
            "inventory_state": {
                "item_metadata_by_id": {"701": {"type_id": 2048, "slot_rack": "low"}},
            },
        }
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "dogmaIM", "method": "TryFit", "args": "([701],)", "error": "UserError('CustomInfo', {'info': 'FittingValidationFailed: No high slots available'})"},
                "",
                ui_state=fit_r5_ui,
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "dogmaIM", "method": "TryFit", "args": "([701],)", "error": "UserError('CustomInfo', {'info': 'FittingValidationFailed: No subsystem slot available'})"},
                "",
                ui_state=fit_r5_ui,
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "dogmaIM", "method": "TryFit", "args": "([999],)", "error": "UserError('CustomInfo', {'info': 'FittingValidationFailed: No high slots available'})"},
                "",
                ui_state=fit_r5_ui,
            )
        )

        # BF-T3C-R5-07 + BF-T3C-R5-06(hook) + BF-T3C-R5-08: Skill queue missing/failed fails closed; hook slot_rack & listed=False guard
        for bad_q_ui in (
            {"skills_state": {"trained_skill_levels": {"3300": 1}, "queue_loaded": False, "queue_len": 0, "queue_items": [], "skill_required_skills": {"3301": {"3300": 3}}}},
            {"skills_state": {"trained_skill_levels": {"3300": 1}, "queue_loaded": True, "queue_len": None, "queue_items": [], "skill_required_skills": {"3301": {"3300": 3}}}},
            {"skills_state": {"trained_skill_levels": {"3300": 1}, "queue_loaded": True, "queue_len": 0, "queue_items": None, "skill_required_skills": {"3301": {"3300": 3}}}},
        ):
            self.assertFalse(
                self.oracle.is_expected_user_error(
                    {"service": "skillqueue", "method": "AddToEndOfSkillQueue", "args": "(3301, 1)", "error": "UserError('QueueCannotPlaceSkillBeforeRequirements', {})"},
                    "",
                    ui_state=bad_q_ui,
                )
            )
            self.assertFalse(
                self.oracle.is_expected_user_error(
                    {"service": "skillqueue", "method": "AddSkill", "args": "(3301, 1)", "error": "UserError('QueueCannotPlaceSkillBeforeRequirements', {})"},
                    "",
                    ui_state=bad_q_ui,
                    action={"type": "queue_skill", "skill_type_id": 3301, "queue_position": 0},
                )
            )

        hook = _load_py2_harness_module("evomu_playtester_hook.py", stub_helpers=True)
        get_inv_mock = mock.Mock(side_effect=AssertionError("GetInventoryFromId must never be called"))
        ship_id = 2002
        char_id = 42

        class _R5Cont(object):
            def __init__(self, listed, items):
                self.listed = listed
                self.cachedItems = {i.itemID: i for i in items}

        # Failing skillqueue.GetQueue leaves queue_loaded=False, queue_len=None, queue_items=None
        low_mod_cargo = types.SimpleNamespace(itemID=701, typeID=2048, locationID=ship_id, flagID=5, categoryID=7, groupID=328, quantity=1, singleton=1)
        fake_cfg = types.SimpleNamespace(dgmtypeeffects={2048: [types.SimpleNamespace(effectID=11)]})
        bad_sq = types.SimpleNamespace(GetQueue=mock.Mock(side_effect=RuntimeError("sq unavailable")))
        fake_ic_listed = types.SimpleNamespace(
            inventories={(ship_id, None): _R5Cont({None}, [low_mod_cargo])},
            GetInventoryFromId=get_inv_mock,
        )
        sess_dk = types.SimpleNamespace(userid=1, charid=char_id, corpid=1000125, shipid=ship_id, stationid=60003760, structureid=None, solarsystemid=None, mutating=False)
        fake_sm_r5 = types.SimpleNamespace(
            services={"invCache": fake_ic_listed, "skillqueue": bad_sq},
            GetService=lambda name: fake_sm_r5.services.get(name),
        )
        with mock.patch.dict(builtins.__dict__, {"session": sess_dk, "sm": fake_sm_r5, "cfg": fake_cfg}, clear=False), \
             mock.patch.dict(sys.modules, {"blue": None, "uthread": None}, clear=False), \
             mock.patch.object(hook, "__builtin__", types.SimpleNamespace(session=sess_dk, sm=fake_sm_r5, cfg=fake_cfg)), \
             mock.patch.object(hook, "_get_uicore", return_value=None):
            snap_r5_qfail = hook._get_state_snapshot(fake_sm_r5)
        self.assertIs(snap_r5_qfail["skills_state"]["queue_loaded"], False)
        self.assertIsNone(snap_r5_qfail["skills_state"]["queue_len"])
        self.assertIsNone(snap_r5_qfail["skills_state"]["queue_items"])
        self.assertEqual(snap_r5_qfail["inventory_state"]["item_metadata_by_id"]["701"].get("slot_rack"), "low")

        # listed=False with partial scatter cachedItems MUST keep active_ship_inventory_complete & station_inventory_complete False
        nest_it = types.SimpleNamespace(itemID=802, typeID=34, locationID=801, flagID=4, categoryID=4, groupID=18, quantity=5)
        cont_dk = types.SimpleNamespace(itemID=801, typeID=17366, locationID=60003760, flagID=4, categoryID=2, groupID=448, quantity=-1, singleton=1)
        fake_ic_unlisted = types.SimpleNamespace(
            inventories={
                (ship_id, None): _R5Cont(False, [low_mod_cargo]),
                (60003760, 4): _R5Cont(False, [cont_dk]),
                (60003760, 62): _R5Cont(False, []),
                (10004, 4): _R5Cont(False, []),
                (801, None): _R5Cont(False, [nest_it]),
            },
            GetInventoryFromId=get_inv_mock,
        )
        fake_sm_r5.services["invCache"] = fake_ic_unlisted
        fake_sm_r5.services["skillqueue"] = types.SimpleNamespace(GetQueue=lambda: [])
        with mock.patch.dict(builtins.__dict__, {"session": sess_dk, "sm": fake_sm_r5, "cfg": fake_cfg}, clear=False), \
             mock.patch.dict(sys.modules, {"blue": None, "uthread": None}, clear=False), \
             mock.patch.object(hook, "__builtin__", types.SimpleNamespace(session=sess_dk, sm=fake_sm_r5, cfg=fake_cfg)), \
             mock.patch.object(hook, "_get_uicore", return_value=None):
            snap_r5_unl = hook._get_state_snapshot(fake_sm_r5)
        self.assertIs(snap_r5_unl["skills_state"]["queue_loaded"], True)
        self.assertEqual(snap_r5_unl["skills_state"]["queue_len"], 0)
        self.assertEqual(snap_r5_unl["skills_state"]["queue_items"], [])
        self.assertIsNot(snap_r5_unl["inventory_state"].get("active_ship_inventory_complete"), True)
        self.assertIsNot(snap_r5_unl["inventory_state"].get("station_inventory_complete"), True)
        # V24 container with listed=False and unstacked cargo must NOT trigger _has_cached_unstacked_cargo
        dup1 = {"itemID": 1, "typeID": 34, "flagID": 5, "singleton": 0}
        dup2 = {"itemID": 2, "typeID": 34, "flagID": 5, "singleton": 0}
        ic_dup_false = types.SimpleNamespace(inventories={(ship_id, 5): _R5Cont(False, [types.SimpleNamespace(**dup1), types.SimpleNamespace(**dup2)])})
        self.assertFalse(hook._has_cached_unstacked_cargo(ic_dup_false, sess_dk, ship_id))
        get_inv_mock.assert_not_called()

    def test_track3c_r6_review_regressions_bf_t3c_r6_01_to_03(self):
        # BF-T3C-R6-01: _verify_fitting_validation_failed fails closed on non-slot reasons even when client_rack is full
        full_hi_ship = {
            "ship_state": {
                "hi_slots": 2,
                "med_slots": 2,
                "low_slots": 2,
                "rig_slots": 2,
                "modules": [
                    {"item_id": 11, "flag_id": 27},
                    {"item_id": 12, "flag_id": 28},
                ],
            },
            "inventory_state": {
                "item_metadata_by_id": {
                    "701": {"type_id": 519, "group_id": 53, "slot_rack": "hi"},
                }
            },
        }
        for bad_reason in (
            "Internal error",
            "Rig size mismatch",
            "MaxTypeFittedExceeded",
            "SubsystemSlotMismatch",
            "Invalid slot",
        ):
            self.assertFalse(
                self.oracle.is_expected_user_error(
                    {"service": "invbroker", "method": "Add", "args": "(701, 1001, 27)", "error": f"UserError('CustomInfo', {{'info': 'FittingValidationFailed: {bad_reason}'}})"},
                    "",
                    ui_state=full_hi_ship,
                ),
                bad_reason,
            )
            self.assertFalse(
                self.oracle.is_expected_user_error(
                    {"service": "dogmaIM", "method": "TryFit", "args": "([701],)", "error": f"UserError('CustomInfo', {{'info': 'FittingValidationFailed: {bad_reason}'}})"},
                    "",
                    ui_state=full_hi_ship,
                ),
                bad_reason,
            )
        # Real slot-shortfall cue on populated full rack STILL passes
        self.assertTrue(
            self.oracle.is_expected_user_error(
                {"service": "dogmaIM", "method": "TryFit", "args": "([701],)", "error": "UserError('CustomInfo', {'info': 'FittingValidationFailed: No slots'})"},
                "",
                ui_state=full_hi_ship,
            )
        )
        # Zero-slot rack with 'Invalid slot' STILL passes
        self.assertTrue(
            self.oracle.is_expected_user_error(
                {"service": "invbroker", "method": "Add", "args": "(701, 1001, 92)", "error": "UserError('CustomInfo', {'info': 'FittingValidationFailed: Invalid slot'})"},
                "",
                ui_state={"ship_state": {"hi_slots": 2, "med_slots": 2, "low_slots": 2, "rig_slots": 0, "modules": []}},
            )
        )

        # BF-T3C-R6-02: _merge_ui_state_snapshots never clobbers live queue_loaded/queue_len/queue_items with stale fallback
        stale_fb = {
            "session": {"charid": 42, "shipid": 1001, "stationid": 60003760},
            "skills_state": {
                "trained_skill_levels": {"3300": 2},
                "injected_skill_types": [3300],
                "skill_required_skills": {"3301": {"3300": 3}},
                "queue_loaded": True,
                "queue_len": 55,
                "queue_items": [{"type_id": 3400, "level": 1}],
            },
        }
        # 1) Primary lacks trained_skill_levels & reports queue_loaded=False
        p_qfail = {
            "session": {"charid": 42, "shipid": 1001, "stationid": 60003760},
            "skills_state": {
                "trained_skill_levels": {},
                "queue_loaded": False,
                "queue_len": None,
                "queue_items": None,
            },
        }
        m_qfail = playtester._merge_ui_state_snapshots(p_qfail, stale_fb)
        self.assertEqual(m_qfail["skills_state"]["trained_skill_levels"], {"3300": 2})
        self.assertIs(m_qfail["skills_state"]["queue_loaded"], False)
        self.assertIsNone(m_qfail["skills_state"]["queue_items"])
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "skillqueue", "method": "AddToEndOfSkillQueue", "args": "(3301, 1)", "error": "UserError('QueueCannotPlaceSkillBeforeRequirements', {})"},
                "",
                ui_state=m_qfail,
            )
        )
        # 2) Primary has live queue_len=2, queue_items=[]; never copy fallback's queue_items or mismatch lengths
        p_qpartial = {
            "session": {"charid": 42, "shipid": 1001, "stationid": 60003760},
            "skills_state": {
                "trained_skill_levels": {"3300": 2},
                "queue_loaded": True,
                "queue_len": 2,
                "queue_items": [],
            },
        }
        m_qpartial = playtester._merge_ui_state_snapshots(p_qpartial, stale_fb)
        self.assertEqual(m_qpartial["skills_state"]["queue_len"], 2)
        self.assertEqual(m_qpartial["skills_state"]["queue_items"], [])
        # 3) Incompatible session (docked -> space) preserves primary live queue_loaded=False & backfills static skills only
        p_incompat = {
            "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
            "space": {"in_space": True},
            "skills_state": {
                "trained_skill_levels": {},
                "queue_loaded": False,
                "queue_len": None,
                "queue_items": None,
            },
        }
        m_incompat = playtester._merge_ui_state_snapshots(p_incompat, stale_fb)
        self.assertEqual(m_incompat["skills_state"]["trained_skill_levels"], {"3300": 2})
        self.assertIs(m_incompat["skills_state"]["queue_loaded"], False)
        self.assertIsNone(m_incompat["skills_state"]["queue_items"])
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "skillqueue", "method": "AddToEndOfSkillQueue", "args": "(3301, 1)", "error": "UserError('QueueCannotPlaceSkillBeforeRequirements', {})"},
                "",
                ui_state=m_incompat,
            )
        )
        # P2: item_metadata_truncated clears active_ship_inventory_complete as well as station_inventory_complete
        m_trunc = playtester._merge_ui_state_snapshots(
            {"session": {"charid": 42, "shipid": 1001, "stationid": 60003760}, "inventory_state": {"active_ship_inventory_complete": True, "station_inventory_complete": True, "item_metadata_truncated": True}},
            {"session": {"charid": 42, "shipid": 1001, "stationid": 60003760}, "inventory_state": {"active_ship_inventory_complete": True, "station_inventory_complete": True, "item_metadata_truncated": False}},
        )
        self.assertIs(m_trunc["inventory_state"]["station_inventory_complete"], False)
        self.assertIs(m_trunc["inventory_state"]["active_ship_inventory_complete"], False)

        # BF-T3C-R6-03: WarpDestinationGone fails closed on string anomaly IDs, generic name-only warps, >=48-char names, and self-ship ID
        long_station_name = "Jita IV - Moon 4 - Caldari Business Tribunal Bureau Offices"  # 59 chars
        long_bookmark_name = "B" * 65
        warp_absent_ui = {
            "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
            "space": {
                "in_space": True,
                "ballpark_ready": True,
                "nearby_balls": [{"item_id": 60003760, "name": long_station_name[:48], "distance_m": 250000.0}],
            },
            "bookmarks_state": {"count": 1, "names": [long_bookmark_name[:64]], "items": [{"bookmark_id": 77702, "name": long_bookmark_name[:64]}], "truncated": False},
        }
        for bad_warp_err, bad_warp_act in (
            ({"service": "michelle", "method": "CmdWarpToStuff", "args": "('item', 'ABC-123', 0.0)", "error": "UserError('InvalidWarpDestination', {})"}, {"type": "warp_to", "target_id": 44001}),
            ({"service": "michelle", "method": "WarpToObject", "args": "('XYZ-999', 0.0)", "error": "UserError('WarpDestinationGone', {})"}, None),
            ("UserError('WarpDestinationGone', {})", {"type": "warp_to", "target": "ABC-123"}),
            ("UserError('WarpDestinationGone', {})", {"type": "warp_to", "target": long_station_name}),
            ({"service": "michelle", "method": "CmdWarpToStuff", "args": f"('bookmark', '{long_bookmark_name}', 0.0)", "error": "UserError('WarpDestinationGone', {})"}, None),
            ("UserError('WarpDestinationGone', {})", {"type": "warp_to_bookmark", "target": long_bookmark_name}),
            ({"service": "michelle", "method": "CmdWarpToStuff", "args": "(1001, 0.0)", "error": "UserError('WarpDestinationGone', {})"}, None),
            ({"service": "michelle", "method": "CmdWarpToStuff", "args": "('item', 1001, 0.0)", "error": "UserError('WarpDestinationGone', {})"}, None),
        ):
            self.assertFalse(
                self.oracle.is_expected_user_error(bad_warp_err, "", ui_state=warp_absent_ui, action=bad_warp_act),
                (bad_warp_err, bad_warp_act),
            )
        # Also verify self-ship check in trace/action form (WarpToObject(1001))
        self.assertFalse(
            playtester.PlaytesterBugOracle.is_ignorable_client_traceback(
                "NotifyOnWarpCancelled",
                "  File \"eve/client/script/ui/services/menuSvc.py\", line 1120, in WarpToItem\nUserError: User error, msg=WarpDestinationGone, dict={}\n",
                ui_state=warp_absent_ui,
                action={"type": "warp_to", "target_id": 1001},
            )
        )
        # Valid short absent bookmark & absent numeric local item still pass
        self.assertTrue(
            self.oracle.is_expected_user_error(
                {"service": "michelle", "method": "CmdWarpToStuff", "args": "('bookmark', 'My Safe', 0.0)", "error": "UserError('WarpDestinationGone', {})"},
                "",
                ui_state=warp_absent_ui,
            )
        )
        self.assertTrue(
            self.oracle.is_expected_user_error(
                {"service": "michelle", "method": "CmdWarpToStuff", "args": "('item', 44001, 0.0)", "error": "UserError('WarpDestinationGone', {})"},
                "",
                ui_state=warp_absent_ui,
            )
        )
        # Hook emits full >48-char station name and >64-char bookmark memo (up to 128 chars)
        hook = _load_py2_harness_module("evomu_playtester_hook.py", stub_helpers=True)
        ship_id = 1001
        sess_sp = types.SimpleNamespace(userid=1, charid=42, corpid=1000125, shipid=ship_id, stationid=None, structureid=None, solarsystemid=30000142, mutating=False)
        ego_ball = types.SimpleNamespace(x=0.0, y=0.0, z=0.0, vx=0.0, vy=0.0, vz=0.0, mode=0)
        st_ball = types.SimpleNamespace(x=500000.0, y=0.0, z=0.0, vx=0.0, vy=0.0, vz=0.0, mode=0, radius=1000.0)
        st_slim = types.SimpleNamespace(itemID=60003760, typeID=1531, groupID=15, categoryID=3, name=long_station_name)
        fake_bp = types.SimpleNamespace(
            balls={ship_id: ego_ball, 60003760: st_ball},
            slimItems={ship_id: types.SimpleNamespace(itemID=ship_id, typeID=588, groupID=25, categoryID=6, name="MyShip"), 60003760: st_slim},
            GetBall=lambda bid: fake_bp.balls.get(bid),
            GetInvItem=lambda bid: fake_bp.slimItems.get(bid),
        )
        fake_michelle = types.SimpleNamespace(GetBallpark=lambda: fake_bp)
        fake_bm = types.SimpleNamespace(bookmarkMap={77702: types.SimpleNamespace(memo=long_bookmark_name)})
        fake_sm_sp = types.SimpleNamespace(
            services={"michelle": fake_michelle, "bookmarkSvc": fake_bm},
            GetService=lambda n: fake_sm_sp.services.get(n),
        )
        with mock.patch.dict(builtins.__dict__, {"session": sess_sp, "sm": fake_sm_sp, "cfg": types.SimpleNamespace()}, clear=False), \
             mock.patch.dict(sys.modules, {"blue": None, "uthread": None}, clear=False), \
             mock.patch.object(hook, "__builtin__", types.SimpleNamespace(session=sess_sp, sm=fake_sm_sp, cfg=types.SimpleNamespace())), \
             mock.patch.object(hook, "_get_uicore", return_value=None):
            snap_sp = hook._get_state_snapshot(fake_sm_sp)
        nb_names = [b["name"] for b in snap_sp["space"]["nearby_balls"]]
        self.assertIn(long_station_name, nb_names)
        self.assertIn(long_bookmark_name, snap_sp["bookmarks_state"]["names"])

    def test_track3c_r7_review_regressions_bf_t3c_r7_01_and_02(self):
        # BF-T3C-R7-01: WarpToObject/blank/non-local CmdWarpToStuff must never be overwritten by fallback warp_target_id or action.target_id
        warp_grid_with_ball = {
            "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
            "space": {
                "in_space": True,
                "ballpark_ready": True,
                "nearby_balls": [{"item_id": 60003760, "name": "Jita 4-4", "distance_m": 10000.0}],
            },
            "bookmarks_state": {"count": 0, "names": [], "items": [], "truncated": False},
        }
        stale_warp_act = {"type": "warp_to", "target_id": 60003760}
        stale_warp_fr = {"warp_target_id": 60003760}
        for bad_rpc in (
            {"service": "michelle", "method": "WarpToObject", "args": "('XYZ-999', 0.0)", "error": "UserError('WarpDestinationGone', {})"},
            {"service": "michelle", "method": "CmdWarpToStuff", "args": "('item', '   ', 0.0)", "error": "UserError('WarpDestinationGone', {})"},
            {"service": "michelle", "method": "CmdWarpToStuff", "args": "('anomaly', 'ABC-123', 0.0)", "error": "UserError('WarpDestinationGone', {})"},
            {"service": "michelle", "method": "CmdWarpToStuff", "args": "('anomaly', 'ABC-123', 0.0)", "error": "UserError('WarpTooShort', {})"},
            {"service": "michelle", "method": "WarpToObject", "args": "('XYZ-999', 0.0)", "error": "UserError('WarpTooShort', {})"},
        ):
            self.assertFalse(
                self.oracle.is_expected_user_error(
                    bad_rpc,
                    "",
                    ui_state=warp_grid_with_ball,
                    action=stale_warp_act,
                    flight_recorder=stale_warp_fr,
                ),
                bad_rpc,
            )

        # BF-T3C-R7-02: has_slot_cue must require 'slot'/'slots', rejecting bare 'no free' / 'no available' non-slot errors
        full_all_ship = {
            "ship_state": {
                "hi_slots": 2,
                "med_slots": 1,
                "low_slots": 1,
                "rig_slots": 1,
                "modules": [
                    {"item_id": 11, "flag_id": 27},
                    {"item_id": 12, "flag_id": 28},
                    {"item_id": 13, "flag_id": 19},
                    {"item_id": 14, "flag_id": 11},
                    {"item_id": 15, "flag_id": 92},
                ],
            },
            "inventory_state": {
                "item_metadata_by_id": {
                    "701": {"type_id": 519, "group_id": 53, "slot_rack": "hi"},
                }
            },
        }
        for non_slot_reason in (
            "No available fitting service in space",
            "No free drone bandwidth",
            "No available bay",
        ):
            for rpc in (
                {"service": "invbroker", "method": "Add", "args": "(701, 1001, 27)", "error": f"UserError('CustomInfo', {{'info': 'FittingValidationFailed: {non_slot_reason}'}})"},
                {"service": "dogmaIM", "method": "TryFit", "args": "([701],)", "error": f"UserError('CustomInfo', {{'info': 'FittingValidationFailed: {non_slot_reason}'}})"},
                f"UserError('CustomInfo', {{'info': 'FittingValidationFailed: {non_slot_reason}'}})",
            ):
                self.assertFalse(
                    self.oracle.is_expected_user_error(rpc, "", ui_state=full_all_ship),
                    (non_slot_reason, rpc),
                )
        for real_slot_reason in ("No free fitting slot", "No available high slots"):
            self.assertTrue(
                self.oracle.is_expected_user_error(
                    {"service": "dogmaIM", "method": "TryFit", "args": "([701],)", "error": f"UserError('CustomInfo', {{'info': 'FittingValidationFailed: {real_slot_reason}'}})"},
                    "",
                    ui_state=full_all_ship,
                ),
                real_slot_reason,
            )

        # P2 checks: sticky skills & omitted/empty primary skills_state drop queue fields; zero src_qty fails closed; malformed queue_items fail closed
        full_with_q = {
            "session": {"charid": 42, "shipid": 1001, "stationid": 60003760},
            "skills_state": {
                "trained_skill_levels": {"3300": 2},
                "injected_skill_types": [3300],
                "skill_required_skills": {"3301": {"3300": 3}},
                "queue_loaded": True,
                "queue_len": 1,
                "queue_items": [{"type_id": 3400, "level": 1}],
            },
        }
        sticky = playtester._extract_sticky_skills_snapshot(full_with_q)
        self.assertEqual(sticky["skills_state"].get("trained_skill_levels"), {"3300": 2})
        self.assertNotIn("queue_loaded", sticky["skills_state"])
        self.assertNotIn("queue_items", sticky["skills_state"])
        for empty_primary in (
            {"session": {"charid": 42, "shipid": 1001, "stationid": 60003760}},
            {"session": {"charid": 42, "shipid": 1001, "stationid": 60003760}, "skills_state": {}},
        ):
            m_no_q = playtester._merge_ui_state_snapshots(empty_primary, full_with_q)
            self.assertEqual(m_no_q["skills_state"].get("trained_skill_levels"), {"3300": 2})
            self.assertNotIn("queue_loaded", m_no_q["skills_state"])
            self.assertNotIn("queue_items", m_no_q["skills_state"])
            self.assertFalse(
                self.oracle.is_expected_user_error(
                    {"service": "skillqueue", "method": "AddToEndOfSkillQueue", "args": "(3301, 1)", "error": "UserError('QueueCannotPlaceSkillBeforeRequirements', {})"},
                    "",
                    ui_state=m_no_q,
                )
            )
        # P2 zero source quantity & malformed queue_items fail closed
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "invbroker", "method": "Add", "args": "(701, 1001, 5, 1)", "error": "UserError('NotEnoughCargoSpace', {})"},
                "",
                ui_state={
                    "inventory_state": {
                        "cargo_free_m3": 1.0,
                        "item_metadata_by_id": {"701": {"type_id": 34, "unit_volume_m3": 5.0, "quantity": 0}},
                    }
                },
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "skillqueue", "method": "AddToEndOfSkillQueue", "args": "(3301, 1)", "error": "UserError('QueueCannotPlaceSkillBeforeRequirements', {})"},
                "",
                ui_state={
                    "skills_state": {
                        "trained_skill_levels": {"3300": 2},
                        "skill_required_skills": {"3301": {"3300": 3}},
                        "queue_loaded": True,
                        "queue_len": 1,
                        "queue_items": ["malformed"],
                    }
                },
            )
        )

    def test_track3c_r8_review_regressions_bf_t3c_r8_01_and_02(self):
        # BF-T3C-R8-01: explicit warp RPC destination arg blocks action.target target_name backfill too
        warp_grid_with_ball = {
            "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
            "space": {
                "in_space": True,
                "ballpark_ready": True,
                "nearby_balls": [{"item_id": 60003760, "name": "Jita 4-4", "distance_m": 10000.0}],
            },
            "bookmarks_state": {"count": 0, "names": [], "items": [], "truncated": False},
        }
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "michelle", "method": "CmdWarpToStuff", "args": "('bookmark', '   ', 0.0)", "error": "UserError('WarpDestinationGone', {})"},
                "",
                ui_state=warp_grid_with_ball,
                action={"type": "warp_to_bookmark", "target": "GoneSafe"},
            )
        )
        for bad_short_rpc in (
            {"service": "michelle", "method": "CmdWarpToStuff", "args": "('anomaly', 'ABC-123', 0.0)", "error": "UserError('WarpTooShort', {})"},
            {"service": "michelle", "method": "WarpToObject", "args": "('   ', 0.0)", "error": "UserError('WarpTooShort', {})"},
        ):
            self.assertFalse(
                self.oracle.is_expected_user_error(
                    bad_short_rpc,
                    "",
                    ui_state=warp_grid_with_ball,
                    action={"type": "warp_to", "target": "Jita 4-4"},
                ),
                bad_short_rpc,
            )
        # Action-only bookmark warp without warp RPC still resolves action.target when bookmark absent
        self.assertTrue(
            self.oracle.is_expected_user_error(
                "UserError('WarpDestinationGone', {})",
                "",
                ui_state=warp_grid_with_ball,
                action={"type": "warp_to_bookmark", "target": "GoneSafe"},
            )
        )

        # BF-T3C-R8-02: CustomInfo:AccessDenied obeys non-inventory RPC & docked fail-closed guards
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "walletMgr", "method": "GiveCash", "args": "()", "error": "UserError('CustomInfo', {'info': 'AccessDenied: forbidden'})"},
                "",
                ui_state={
                    "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                    "space": {"in_space": True, "ballpark_ready": True, "nearby_balls": []},
                    "inventory_state": {"active_ship_inventory_complete": True, "item_metadata_truncated": False, "item_metadata_by_id": {}},
                },
                action={"type": "give_cash", "target_id": 88002},
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "invbroker", "method": "GetInventoryFromId", "args": "(88002,)", "error": "UserError('CustomInfo', {'info': 'AccessDenied: forbidden'})"},
                "",
                ui_state={
                    "session": {"charid": 42, "shipid": 1001, "stationid": 60003760},
                    "inventory_state": {
                        "hangar_containers_seen": ["StationHangar"],
                        "station_inventory_complete": True,
                        "item_metadata_truncated": False,
                        "item_metadata_by_id": {},
                    },
                },
            )
        )
        # Legitimate space invbroker CustomInfo:AccessDenied on out-of-range container still exempts
        self.assertTrue(
            self.oracle.is_expected_user_error(
                {"service": "invbroker", "method": "GetInventoryFromId", "args": "(88002,)", "error": "UserError('CustomInfo', {'info': 'AccessDenied: out of reach'})"},
                "",
                ui_state={
                    "session": {"charid": 42, "shipid": 1001, "solarsystemid": 30000142},
                    "space": {
                        "in_space": True,
                        "ballpark_ready": True,
                        "nearby_balls": [{"item_id": 88002, "category_id": 2, "group_id": 12, "distance_m": 3000.0}],
                    },
                    "inventory_state": {"active_ship_inventory_complete": True, "item_metadata_truncated": False, "item_metadata_by_id": {}},
                },
            )
        )
        # P2-2: Non-dict queue entry preceding queue_position fails closed rather than shifting indices
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "skillqueue", "method": "AddSkill", "args": "(3301, 1)", "error": "UserError('QueueCannotPlaceSkillBeforeRequirements', {})"},
                "",
                ui_state={
                    "skills_state": {
                        "trained_skill_levels": {"3300": 2},
                        "skill_required_skills": {"3301": {"3300": 3}},
                        "queue_loaded": True,
                        "queue_len": 2,
                        "queue_items": ["malformed", {"type_id": 3300, "level": 3}],
                    }
                },
                action={"type": "queue_skill", "skill_type_id": 3301, "queue_position": 1},
            )
        )


class TestTrack3dStructureAndDeployVerifiers(unittest.TestCase):
    def setUp(self) -> None:
        self.oracle = playtester.PlaytesterBugOracle

    def _assert_verified(self, err_obj, ui_state, *, action=None, expected_key=None) -> dict:
        ok, det = self.oracle.classify_expected_user_error(err_obj, "", ui_state=ui_state, action=action)
        self.assertTrue(ok, f"Expected exemption for {err_obj} with ui_state={ui_state}")
        self.assertIsInstance(det, dict)
        self.assertEqual(det.get("mechanism"), "precondition_verified")
        self.assertTrue(det.get("verified"))
        if expected_key is not None:
            self.assertEqual(det.get("key"), expected_key)
        return det

    def test_cant_deploy_blocked_trade_hub_highsec_and_conflict(self):
        client_err = {"error": "UserError('CantDeployBlocked', {'typeID': 35832})"}
        anchor_action = {"type": "anchor_structure", "item_id": 70001}
        # Positive 1: Client-local CantDeployBlocked in Jita trade hub with deploy action
        self._assert_verified(
            client_err,
            ui_state={
                "session": {"charid": 42, "solarsystemid": 30000142, "shipid": 2002},
                "space": {"in_space": True, "solar_system_id": 30000142, "security_status": 0.9},
                "inventory_state": {"item_metadata_by_id": {"70001": {"type_id": 35832, "group_id": 1657, "category_id": 65, "disallow_in_highsec": False}}},
            },
            action=anchor_action,
            expected_key="CantDeployBlocked",
        )
        # Positive 2: Client-local CantDeployBlocked for highsec-disallowed FLEX structure in Perimeter (0.9)
        self._assert_verified(
            client_err,
            ui_state={
                "session": {"charid": 42, "solarsystemid": 30000144, "shipid": 2002},
                "space": {"in_space": True, "solar_system_id": 30000144, "security_status": 0.9},
                "inventory_state": {"item_metadata_by_id": {"70001": {"type_id": 35841, "group_id": 2017, "category_id": 65, "disallow_in_highsec": True}}},
            },
            action=anchor_action,
            expected_key="CantDeployBlocked",
        )
        # Positive 3: Client-local CantDeployBlocked in Amarr trade hub and client deployment_entity.blocked
        self._assert_verified(
            client_err,
            ui_state={
                "session": {"charid": 42, "solarsystemid": 30002187, "shipid": 2002},
                "space": {"in_space": True, "solar_system_id": 30002187, "security_status": 1.0},
                "inventory_state": {"item_metadata_by_id": {"70001": {"type_id": 35832, "group_id": 1657, "category_id": 65, "disallow_in_highsec": False}}},
            },
            action=anchor_action,
            expected_key="CantDeployBlocked",
        )
        self._assert_verified(
            "UserError('CantDeployBlocked', {})",
            ui_state={
                "session": {"charid": 42, "solarsystemid": 30000140, "shipid": 2002},
                "space": {
                    "in_space": True,
                    "solar_system_id": 30000140,
                    "security_status": 0.65,
                    "deployment_entity": {"is_deploying": True, "type_id": 35832, "blocked": True},
                },
                "inventory_state": {"item_metadata_by_id": {"70001": {"type_id": 35832, "group_id": 1657, "category_id": 65, "disallow_in_highsec": False}}},
            },
            action=anchor_action,
            expected_key="CantDeployBlocked",
        )
        # Negative 1: Regular Astrahus in Maurasi (0.65) fails closed
        self.assertFalse(
            self.oracle.is_expected_user_error(
                client_err,
                "",
                ui_state={
                    "session": {"charid": 42, "solarsystemid": 30000140, "shipid": 2002},
                    "space": {"in_space": True, "solar_system_id": 30000140, "security_status": 0.65},
                    "inventory_state": {"item_metadata_by_id": {"70001": {"type_id": 35832, "group_id": 1657, "category_id": 65, "disallow_in_highsec": False}}},
                },
                action=anchor_action,
            )
        )
        # Negative 2: FLEX in lowsec/nullsec (-0.2) fails closed
        self.assertFalse(
            self.oracle.is_expected_user_error(
                client_err,
                "",
                ui_state={
                    "session": {"charid": 42, "solarsystemid": 30004759, "shipid": 2002},
                    "space": {"in_space": True, "solar_system_id": 30004759, "security_status": -0.2},
                    "inventory_state": {"item_metadata_by_id": {"70001": {"type_id": 35841, "group_id": 2017, "category_id": 65, "disallow_in_highsec": True}}},
                },
                action=anchor_action,
            )
        )
        # Negative 3: Docked or missing state fails closed
        self.assertFalse(self.oracle.is_expected_user_error(client_err, "", ui_state={}, action=anchor_action))
        # BF-1539-T3D-R2-04: Non-deploy item & category 22 mobile deployables in Jita (30000142) MUST fail closed
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "beyonce", "method": "LockTarget", "args": "(9001,)", "error": "UserError('CantDeployBlocked', {'typeID': 34})"},
                "",
                ui_state={
                    "session": {"charid": 42, "solarsystemid": 30000142, "shipid": 2002},
                    "space": {"in_space": True, "solar_system_id": 30000142, "security_status": 0.9},
                    "inventory_state": {"item_metadata_by_id": {"9001": {"type_id": 34, "group_id": 18, "category_id": 4}}},
                },
                action={"type": "lock_target", "type_id": 34, "item_id": 9001},
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "stationSvc", "method": "DeployItem", "args": "(70031,)", "error": "UserError('CantDeployBlocked', {'typeID': 33474})"},
                "",
                ui_state={
                    "session": {"charid": 42, "solarsystemid": 30000142, "shipid": 2002},
                    "space": {"in_space": True, "solar_system_id": 30000142, "security_status": 0.9},
                    "inventory_state": {"item_metadata_by_id": {"70031": {"type_id": 33474, "group_id": 1246, "category_id": 22, "disallow_in_highsec": False}}},
                },
            )
        )
        # BF-1539-T3D-R9-03: Server Anchor/Deploy RPCs returning CantDeployBlocked MUST fail closed (server emits CannotAnchorInHighSec/AnchoringDisallowedInTradeHub/etc.)
        for srv_svc, srv_meth, sys_id, sys_sec, tid, gid, dis_hs in (
            ("structureDeployment", "Anchor", 30000142, 0.9, 35832, 1657, False),
            ("structureDeployment", "Anchor", 30000144, 0.9, 35841, 2017, True),
            ("structureDeployment", "Anchor", 30002187, 1.0, 35832, 1657, False),
            ("posMgr", "AnchorStructure", 30000142, 0.9, 35832, 1657, False),
            ("stationSvc", "LaunchForCorporation", 30000142, 0.9, 35832, 1657, False),
        ):
            self.assertFalse(
                self.oracle.is_expected_user_error(
                    {"service": srv_svc, "method": srv_meth, "args": "(70001,)", "error": f"UserError('CantDeployBlocked', {{'typeID': {tid}}})"},
                    "",
                    ui_state={
                        "session": {"charid": 42, "solarsystemid": sys_id, "shipid": 2002},
                        "space": {"in_space": True, "solar_system_id": sys_id, "security_status": sys_sec},
                        "inventory_state": {"item_metadata_by_id": {"70001": {"type_id": tid, "group_id": gid, "category_id": 65, "disallow_in_highsec": dis_hs}}},
                    },
                    action=anchor_action,
                )
            )

    def test_corporation_too_young_to_anchor(self):
        err = {"service": "structureDeployment", "method": "Anchor", "args": "(70001,)", "error": "UserError('CorporationTooYoungToAnchor', {'days': 7})"}
        # Positive: player corp 2 days old
        self._assert_verified(
            err,
            ui_state={
                "ts": 2000000.0,
                "session": {"charid": 42, "corpid": 98000123, "solarsystemid": 30000144, "shipid": 2002},
                "space": {"in_space": True},
                "corp_state": {"corp_id": 98000123, "is_player_corp": True, "created_unix": 2000000 - 172800},
            },
            expected_key="CorporationTooYoungToAnchor",
        )
        # Negative 1: player corp >= 7 days (604800s) fails closed
        self.assertFalse(
            self.oracle.is_expected_user_error(
                err,
                "",
                ui_state={
                    "ts": 2000000.0,
                    "session": {"charid": 42, "corpid": 98000123, "solarsystemid": 30000144, "shipid": 2002},
                    "space": {"in_space": True},
                    "corp_state": {"corp_id": 98000123, "is_player_corp": True, "corp_age_s": 604800.0},
                },
            )
        )
        # Negative 2: NPC corp fails closed
        self.assertFalse(
            self.oracle.is_expected_user_error(
                err,
                "",
                ui_state={
                    "session": {"charid": 42, "corpid": 1000125, "solarsystemid": 30000144, "shipid": 2002},
                    "space": {"in_space": True},
                    "corp_state": {"corp_id": 1000125, "is_player_corp": False, "corp_age_s": 10.0},
                },
            )
        )

    def test_keepstar_per_system_limit(self):
        err = "UserError('KeepstarPerSystemLimit', {})"
        # Positive: deploying Keepstar (35834) when non-destroyed Keepstar exists in same system
        self._assert_verified(
            err,
            ui_state={
                "session": {"charid": 42, "solarsystemid": 30004759, "shipid": 2002},
                "space": {"in_space": True, "solar_system_id": 30004759},
                "structures_state": {
                    "solar_system_id": 30004759,
                    "xlarge_citadel_ids_in_system": [1001000000001],
                    "structures_by_id": {
                        "1001000000001": {"structure_id": 1001000000001, "type_id": 35834, "group_id": 1657, "solar_system_id": 30004759, "state": "ShieldVulnerable"}
                    },
                },
            },
            action={"type": "anchor_structure", "type_id": 35834},
            expected_key="KeepstarPerSystemLimit",
        )
        # Negative 1: Deploying Astrahus (35832), Fortizar (35833), or Faction Fortizar (47512..47516) with real SDE group_id 1657 fails closed
        for non_xl_tid, r_sz in ((35832, 2), (35833, 3), (47512, 3), (47513, 3), (47514, 3), (47515, 3), (47516, 3)):
            self.assertFalse(
                self.oracle.is_expected_user_error(
                    err,
                    "",
                    ui_state={
                        "session": {"charid": 42, "solarsystemid": 30004759, "shipid": 2002},
                        "space": {"in_space": True, "solar_system_id": 30004759},
                        "inventory_state": {"item_metadata_by_id": {"70002": {"type_id": non_xl_tid, "group_id": 1657, "category_id": 65, "rig_size": r_sz}}},
                        "structures_state": {
                            "solar_system_id": 30004759,
                            "xlarge_citadel_ids_in_system": [1001000000001],
                            "structures_by_id": {
                                "1001000000001": {"structure_id": 1001000000001, "type_id": 35834, "group_id": 1657, "rig_size": 4, "solar_system_id": 30004759, "state": "ShieldVulnerable"}
                            },
                        },
                    },
                    action={"type": "anchor_structure", "item_id": 70002, "type_id": non_xl_tid},
                )
            )
        # Negative 2: Existing citadel is Faction Fortizar (47512) or Astrahus (35832) (group 1657, rigSize != 4) -> Keepstar anchor fails closed
        self.assertFalse(
            self.oracle.is_expected_user_error(
                err,
                "",
                ui_state={
                    "session": {"charid": 42, "solarsystemid": 30004759, "shipid": 2002},
                    "space": {"in_space": True, "solar_system_id": 30004759},
                    "structures_state": {
                        "solar_system_id": 30004759,
                        "xlarge_citadel_ids_in_system": [1001000000009],
                        "structures_by_id": {
                            "1001000000009": {"structure_id": 1001000000009, "type_id": 47512, "group_id": 1657, "rig_size": 3, "solar_system_id": 30004759, "state": "ShieldVulnerable"}
                        },
                    },
                },
                action={"type": "anchor_structure", "type_id": 35834},
            )
        )
        # Positive 2: Existing Keepstar in DeployVulnerable (state_id=116) IS active -> blocks second Keepstar
        self._assert_verified(
            err,
            ui_state={
                "session": {"charid": 42, "solarsystemid": 30004759, "shipid": 2002},
                "space": {"in_space": True, "solar_system_id": 30004759},
                "structures_state": {
                    "solar_system_id": 30004759,
                    "structures_by_id": {
                        "1001000000001": {"structure_id": 1001000000001, "type_id": 35834, "group_id": 1657, "rig_size": 4, "solar_system_id": 30004759, "state": "DeployVulnerable", "state_id": 116}
                    },
                },
            },
            action={"type": "anchor_structure", "type_id": 35834},
            expected_key="KeepstarPerSystemLimit",
        )
        # Negative 3: Existing Keepstar is Destroyed (state_id=0) -> fails closed
        self.assertFalse(
            self.oracle.is_expected_user_error(
                err,
                "",
                ui_state={
                    "session": {"charid": 42, "solarsystemid": 30004759, "shipid": 2002},
                    "space": {"in_space": True, "solar_system_id": 30004759},
                    "structures_state": {
                        "solar_system_id": 30004759,
                        "structures_by_id": {
                            "1001000000001": {"structure_id": 1001000000001, "type_id": 35834, "group_id": 1657, "rig_size": 4, "solar_system_id": 30004759, "state": "Destroyed", "state_id": 0}
                        },
                    },
                },
                action={"type": "anchor_structure", "type_id": 35834},
            )
        )

    def test_too_close_to_structure_or_station_all_variants(self):
        # 1. Ansiblex (35841) near gate (< 100,000 km) via anchor_min_distances
        self._assert_verified(
            {"service": "structureDeployment", "method": "Anchor", "args": "(70010,)", "error": "UserError('TooCloseToStructureOrStation', {})"},
            ui_state={
                "session": {"charid": 42, "solarsystemid": 30004759, "shipid": 2002},
                "inventory_state": {"item_metadata_by_id": {"70010": {"type_id": 35841, "group_id": 2017, "category_id": 65}}},
                "space": {
                    "in_space": True,
                    "deployment_entity": {"is_deploying": True, "type_id": 35841, "anchor_min_distances": {"gate_surface_m": 25000000.0}},
                },
            },
            expected_key="TooCloseToStructureOrStation",
        )
        # 2. FLEX-to-FLEX (35840 near 35841): 700 km >= 500 km fails closed; 300 km < 500 km exempts
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "structureDeployment", "method": "Anchor", "error": "UserError('TooCloseToStructureOrStation', {})"},
                "",
                ui_state={
                    "session": {"charid": 42, "solarsystemid": 30004759, "shipid": 2002},
                    "space": {
                        "in_space": True,
                        "deployment_entity": {"is_deploying": True, "type_id": 35840, "anchor_min_distances": {"structure_center_m": 700000.0, "flex_structure_center_m": 700000.0}},
                    },
                },
            )
        )
        self._assert_verified(
            {"service": "structureDeployment", "method": "Anchor", "error": "UserError('TooCloseToStructureOrStation', {})"},
            ui_state={
                "session": {"charid": 42, "solarsystemid": 30004759, "shipid": 2002},
                "space": {
                    "in_space": True,
                    "deployment_entity": {"is_deploying": True, "type_id": 35840, "anchor_min_distances": {"structure_center_m": 300000.0, "flex_structure_center_m": 300000.0}},
                },
            },
            expected_key="TooCloseToStructureOrStation",
        )
        # 3. Filament (group 4087 / ActivateRandomJumpFilament): exact ship center < 1000 km
        self._assert_verified(
            {"service": "invbroker", "method": "ActivateRandomJumpFilament", "args": "(70020,)", "error": "UserError('TooCloseToStructureOrStation', {})"},
            ui_state={
                "session": {"charid": 42, "solarsystemid": 30004759, "shipid": 2002},
                "space": {"in_space": True, "deployment_min_distances": {"gate_center_m": 990000.0}},
                "inventory_state": {"item_metadata_by_id": {"70020": {"type_id": 54442, "group_id": 4087, "category_id": 91}}},
            },
            expected_key="TooCloseToStructureOrStation",
        )
        # 4. Ship-only fallback without anchor_min_distances fails closed in ambiguous [850..1000] km offset band
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "structureDeployment", "method": "Anchor", "error": "UserError('TooCloseToStructureOrStation', {})"},
                "",
                ui_state={
                    "session": {"charid": 42, "solarsystemid": 30004759, "shipid": 2002},
                    "space": {"in_space": True, "deployment_min_distances": {"station_center_m": 920000.0}},
                },
                action={"type": "anchor_structure", "type_id": 35832},
            )
        )
        # 5. BF-1539-T3D-06: Sun-only celestial_center_m (without groups 7|8|9 celestial_surface_m) fails closed on TooCloseToStructureOrStation
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "structureDeployment", "method": "Anchor", "error": "UserError('TooCloseToStructureOrStation', {})"},
                "",
                ui_state={
                    "session": {"charid": 42, "solarsystemid": 30004759, "shipid": 2002},
                    "space": {
                        "in_space": True,
                        "deployment_min_distances": {"celestial_center_m": 200000.0},
                        "nearby_balls": [{"item_id": 40000001, "group_id": 6, "category_id": 2, "distance_m": 50000.0, "radius_m": 150000.0}],
                    },
                },
                action={"type": "anchor_structure", "type_id": 35832},
            )
        )
        # 6. BF-1539-T3D-06: Mismatched or wrong-kind deployment_entity.anchor_min_distances is never used for filament or mismatched structure type
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "invbroker", "method": "ActivateRandomJumpFilament", "args": "(70020,)", "error": "UserError('TooCloseToStructureOrStation', {})"},
                "",
                ui_state={
                    "session": {"charid": 42, "solarsystemid": 30004759, "shipid": 2002},
                    "space": {
                        "in_space": True,
                        "deployment_min_distances": {"station_center_m": 2000000.0},
                        "deployment_entity": {"is_deploying": True, "type_id": 35832, "anchor_min_distances": {"station_center_m": 100000.0}},
                    },
                    "inventory_state": {"item_metadata_by_id": {"70020": {"type_id": 54442, "group_id": 4087, "category_id": 91}}},
                },
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "structureDeployment", "method": "Anchor", "args": "(70021,)", "error": "UserError('TooCloseToStructureOrStation', {})"},
                "",
                ui_state={
                    "session": {"charid": 42, "solarsystemid": 30004759, "shipid": 2002},
                    "space": {
                        "in_space": True,
                        "deployment_min_distances": {"station_center_m": 2000000.0},
                        "deployment_entity": {"is_deploying": True, "type_id": 35832, "anchor_min_distances": {"station_center_m": 100000.0}},
                    },
                    "inventory_state": {"item_metadata_by_id": {"70021": {"type_id": 35833, "group_id": 1657, "category_id": 65}}},
                },
            )
        )

    def test_deployment_too_close_all_five_deployable_verifiers(self):
        # Scan Inhibitor (group 1275) 75 km gate/station/structure & 100 km same-type
        scan_meta = {"70030": {"type_id": 33477, "group_id": 1275, "category_id": 22}}
        depot_meta = {"70031": {"type_id": 33474, "group_id": 1246, "category_id": 22}}
        siphon_meta = {"70032": {"type_id": 33475, "group_id": 1247, "category_id": 22}}
        mmju_meta = {"70033": {"type_id": 33478, "group_id": 1276, "category_id": 22}}
        non_mmju_meta = {"70034": {"type_id": 43691, "group_id": 1274, "category_id": 22}}

        base_sess = {"charid": 42, "solarsystemid": 30000144, "shipid": 2002}
        # Gate: 65 km exempts for Scan Inhib (75 km) but fails closed for Depot (50 km)
        self._assert_verified(
            {"service": "stationSvc", "method": "DeployItem", "args": "(70030,)", "error": "UserError('DeploymentTooCloseToGate', {})"},
            ui_state={"session": base_sess, "space": {"in_space": True, "deployment_min_distances": {"gate_center_m": 65000.0}}, "inventory_state": {"item_metadata_by_id": scan_meta}},
            expected_key="DeploymentTooCloseToGate",
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "stationSvc", "method": "DeployItem", "args": "(70031,)", "error": "UserError('DeploymentTooCloseToGate', {})"},
                "",
                ui_state={"session": base_sess, "space": {"in_space": True, "deployment_min_distances": {"gate_center_m": 65000.0}}, "inventory_state": {"item_metadata_by_id": depot_meta}},
            )
        )
        # Station: nearby_balls surface-only without radius fails closed (could be huge station center >= 50km); explicit radius passes
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "stationSvc", "method": "DeployItem", "args": "(70031,)", "error": "UserError('DeploymentTooCloseToStation', {})"},
                "",
                ui_state={"session": base_sess, "space": {"in_space": True, "nearby_balls": [{"item_id": 60003760, "category_id": 3, "distance_m": 1000.0}]}, "inventory_state": {"item_metadata_by_id": depot_meta}},
            )
        )
        self._assert_verified(
            {"service": "stationSvc", "method": "DeployItem", "args": "(70031,)", "error": "UserError('DeploymentTooCloseToStation', {})"},
            ui_state={"session": base_sess, "space": {"in_space": True, "nearby_balls": [{"item_id": 60003760, "category_id": 3, "distance_m": 1000.0, "radius_m": 12000.0}]}, "inventory_state": {"item_metadata_by_id": depot_meta}},
            expected_key="DeploymentTooCloseToStation",
        )
        # Structure: Siphon (1247) allows 5 km to refinery (35835) -> 20 km near refinery FAILS CLOSED; 3 km EXEMPTS
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "stationSvc", "method": "DeployItem", "args": "(70032,)", "error": "UserError('DeploymentTooCloseToStructure', {})"},
                "",
                ui_state={"session": base_sess, "space": {"in_space": True, "deployment_min_distances": {"structure_center_m": 20000.0, "refinery_center_m": 20000.0}}, "inventory_state": {"item_metadata_by_id": siphon_meta}},
            )
        )
        self._assert_verified(
            {"service": "stationSvc", "method": "DeployItem", "args": "(70032,)", "error": "UserError('DeploymentTooCloseToStructure', {})"},
            ui_state={"session": base_sess, "space": {"in_space": True, "deployment_min_distances": {"structure_center_m": 3000.0, "refinery_center_m": 3000.0}}, "inventory_state": {"item_metadata_by_id": siphon_meta}},
            expected_key="DeploymentTooCloseToStructure",
        )
        # BF-1539-T3D-06: Depot (1246) near another Depot (1246) FAILS CLOSED on DeploymentTooCloseToStructure; near non-depot MTU (1250) EXEMPTS
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "stationSvc", "method": "DeployItem", "args": "(70031,)", "error": "UserError('DeploymentTooCloseToStructure', {})"},
                "",
                ui_state={"session": base_sess, "space": {"in_space": True, "deployment_min_distances": {"deployable_center_m": 1200.0}, "nearby_balls": [{"item_id": 70999, "group_id": 1246, "category_id": 22, "center_distance_m": 1200.0}]}, "inventory_state": {"item_metadata_by_id": depot_meta}},
            )
        )
        self._assert_verified(
            {"service": "stationSvc", "method": "DeployItem", "args": "(70031,)", "error": "UserError('DeploymentTooCloseToStructure', {})"},
            ui_state={"session": base_sess, "space": {"in_space": True, "deployment_min_distances": {"deployable_center_m": 1200.0, "non_depot_deployable_center_m": 1200.0}}, "inventory_state": {"item_metadata_by_id": depot_meta}},
            expected_key="DeploymentTooCloseToStructure",
        )
        # SameType: MMJU (1276) 6 km threshold exempts; non-MMJU group 1274 fails closed
        self._assert_verified(
            {"service": "stationSvc", "method": "DeployItem", "args": "(70033,)", "error": "UserError('DeploymentTooCloseToSameType', {})"},
            ui_state={"session": base_sess, "space": {"in_space": True, "deployment_min_distances": {"group_min_center_m": {"1276": 4500.0}}}, "inventory_state": {"item_metadata_by_id": mmju_meta}},
            expected_key="DeploymentTooCloseToSameType",
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "stationSvc", "method": "DeployItem", "args": "(70034,)", "error": "UserError('DeploymentTooCloseToSameType', {})"},
                "",
                ui_state={"session": base_sess, "space": {"in_space": True, "deployment_min_distances": {"group_min_center_m": {"1274": 4500.0, "1276": 4500.0}}}, "inventory_state": {"item_metadata_by_id": non_mmju_meta}},
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "stationSvc", "method": "DeployItem", "args": "(70031,)", "error": "UserError('DeploymentTooCloseToSameType', {})"},
                "",
                ui_state={"session": base_sess, "space": {"in_space": True, "deployment_min_distances": {"group_min_center_m": {"1250": 1000.0}}}, "inventory_state": {"item_metadata_by_id": depot_meta}},
            )
        )
        # Celestial: Mobile Depot (1246) < 5 km center; MTU (1276) fails closed
        self._assert_verified(
            {"service": "stationSvc", "method": "DeployItem", "args": "(70031,)", "error": "UserError('DeploymentTooCloseToCelestial', {})"},
            ui_state={"session": base_sess, "space": {"in_space": True, "deployment_min_distances": {"celestial_center_m": 3200.0}}, "inventory_state": {"item_metadata_by_id": depot_meta}},
            expected_key="DeploymentTooCloseToCelestial",
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "stationSvc", "method": "DeployItem", "args": "(70033,)", "error": "UserError('DeploymentTooCloseToCelestial', {})"},
                "",
                ui_state={"session": base_sess, "space": {"in_space": True, "deployment_min_distances": {"celestial_center_m": 3200.0}}, "inventory_state": {"item_metadata_by_id": mmju_meta}},
            )
        )

    def test_structure_operational_dockable_core_and_service_access_with_v24_and_poisoned_dvals(self):
        # 1. Poisoned server dvals MUST be ignored (client RPC targets healthy cored operational structure 1001)
        healthy_state = {
            "session": {"charid": 42, "structureid": 1001000001001},
            "structures_state": {
                "current_structure_id": 1001000001001,
                "dockable_structures_loaded": True,
                "dockable_structure_ids": [1001000001001],
                "structures_by_id": {
                    "1001000001001": {
                        "structure_id": 1001000001001,
                        "type_id": 35832,
                        "group_id": 1657,
                        "state": "ShieldVulnerable",
                        "state_id": 110,
                        "quantum_core_installed": True,
                        "online_services": ["fitting", "repair", "market"],
                        "docking_allowed": True,
                    }
                },
            },
        }
        poisoned_errors = (
            "UserError('StructureNotOperational', {'structure_id': 9999999999999, 'state': 'NoCore'})",
            "UserError('CustomInfo', {'info': \"StructureNotOperational: Structure 9999999999999 is in state 'NoCore' and cannot be controlled\"})",
            "UserError('QuantumCoreRequired', {'structure_id': 9999999999999})",
            "UserError('CannotUseFittingInStructureWithoutDeed', {'structureName': 'Fake'})",
            "UserError('CannotRepairInStructureWithoutDeed', {'structureName': 'Fake'})",
            "UserError('StructureNotDockable', {'structure_id': 9999999999999})",
            "UserError('NotDockable', {})",
            "UserError('StructureServiceAccessDenied', {'structure_id': 9999999999999})",
            "UserError('StructureDockingDenied', {'structureName': 'Fake'})",
            "UserError('StructureServiceUnavailable', {'serviceName': 'Fitting', 'structureName': 'Fake'})",
        )
        for p_err in poisoned_errors:
            self.assertFalse(
                self.oracle.is_expected_user_error(
                    {"service": "structureDocking", "method": "Dock", "args": "(1001000001001,)", "error": p_err},
                    "",
                    ui_state=healthy_state,
                ),
                f"Poisoned server error falsely exempted against healthy state: {p_err}",
            )

        # 1b. BF-1539-T3D-01: Healthy cored structure with V24 market module ONLY (online_services=["market"] or [])
        # MUST fail closed on inherent services (fitting/repair/CharacterCheckService) & installed market; only absent module-backed services (reprocessing) exempt.
        market_only_state = {
            "session": {"charid": 42, "structureid": 1001000001010},
            "structures_state": {
                "current_structure_id": 1001000001010,
                "dockable_structures_loaded": True,
                "dockable_structure_ids": [1001000001010],
                "structures_by_id": {
                    "1001000001010": {
                        "structure_id": 1001000001010,
                        "type_id": 35832,
                        "group_id": 1657,
                        "state": "ShieldVulnerable",
                        "state_id": 110,
                        "quantum_core_installed": True,
                        "online_services": ["market"],
                        "docking_allowed": True,
                    }
                },
            },
            "inventory_state": {"item_metadata_by_id": {"777001": {"category_id": 7}}},
        }
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "invbroker", "method": "MultiAdd", "args": "([777001], 2002, 0)", "error": "UserError('StructureServiceUnavailable', {})"},
                "",
                ui_state=market_only_state,
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error({"service": "repairSvc", "method": "RepairItemsInStructure", "error": "UserError('StructureServiceAccessDenied', {})"}, "", ui_state=market_only_state)
        )
        self.assertFalse(
            self.oracle.is_expected_user_error({"service": "structureSettings", "method": "CharacterCheckService", "args": "(1001000001010, 2)", "error": "UserError('StructureServiceAccessDenied', {})"}, "", ui_state=market_only_state)
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "marketProxy", "method": "PlaceBuyOrder", "args": "(1001000001010, 34, 10.0, 1)", "error": "UserError('StructureServiceUnavailable', {})"},
                "",
                ui_state=market_only_state,
            )
        )
        self._assert_verified(
            {"service": "structureSettings", "method": "CharacterCheckService", "args": "(1001000001010, 4)", "error": "UserError('StructureServiceAccessDenied', {})"},
            market_only_state,
            expected_key="StructureServiceAccessDenied",
        )

        # 2. V24 wire keys verify cleanly when live structure state confirms the blocker
        nocore_state = {
            "session": {"charid": 42, "structureid": 1001000001002, "shipid": 2002},
            "inventory_state": {"item_metadata_by_id": {"777001": {"category_id": 7}}},
            "structures_state": {
                "current_structure_id": 1001000001002,
                "structures_by_id": {
                    "1001000001002": {
                        "structure_id": 1001000001002,
                        "type_id": 35832,
                        "group_id": 1657,
                        "state": "NoCore",
                        "state_id": 101,
                        "quantum_core_installed": False,
                    }
                },
            },
        }
        self._assert_verified(
            {"service": "invbroker", "method": "MultiAdd", "args": "([777001], 2002, 0)", "error": "UserError('CannotUseFittingInStructureWithoutDeed', {'structureName': 'Hub'})"},
            nocore_state,
            expected_key="QuantumCoreRequired",
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "repairSvc", "method": "RepairItemsInStructure", "error": "UserError('CannotRepairInStructureWithoutDeed', {'structureName': 'Hub'})"},
                "",
                ui_state=nocore_state,
            )
        )
        shield_uncored_repair_state = {
            "session": {"charid": 42, "structureid": 1001000001002},
            "structures_state": {
                "current_structure_id": 1001000001002,
                "structures_by_id": {
                    "1001000001002": {
                        "structure_id": 1001000001002,
                        "type_id": 35832,
                        "group_id": 1657,
                        "state": "ShieldVulnerable",
                        "state_id": 110,
                        "quantum_core_installed": False,
                    }
                },
            },
        }
        self._assert_verified(
            {"service": "repairSvc", "method": "RepairItemsInStructure", "error": "UserError('CannotRepairInStructureWithoutDeed', {'structureName': 'Hub'})"},
            shield_uncored_repair_state,
            expected_key="QuantumCoreRequired",
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "marketProxy", "method": "PlaceBuyOrder", "args": "(1001000001002, 34, 10.0, 1)", "error": "UserError('StructureServiceUnavailable', {'serviceName': 'Market'})"},
                "",
                ui_state=nocore_state,
            )
        )
        self._assert_verified(
            {"service": "structureSettings", "method": "CharacterCheckService", "args": "(1001000001002, 4)", "error": "UserError('StructureServiceUnavailable', {'serviceName': 'Market'})"},
            nocore_state,
            expected_key="StructureServiceUnavailable",
        )
        self._assert_verified(
            {"service": "structureControl", "method": "TakeControl", "args": "(1001000001002,)", "error": "UserError('CustomInfo', {'info': \"StructureNotOperational: Structure 1001000001002 is in state 'NoCore' and cannot be controlled\"})"},
            nocore_state,
            expected_key="StructureNotOperational",
        )
        # BF-1539-T3D-04: DropOffItems/CargoDropoff V24 2/3-arg calls: allowed in NoCore & AnchorVulnerable (115), rejected in HullReinforced (113) & DeployVulnerable (116)
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "structureCargoDelivery", "method": "DropOffItems", "args": "([777001], 2002, 1001000001002)", "error": "UserError('StructureNotOperational', {})"},
                "",
                ui_state=nocore_state,
            )
        )
        anchor_vuln_space = {
            "session": {"charid": 42, "solarsystemid": 30004759, "shipid": 2002},
            "space": {"in_space": True},
            "structures_state": {"structures_by_id": {"1001000001011": {"structure_id": 1001000001011, "type_id": 35832, "group_id": 1657, "state": "AnchorVulnerable", "state_id": 115}}},
        }
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "structureCargoDelivery", "method": "DropOffItems", "args": "([777001], 2002, 1001000001011)", "error": "UserError('StructureNotOperational', {})"},
                "",
                ui_state=anchor_vuln_space,
            )
        )
        deploy_vuln_space = {
            "session": {"charid": 42, "solarsystemid": 30004759, "shipid": 2002},
            "space": {"in_space": True, "solar_system_id": 30004759},
            "structures_state": {"structures_by_id": {"1001000001012": {"structure_id": 1001000001012, "type_id": 35832, "group_id": 1657, "solar_system_id": 30004759, "state": "DeployVulnerable", "state_id": 116, "quantum_core_installed": True}}},
        }
        deploy_vuln_docked = {
            **deploy_vuln_space,
            "session": {"charid": 42, "solarsystemid": 30004759, "structureid": 1001000001012, "shipid": 2002},
            "space": {"in_space": False, "solar_system_id": 30004759},
        }
        # BF-1539-T3D-03 / BF-1539-T3D-R11-04 / structure_control_ops.rs: DeployVulnerable (116) rejects TakeControl only when docked in Astrahus (undocked emits NotDockedInStructure) and CargoDropoff/DropOffItems in space, while remaining dockable for Dock
        self.assertFalse(
            self.oracle.is_expected_user_error({"service": "structureControl", "method": "TakeControl", "args": "(1001000001012,)", "error": "UserError('StructureNotOperational', {})"}, "", ui_state=deploy_vuln_space)
        )
        self._assert_verified(
            {"service": "structureControl", "method": "TakeControl", "args": "(1001000001012,)", "error": "UserError('StructureNotOperational', {})"},
            deploy_vuln_docked,
            expected_key="StructureNotOperational",
        )
        self.assertFalse(
            self.oracle.is_expected_user_error({"service": "structureDocking", "method": "Dock", "args": "(1001000001012,)", "error": "UserError('NotDockable', {})"}, "", ui_state=deploy_vuln_space)
        )
        self._assert_verified(
            {"service": "structureCargoDelivery", "method": "DropOffItems", "args": "([777001], 2002, 1001000001012)", "error": "UserError('StructureNotOperational', {})"},
            deploy_vuln_space,
            expected_key="StructureNotOperational",
        )
        # Live wire power_state == 'NotOperational' exempts StructureNotOperational only when docked & state is absent; explicit ShieldVulnerable+cored fails closed
        self._assert_verified(
            {"service": "structureControl", "method": "TakeControl", "args": "(1001000001020,)", "error": "UserError('StructureNotOperational', {})"},
            {
                "session": {"charid": 42, "solarsystemid": 30004759, "structureid": 1001000001020, "shipid": 2002},
                "space": {"in_space": False},
                "structures_state": {"structures_by_id": {"1001000001020": {"structure_id": 1001000001020, "type_id": 35832, "group_id": 1657, "power_state": "NotOperational", "quantum_core_installed": True}}},
            },
            expected_key="StructureNotOperational",
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "structureControl", "method": "TakeControl", "args": "(1001000001020,)", "error": "UserError('StructureNotOperational', {})"},
                "",
                ui_state={
                    "session": {"charid": 42, "solarsystemid": 30004759, "structureid": 1001000001020, "shipid": 2002},
                    "space": {"in_space": False},
                    "structures_state": {"structures_by_id": {"1001000001020": {"structure_id": 1001000001020, "type_id": 35832, "group_id": 1657, "state": "ShieldVulnerable", "state_id": 110, "power_state": "NotOperational", "quantum_core_installed": True}}},
                },
            )
        )
        # BF-1539-T3D-R2-01: Numeric-only state_id: 0 (omitting "state") MUST preserve 0 (Destroyed) across Keepstar, Dockable, Operational/CargoDropoff, and ServiceAccessDenied
        destroyed_num_state = {
            "session": {"charid": 42, "solarsystemid": 30004759, "shipid": 2002},
            "space": {"in_space": True, "solar_system_id": 30004759},
            "structures_state": {
                "solar_system_id": 30004759,
                "dockable_structures_loaded": True,
                "dockable_structure_ids": [],
                "structures_by_id": {"1001000001030": {"structure_id": 1001000001030, "type_id": 35834, "group_id": 1657, "rig_size": 4, "solar_system_id": 30004759, "state_id": 0, "docking_allowed": False}},
            },
        }
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "structureDeployment", "method": "Anchor", "error": "UserError('KeepstarPerSystemLimit', {})"},
                "",
                ui_state=destroyed_num_state,
                action={"type": "anchor_structure", "type_id": 35834},
            )
        )
        for bad_call in (
            {"service": "structureDocking", "method": "Dock", "args": "(1001000001030,)", "error": "UserError('NotDockable', {})"},
            {"service": "structureCargo", "method": "CargoDropoff", "args": "(1001000001030, [777001])", "error": "UserError('StructureNotOperational', {})"},
            {"service": "structureDocking", "method": "Dock", "args": "(1001000001030,)", "error": "UserError('StructureServiceAccessDenied', {})"},
        ):
            self.assertFalse(
                self.oracle.is_expected_user_error(bad_call, "", ui_state=destroyed_num_state),
                f"Destroyed structure should fail closed for {bad_call['method']} {bad_call['error']}",
            )
        # BF-1539-T3D-R2-02: Stale deployment_entity NEVER overrides explicit Anchor(typeID), action.type_id, or unindexed item_id >= 1_000_000
        stale_keepstar_ent = {"is_deploying": True, "type_id": 35834, "anchor_min_distances": {"station_center_m": 100000.0}}
        keepstar_present_state = {
            "session": {"charid": 42, "solarsystemid": 30004759, "shipid": 2002},
            "space": {"in_space": True, "solar_system_id": 30004759, "deployment_min_distances": {"station_center_m": 2000000.0}, "deployment_entity": stale_keepstar_ent},
            "structures_state": {"solar_system_id": 30004759, "structures_by_id": {"1001000001031": {"structure_id": 1001000001031, "type_id": 35834, "group_id": 1657, "rig_size": 4, "solar_system_id": 30004759, "state": "ShieldVulnerable"}}},
        }
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "structureDeployment", "method": "Anchor", "args": "(35832,)", "error": "UserError('KeepstarPerSystemLimit', {})"},
                "",
                ui_state=keepstar_present_state,
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "structureDeployment", "method": "Anchor", "args": "(1000000999,)", "error": "UserError('KeepstarPerSystemLimit', {})"},
                "",
                ui_state=keepstar_present_state,
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "structureDeployment", "method": "Anchor", "args": "(1000000999,)", "error": "UserError('TooCloseToStructureOrStation', {})"},
                "",
                ui_state=keepstar_present_state,
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "structureDeployment", "method": "Anchor", "error": "UserError('KeepstarPerSystemLimit', {})"},
                "",
                ui_state=keepstar_present_state,
                action={"type": "anchor_structure", "type_id": 35832},
            )
        )
        hull_reinf_space = {
            "session": {"charid": 42, "solarsystemid": 30004759, "shipid": 2002},
            "space": {"in_space": True, "solar_system_id": 30004759},
            "structures_state": {"structures_by_id": {"1001000001013": {"structure_id": 1001000001013, "type_id": 35832, "group_id": 1657, "solar_system_id": 30004759, "state": "HullReinforced", "state_id": 113}}},
        }
        self._assert_verified(
            {"service": "structureCargo", "method": "CargoDropoff", "args": "(1001000001013, [777001])", "error": "UserError('StructureNotOperational', {})"},
            hull_reinf_space,
            expected_key="StructureNotOperational",
        )
        # BF-1539-T3D-05: Abandoned (upkeep_state=3) fails closed on TakeControl/Dock/Market, and exempts ONLY for repair service
        abandoned_state = {
            "session": {"charid": 42, "structureid": 1001000001014},
            "structures_state": {
                "current_structure_id": 1001000001014,
                "dockable_structures_loaded": True,
                "dockable_structure_ids": [1001000001014],
                "structures_by_id": {
                    "1001000001014": {
                        "structure_id": 1001000001014,
                        "type_id": 35832,
                        "group_id": 1657,
                        "state": "ShieldVulnerable",
                        "state_id": 110,
                        "upkeep_state": 3,
                        "power_state": "Abandoned",
                        "quantum_core_installed": True,
                        "online_services": ["market"],
                        "docking_allowed": True,
                    }
                },
            },
        }
        self.assertFalse(
            self.oracle.is_expected_user_error({"service": "structureControl", "method": "TakeControl", "args": "(1001000001014,)", "error": "UserError('StructureNotOperational', {})"}, "", ui_state=abandoned_state)
        )
        self.assertFalse(
            self.oracle.is_expected_user_error({"service": "structureDocking", "method": "Dock", "args": "(1001000001014,)", "error": "UserError('StructureDockingDenied', {})"}, "", ui_state=abandoned_state)
        )
        self.assertFalse(
            self.oracle.is_expected_user_error({"service": "marketProxy", "method": "PlaceBuyOrder", "args": "(1001000001014, 34, 10.0, 1)", "error": "UserError('StructureServiceUnavailable', {})"}, "", ui_state=abandoned_state)
        )
        self._assert_verified(
            {"service": "structureSettings", "method": "CharacterCheckService", "args": "(1001000001014, 8)", "error": "UserError('StructureServiceAccessDenied', {})"},
            abandoned_state,
            expected_key="StructureServiceAccessDenied",
        )
        # V24 NotDockable fails closed on Dock/CmdDock for FLEX (returns StructureDoesNotAllowDocking) even when Anchoring,
        # while verifying DropOffItems on FLEX and Dock on Anchoring dockable Citadels; StructureDockingDenied via dockable_structure_ids miss
        flex_state = {
            "session": {"charid": 42, "solarsystemid": 30004759, "shipid": 2002},
            "space": {"in_space": True, "solar_system_id": 30004759},
            "structures_state": {
                "structures_by_id": {"1001000001003": {"structure_id": 1001000001003, "type_id": 35841, "group_id": 2017, "solar_system_id": 30004759, "state": "ShieldVulnerable"}}
            },
        }
        flex_anchoring_state = {
            **flex_state,
            "structures_state": {
                "structures_by_id": {"1001000001003": {"structure_id": 1001000001003, "type_id": 35841, "group_id": 2017, "solar_system_id": 30004759, "state": "Anchoring", "state_id": 2}}
            },
        }
        for bad_flex_fx in (flex_state, flex_anchoring_state):
            self.assertFalse(
                self.oracle.is_expected_user_error({"service": "structureDocking", "method": "Dock", "args": "(1001000001003,)", "error": "UserError('NotDockable', {})"}, "", ui_state=bad_flex_fx)
            )
        self._assert_verified({"service": "structureCargoDelivery", "method": "DropOffItems", "args": "([777001], 2002, 1001000001003)", "error": "UserError('NotDockable', {})"}, flex_state, expected_key="StructureNotDockable")
        astrahus_anchoring_state = {
            "session": {"charid": 42, "solarsystemid": 30004759, "shipid": 2002},
            "space": {"in_space": True, "solar_system_id": 30004759},
            "structures_state": {
                "structures_by_id": {"1001000001005": {"structure_id": 1001000001005, "type_id": 35832, "group_id": 1657, "solar_system_id": 30004759, "state": "Anchoring", "state_id": 2}}
            },
        }
        self._assert_verified({"service": "structureDocking", "method": "Dock", "args": "(1001000001005,)", "error": "UserError('NotDockable', {})"}, astrahus_anchoring_state, expected_key="StructureNotDockable")
        acl_dock_state = {
            "session": {"charid": 42, "solarsystemid": 30004759, "shipid": 2002},
            "space": {"in_space": True, "solar_system_id": 30004759},
            "structures_state": {
                "dockable_structures_loaded": True,
                "dockable_structure_ids": [],
                "structures_by_id": {"1001000001004": {"structure_id": 1001000001004, "type_id": 35832, "group_id": 1657, "solar_system_id": 30004759, "state": "ShieldVulnerable"}},
            },
        }
        self._assert_verified({"service": "structureDocking", "method": "Dock", "args": "(1001000001004,)", "error": "UserError('StructureDockingDenied', {'structureName': 'Priv'})"}, acl_dock_state, expected_key="StructureServiceAccessDenied")
        # NotDockable does NOT exempt merely because ACL docking_allowed is False
        self.assertFalse(
            self.oracle.is_expected_user_error({"service": "structureDocking", "method": "Dock", "args": "(1001000001004,)", "error": "UserError('NotDockable', {})"}, "", ui_state=acl_dock_state)
        )
        # Missing solar_system_id without on-grid/in-space evidence fails closed rather than synthesizing docking_allowed=False
        unknown_sys_state = {
            "session": {"charid": 42, "solarsystemid": 30004759, "shipid": 2002},
            "space": {"in_space": True},
            "structures_state": {
                "dockable_structures_loaded": True,
                "dockable_structure_ids": [],
                "structures_by_id": {"1001000001004": {"structure_id": 1001000001004, "type_id": 35832, "group_id": 1657, "state": "ShieldVulnerable"}},
            },
        }
        self.assertFalse(
            self.oracle.is_expected_user_error({"service": "structureDocking", "method": "Dock", "args": "(1001000001004,)", "error": "UserError('StructureDockingDenied', {'structureName': 'Priv'})"}, "", ui_state=unknown_sys_state)
        )

    def test_merge_ui_state_preserves_pre_confirm_deployment_entity_and_corp_age(self):
        pre = {
            "session": {"charid": 42, "corpid": 98000123, "solarsystemid": 30000144, "shipid": 2002},
            "space": {"in_space": True, "solar_system_id": 30000144, "deployment_entity": {"is_deploying": True, "type_id": 35832, "anchor_min_distances": {"station_center_m": 200000.0}}},
            "corp_state": {"corp_id": 98000123, "is_player_corp": True, "created_unix": 1990000, "corp_age_s": 10000.0},
        }
        post = {
            "session": {"charid": 42, "corpid": 98000123, "solarsystemid": 30000144, "shipid": 2002},
            "space": {"in_space": True, "solar_system_id": 30000144, "deployment_min_distances": {"station_center_m": 910000.0}},
            "corp_state": {"corp_id": 98000123, "is_player_corp": True},
        }
        merged = playtester._merge_ui_state_snapshots(post, pre)
        self.assertIn("deployment_entity", merged["space"])
        self.assertEqual(merged["corp_state"]["corp_age_s"], 10000.0)
        self._assert_verified(
            {"service": "structureDeployment", "method": "Anchor", "error": "UserError('TooCloseToStructureOrStation', {})"},
            merged,
            expected_key="TooCloseToStructureOrStation",
        )

    def test_flex_offsystem_world_coords_and_player_corp_anchor_bounds(self):
        # BF-1539-T3D-R3-01: FLEX & off-system structures fail closed on StructureServiceAccessDenied / Dock even when omitted from dockable_structure_ids
        r3_state = {
            "session": {"charid": 42, "solarsystemid": 30004759, "shipid": 2002},
            "space": {"in_space": True, "solar_system_id": 30004759},
            "structures_state": {
                "solar_system_id": 30004759,
                "dockable_structures_loaded": True,
                "dockable_structure_ids": [1001000001050],
                "structures_by_id": {
                    "1001000001051": {"structure_id": 1001000001051, "type_id": 35841, "group_id": 2017, "solar_system_id": 30004759, "state": "ShieldVulnerable"},
                    "1001000001052": {"structure_id": 1001000001052, "type_id": 35832, "group_id": 1657, "solar_system_id": 30000144, "state": "ShieldVulnerable", "docking_allowed": False},
                },
            },
        }
        self.assertFalse(
            self.oracle.is_expected_user_error({"service": "structureJumpBridgeMgr", "method": "CmdJumpThroughStructureStargate", "args": "(1001000001051,)", "error": "UserError('StructureServiceAccessDenied', {})"}, "", ui_state=r3_state)
        )
        self.assertFalse(
            self.oracle.is_expected_user_error({"service": "structureDocking", "method": "Dock", "args": "(1001000001051,)", "error": "UserError('StructureDockingDenied', {})"}, "", ui_state=r3_state)
        )
        self.assertFalse(
            self.oracle.is_expected_user_error({"service": "structureDocking", "method": "Dock", "args": "(1001000001052,)", "error": "UserError('StructureDockingDenied', {})"}, "", ui_state=r3_state)
        )

        # BF-1539-T3D-R3-02: Untyped stale deployment_entity (omitting type_id) NEVER satisfies dep_matches_type for explicit item/type
        untyped_ent = {"is_deploying": True, "has_conflict": True, "anchor_min_distances": {"station_center_m": 100000.0}}
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "structureDeployment", "method": "Anchor", "args": "(35832,)", "error": "UserError('TooCloseToStructureOrStation', {})"},
                "",
                ui_state={"session": {"charid": 42, "solarsystemid": 30004759, "shipid": 2002}, "space": {"in_space": True, "deployment_min_distances": {"station_center_m": 2000000.0}, "deployment_entity": untyped_ent}},
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "stationSvc", "method": "DeployItem", "args": "(70031,)", "error": "UserError('CantDeployBlocked', {'typeID': 33474})"},
                "",
                ui_state={"session": {"charid": 42, "solarsystemid": 30000142, "shipid": 2002}, "space": {"in_space": True, "solar_system_id": 30000142, "deployment_entity": untyped_ent}, "inventory_state": {"item_metadata_by_id": {"70031": {"type_id": 33474, "group_id": 1246, "category_id": 22}}}},
            )
        )

        # BF-1539-T3D-R3-03: Non-deploy RPCs, Mobile Warp Disruptor (361), cat-22 on TooCloseToStructureOrStation, and Keepstar 840km fallback fail closed
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "beyonce", "method": "LockTarget", "args": "(50001,)", "error": "UserError('DeploymentTooCloseToGate', {})"},
                "",
                ui_state={"session": {"charid": 42, "solarsystemid": 30000144, "shipid": 2002}, "space": {"in_space": True, "deployment_min_distances": {"gate_center_m": 5000.0}}},
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "stationSvc", "method": "DeployItem", "args": "(70035,)", "error": "UserError('DeploymentTooCloseToGate', {})"},
                "",
                ui_state={"session": {"charid": 42, "solarsystemid": 30000144, "shipid": 2002}, "space": {"in_space": True, "deployment_min_distances": {"gate_center_m": 5000.0}}, "inventory_state": {"item_metadata_by_id": {"70035": {"type_id": 26888, "group_id": 361, "category_id": 22}}}},
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "stationSvc", "method": "DeployItem", "args": "(70031,)", "error": "UserError('TooCloseToStructureOrStation', {})"},
                "",
                ui_state={"session": {"charid": 42, "solarsystemid": 30004759, "shipid": 2002}, "space": {"in_space": True, "deployment_min_distances": {"station_center_m": 5000.0}}, "inventory_state": {"item_metadata_by_id": {"70031": {"type_id": 33474, "group_id": 1246, "category_id": 22}}}},
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "structureDeployment", "method": "Anchor", "args": "(35834,)", "error": "UserError('TooCloseToStructureOrStation', {})"},
                "",
                ui_state={"session": {"charid": 42, "solarsystemid": 30004759, "shipid": 2002}, "space": {"in_space": True, "deployment_min_distances": {"station_center_m": 840000.0}}},
            )
        )

        # BF-1539-T3D-R3-05: SetStructureProfile(struct_id, 4) NEVER interprets profileID=4 as reprocessing service
        mkt_state = {
            "session": {"charid": 42, "solarsystemid": 30004759, "shipid": 2002},
            "structures_state": {"structures_by_id": {"1001000001060": {"structure_id": 1001000001060, "type_id": 35832, "group_id": 1657, "solar_system_id": 30004759, "state": "ShieldVulnerable", "online_services": ["market"], "quantum_core_installed": True}}},
        }
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "structureSettings", "method": "SetStructureProfile", "args": "(1001000001060, 4)", "error": "UserError('StructureServiceAccessDenied', {})"},
                "",
                ui_state=mkt_state,
            )
        )

        # P2 checks: player corp range 2_000_000..=2_999_999 vs 99_000_000, and ts - created_unix beats stale corp_age_s
        self._assert_verified(
            {"service": "structureDeployment", "method": "Anchor", "error": "UserError('CorporationTooYoungToAnchor', {})"},
            {"ts": 2000000.0, "session": {"charid": 42, "corpid": 2500001, "solarsystemid": 30000144, "shipid": 2002}, "space": {"in_space": True}, "corp_state": {"corp_id": 2500001, "created_unix": 2000000 - 3600}},
            expected_key="CorporationTooYoungToAnchor",
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "structureDeployment", "method": "Anchor", "error": "UserError('CorporationTooYoungToAnchor', {})"},
                "",
                ui_state={"ts": 2000000.0, "session": {"charid": 42, "corpid": 99000001, "solarsystemid": 30000144, "shipid": 2002}, "space": {"in_space": True}, "corp_state": {"corp_id": 99000001, "corp_age_s": 100.0}},
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "structureDeployment", "method": "Anchor", "error": "UserError('CorporationTooYoungToAnchor', {})"},
                "",
                ui_state={"ts": 2000000.0, "session": {"charid": 42, "corpid": 98000123, "solarsystemid": 30000144, "shipid": 2002}, "space": {"in_space": True}, "corp_state": {"corp_id": 98000123, "created_unix": 2000000 - 700000, "corp_age_s": 100.0}},
            )
        )

    def test_ansiblex_posmgr_system_scoping_and_deploy_proximity_bounds(self):
        # BF-1539-T3D-R4-01: CmdJumpThroughStructureStargate resolves target_id from args[0] and structure_service="jump_bridge" (no selected_item needed)
        jb_acl_state = {
            "session": {"charid": 42, "solarsystemid": 30004759, "shipid": 2002},
            "space": {"in_space": True, "solar_system_id": 30004759},
            "structures_state": {
                "solar_system_id": 30004759,
                "dockable_structures_loaded": True,
                "dockable_structure_ids": [],
                "structures_by_id": {
                    "1001000001051": {"structure_id": 1001000001051, "type_id": 35841, "group_id": 2017, "solar_system_id": 30004759, "state": "ShieldVulnerable", "acl_denied": True},
                    "1001000001053": {"structure_id": 1001000001053, "type_id": 35841, "group_id": 2017, "solar_system_id": 30004759, "state": "NoCore", "state_id": 101, "quantum_core_installed": False},
                },
            },
        }
        for jb_acl_err in ("StructureServiceAccessDenied", "StructureServiceUnavailable"):
            self.assertFalse(
                self.oracle.is_expected_user_error(
                    {"service": "structureJumpBridgeMgr", "method": "CmdJumpThroughStructureStargate", "args": "(1001000001051,)", "error": f"UserError('{jb_acl_err}', {{}})"},
                    "",
                    ui_state=jb_acl_state,
                )
            )
        self._assert_verified(
            {"service": "structureJumpBridgeMgr", "method": "CmdJumpThroughStructureStargate", "args": "(1001000001053,)", "error": "UserError('StructureNotOperational', {})"},
            jb_acl_state,
            expected_key="StructureNotOperational",
        )

        # BF-1539-T3D-R4-02: posMgr.AnchorStructure with unindexed item_id (category_id=None) in Jita fails closed on CantDeployBlocked / TooCloseToStructureOrStation, verifies DeploymentTooCloseToGate
        jita_posmgr_state = {
            "session": {"charid": 42, "solarsystemid": 30000142, "shipid": 2002},
            "space": {
                "in_space": True,
                "solar_system_id": 30000142,
                "deployment_min_distances": {"station_center_m": 50000.0, "gate_center_m": 45000.0},
                "deployment_entity": {"is_deploying": True, "blocked": True},
            },
        }
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "posMgr", "method": "AnchorStructure", "args": "(79999,)", "error": "UserError('CantDeployBlocked', {})"},
                "",
                ui_state=jita_posmgr_state,
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "posMgr", "method": "AnchorStructure", "args": "(79999,)", "error": "UserError('TooCloseToStructureOrStation', {})"},
                "",
                ui_state=jita_posmgr_state,
            )
        )
        self._assert_verified(
            {"service": "posMgr", "method": "AnchorStructure", "args": "(79999,)", "error": "UserError('DeploymentTooCloseToGate', {})"},
            jita_posmgr_state,
            expected_key="DeploymentTooCloseToGate",
        )

        # BF-1539-T3D-R4-03: Missing solar_system_id without in_space/ball_rec fails closed on KeepstarPerSystemLimit and docking_allowed=False
        missing_sys_ks_state = {
            "session": {"charid": 42, "solarsystemid": 30004759, "shipid": 2002},
            "space": {"in_space": True, "solar_system_id": 30004759},
            "structures_state": {
                "xlarge_citadel_ids_in_system": [1001000001070],
                "structures_by_id": {"1001000001070": {"structure_id": 1001000001070, "type_id": 35834, "group_id": 1657, "rig_size": 4, "state": "ShieldVulnerable"}},
            },
        }
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "structureDeployment", "method": "Anchor", "args": "(35834,)", "error": "UserError('KeepstarPerSystemLimit', {})"},
                "",
                ui_state=missing_sys_ks_state,
            )
        )
        in_ball_ks_state = {
            "session": {"charid": 42, "solarsystemid": 30004759, "shipid": 2002},
            "space": {"in_space": True, "solar_system_id": 30004759, "nearby_balls": [{"item_id": 1001000001070, "type_id": 35834, "group_id": 1657, "rig_size": 4, "category_id": 65}]},
        }
        self._assert_verified(
            {"service": "structureDeployment", "method": "Anchor", "args": "(35834,)", "error": "UserError('KeepstarPerSystemLimit', {})"},
            in_ball_ks_state,
            expected_key="KeepstarPerSystemLimit",
        )
        missing_sys_dock_state = {
            "session": {"charid": 42, "solarsystemid": 30004759, "shipid": 2002},
            "space": {"in_space": True, "solar_system_id": 30004759},
            "structures_state": {
                "dockable_structures_loaded": True,
                "dockable_structure_ids": [],
                "structures_by_id": {"1001000001071": {"structure_id": 1001000001071, "type_id": 35832, "group_id": 1657, "state": "ShieldVulnerable", "docking_allowed": False}},
            },
        }
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "structureDocking", "method": "Dock", "args": "(1001000001071,)", "error": "UserError('StructureDockingDenied', {})"},
                "",
                ui_state=missing_sys_dock_state,
            )
        )
        in_ball_dock_state = dict(missing_sys_dock_state)
        in_ball_dock_state["space"] = {"in_space": True, "solar_system_id": 30004759, "nearby_balls": [{"item_id": 1001000001071, "type_id": 35832, "group_id": 1657, "category_id": 65}]}
        self._assert_verified(
            {"service": "structureDocking", "method": "Dock", "args": "(1001000001071,)", "error": "UserError('StructureDockingDenied', {})"},
            in_ball_dock_state,
            expected_key="StructureServiceAccessDenied",
        )

        # P2 #1, #2, #4: _ball_surface_distance_m prefers center_distance_m - radius_m; non-cored types fail closed; medical module-backed service works
        self.assertEqual(self.oracle._ball_surface_distance_m({"center_distance_m": 400000.0, "radius_m": 250000.0, "distance_m": 5000.0}), 150000.0)
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "structureControl", "method": "TakeControl", "args": "(1001000001080,)", "error": "UserError('QuantumCoreRequired', {})"},
                "",
                ui_state={"session": {"charid": 42, "solarsystemid": 30004759}, "structures_state": {"structures_by_id": {"1001000001080": {"structure_id": 1001000001080, "type_id": 32458, "solar_system_id": 30004759, "state": "ShieldVulnerable", "quantum_core_installed": False}}}},
            )
        )
        self._assert_verified(
            {"service": "structureSettings", "method": "CharacterCheckService", "args": "(1001000001081, 6)", "error": "UserError('StructureServiceAccessDenied', {})"},
            {"session": {"charid": 42, "solarsystemid": 30004759}, "structures_state": {"structures_by_id": {"1001000001081": {"structure_id": 1001000001081, "type_id": 35832, "group_id": 1657, "solar_system_id": 30004759, "state": "ShieldVulnerable", "online_services": ["market"], "quantum_core_installed": True}}}},
            expected_key="StructureServiceAccessDenied",
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "structureSettings", "method": "CharacterCheckService", "args": "(1001000001081, 6)", "error": "UserError('StructureServiceAccessDenied', {})"},
                "",
                ui_state={"session": {"charid": 42, "solarsystemid": 30004759}, "structures_state": {"structures_by_id": {"1001000001081": {"structure_id": 1001000001081, "type_id": 35832, "group_id": 1657, "solar_system_id": 30004759, "state": "ShieldVulnerable", "online_services": ["medical"], "quantum_core_installed": True}}}},
            )
        )

    def test_medical_service_equinox_exclusion_and_non_deploy_rpc_guards(self):
        # BF-1539-T3D-R5-01: Wire Standup Cloning Center I (services={10:1} -> online_services=['cloning']) ALSO satisfies SERVICE_MEDICAL (6)
        cloning_wire_state = {
            "session": {"charid": 42, "solarsystemid": 30004759},
            "structures_state": {
                "structures_by_id": {
                    "1001000001090": {
                        "structure_id": 1001000001090,
                        "type_id": 35832,
                        "group_id": 1657,
                        "solar_system_id": 30004759,
                        "state": "ShieldVulnerable",
                        "online_services": ["cloning"],
                        "quantum_core_installed": True,
                    }
                }
            },
        }
        for err_key in ("StructureServiceAccessDenied", "StructureServiceUnavailable"):
            self.assertFalse(
                self.oracle.is_expected_user_error(
                    {"service": "structureSettings", "method": "CharacterCheckService", "args": "(1001000001090, 6)", "error": f"UserError('{err_key}', {{}})"},
                    "",
                    ui_state=cloning_wire_state,
                )
            )

        # BF-1539-T3D-R5-02: Non-dockable Equinox types (32458/81080/85230) omitting group_id never synthesize docking_allowed=False; verify NotDockable & skip core requirement
        for idx, tid in enumerate((32458, 81080, 85230)):
            sid = 1001000002000 + idx
            eq_state = {
                "session": {"charid": 42, "solarsystemid": 30004759, "shipid": 2002},
                "space": {"in_space": True, "solar_system_id": 30004759},
                "structures_state": {
                    "solar_system_id": 30004759,
                    "dockable_structures_loaded": True,
                    "dockable_structure_ids": [],
                    "structures_by_id": {
                        str(sid): {"structure_id": sid, "type_id": tid, "solar_system_id": 30004759, "state": "ShieldVulnerable", "quantum_core_installed": False}
                    },
                },
            }
            self.assertFalse(
                self.oracle.is_expected_user_error(
                    {"service": "structureDocking", "method": "Dock", "args": f"({sid},)", "error": "UserError('StructureDockingDenied', {})"},
                    "",
                    ui_state=eq_state,
                )
            )
            self.assertFalse(
                self.oracle.is_expected_user_error(
                    {"service": "structureControl", "method": "TakeControl", "args": f"({sid},)", "error": "UserError('QuantumCoreRequired', {})"},
                    "",
                    ui_state=eq_state,
                )
            )
            self.assertFalse(
                self.oracle.is_expected_user_error(
                    {"service": "structureDocking", "method": "Dock", "args": f"({sid},)", "error": "UserError('NotDockable', {})"},
                    "",
                    ui_state=eq_state,
                )
            )

        # BF-1539-T3D-R5-03: LockTarget (without action.item_id), CmdStop, and invbroker.Add/MultiAdd fail closed even when deployment_entity/category_id look deployable
        non_deploy_state = {
            "ts": 2000000.0,
            "session": {"charid": 42, "corpid": 98000123, "solarsystemid": 30000142, "shipid": 2002},
            "corp_state": {"corp_id": 98000123, "is_player_corp": True, "created_unix": 2000000 - 3600},
            "space": {
                "in_space": True,
                "solar_system_id": 30000142,
                "security_status": 0.9,
                "deployment_min_distances": {"station_center_m": 10000.0, "gate_center_m": 10000.0},
                "deployment_entity": {"is_deploying": True, "blocked": True, "type_id": 35834, "anchor_min_distances": {"station_center_m": 100000.0}},
            },
            "structures_state": {
                "solar_system_id": 30000142,
                "structures_by_id": {"1001000001001": {"structure_id": 1001000001001, "type_id": 35834, "group_id": 1657, "rig_size": 4, "solar_system_id": 30000142, "state": "ShieldVulnerable"}},
            },
            "inventory_state": {
                "item_metadata_by_id": {
                    "70001": {"type_id": 35834, "group_id": 1657, "category_id": 65, "rig_size": 4, "disallow_in_highsec": True},
                    "70031": {"type_id": 33474, "group_id": 1246, "category_id": 22},
                }
            },
        }
        non_deploy_calls = (
            ("beyonce", "LockTarget", "(50001,)", ("CantDeployBlocked", "TooCloseToStructureOrStation", "CorporationTooYoungToAnchor", "KeepstarPerSystemLimit")),
            ("beyonce", "CmdStop", "()", ("CantDeployBlocked", "TooCloseToStructureOrStation", "CorporationTooYoungToAnchor", "KeepstarPerSystemLimit")),
            ("invbroker", "Add", "(70001, 2002, 5)", ("CantDeployBlocked", "TooCloseToStructureOrStation", "CorporationTooYoungToAnchor", "KeepstarPerSystemLimit")),
            ("invbroker", "MultiAdd", "([70031], 2002, 5)", ("CantDeployBlocked", "DeploymentTooCloseToGate")),
        )
        for svc, meth, args_s, errs in non_deploy_calls:
            for e_key in errs:
                self.assertFalse(
                    self.oracle.is_expected_user_error(
                        {"service": svc, "method": meth, "args": args_s, "error": f"UserError('{e_key}', {{}})"},
                        "",
                        ui_state=non_deploy_state,
                    ),
                    f"{svc}.{meth} falsely exempted {e_key}",
                )

        # P2 #2: Wire inSpace=True without solar_system_id or on_grid_ball/nearby_balls never acts as same-system proof
        wire_in_space_nosys = {
            "session": {"charid": 42, "solarsystemid": 30004759, "shipid": 2002},
            "space": {"in_space": True, "solar_system_id": 30004759},
            "structures_state": {
                "solar_system_id": 30004759,
                "dockable_structures_loaded": True,
                "dockable_structure_ids": [],
                "structures_by_id": {
                    "1001000003001": {"structure_id": 1001000003001, "type_id": 35834, "group_id": 1657, "rig_size": 4, "in_space": True, "docking_allowed": False, "state": "ShieldVulnerable"}
                },
            },
        }
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "structureDocking", "method": "Dock", "args": "(1001000003001,)", "error": "UserError('StructureDockingDenied', {})"},
                "",
                ui_state=wire_in_space_nosys,
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "structureDeployment", "method": "Anchor", "args": "(35834,)", "error": "UserError('KeepstarPerSystemLimit', {})"},
                "",
                ui_state=wire_in_space_nosys,
            )
        )

    def test_dockable_category_service_gates_and_launch_for_corp_exclusions(self):
        # BF-1539-T3D-R6-01: Non-cat-65 nearby_balls (NPC station / Stargate) fail closed when dockable_structures_loaded=True
        non_struct_ball_state = {
            "session": {"charid": 42, "solarsystemid": 30000142, "shipid": 2002},
            "space": {
                "in_space": True,
                "solar_system_id": 30000142,
                "nearby_balls": [
                    {"item_id": 60003760, "type_id": 57, "group_id": 15, "category_id": 3, "solar_system_id": 30000142},
                    {"item_id": 50001, "type_id": 16, "group_id": 10, "category_id": 2, "solar_system_id": 30000142},
                ],
            },
            "structures_state": {"solar_system_id": 30000142, "dockable_structures_loaded": True, "dockable_structure_ids": []},
        }
        for svc, meth, obj_id in (("stationSvc", "Dock", 60003760), ("beyonce", "CmdStargateJump", 50001)):
            for e_key in ("StructureDockingDenied", "StructureServiceAccessDenied", "StructureServiceUnavailable"):
                self.assertFalse(
                    self.oracle.is_expected_user_error(
                        {"service": svc, "method": meth, "args": f"({obj_id},)", "error": f"UserError('{e_key}', {{}})"},
                        "",
                        ui_state=non_struct_ball_state,
                    ),
                    f"{svc}.{meth}({obj_id}) falsely exempted {e_key}",
                )

        # BF-1539-T3D-R6-02: Non-docking RPCs on undockable-ACL Citadel fail closed even with dockable_structures_loaded=True & selected_item
        acl_citadel_state = {
            "session": {"charid": 42, "solarsystemid": 30004759, "shipid": 2002},
            "space": {
                "in_space": True,
                "solar_system_id": 30004759,
                "selected_item": {"item_id": 1001000001095, "type_id": 35832, "group_id": 1657, "category_id": 65},
            },
            "structures_state": {
                "solar_system_id": 30004759,
                "dockable_structures_loaded": True,
                "dockable_structure_ids": [],
                "structures_by_id": {
                    "1001000001095": {
                        "structure_id": 1001000001095,
                        "type_id": 35832,
                        "group_id": 1657,
                        "solar_system_id": 30004759,
                        "state": "ShieldVulnerable",
                        "online_services": ["market"],
                        "quantum_core_installed": True,
                    }
                },
            },
        }
        self._assert_verified(
            {"service": "structureDocking", "method": "Dock", "args": "(1001000001095,)", "error": "UserError('StructureDockingDenied', {})"},
            acl_citadel_state,
            expected_key="StructureServiceAccessDenied",
        )
        for svc, meth, args_s in (
            ("structureSettings", "SetStructureProfile", "(1001000001095, 4)"),
            ("structureControl", "TakeControl", "(1001000001095,)"),
            ("structureCargoDelivery", "DropOffItems", "([777001], 2002, 1001000001095)"),
            ("beyonce", "LockTarget", "(1001000001095,)"),
            ("beyonce", "CmdStop", "()"),
        ):
            for e_key in ("StructureServiceAccessDenied", "StructureServiceUnavailable"):
                self.assertFalse(
                    self.oracle.is_expected_user_error(
                        {"service": svc, "method": meth, "args": args_s, "error": f"UserError('{e_key}', {{}})"},
                        "",
                        ui_state=acl_citadel_state,
                    ),
                    f"{svc}.{meth} falsely exempted {e_key} on undockable-ACL citadel",
                )

        # BF-1539-T3D-R6-03: Dock/AddCore/LockTarget on NoCore Citadel and Jump/TakeControl/LockTarget/CmdStop on FLEX fail closed
        r6_core_and_flex_state = {
            "session": {"charid": 42, "solarsystemid": 30004759, "shipid": 2002},
            "space": {
                "in_space": True,
                "solar_system_id": 30004759,
                "selected_item": {"item_id": 1001000001097, "type_id": 35841, "group_id": 2017, "category_id": 65},
            },
            "structures_state": {
                "solar_system_id": 30004759,
                "structures_by_id": {
                    "1001000001096": {"structure_id": 1001000001096, "type_id": 35832, "group_id": 1657, "solar_system_id": 30004759, "state": "NoCore", "state_id": 101, "quantum_core_installed": False},
                    "1001000001097": {"structure_id": 1001000001097, "type_id": 35841, "group_id": 2017, "solar_system_id": 30004759, "state": "ShieldVulnerable", "quantum_core_installed": True},
                },
            },
        }
        for svc, meth in (("structureDocking", "Dock"), ("structureDeployment", "AddStructureQuantumCore"), ("beyonce", "LockTarget")):
            for e_key in ("QuantumCoreRequired", "StructureNotOperational", "StructureServiceUnavailable"):
                self.assertFalse(
                    self.oracle.is_expected_user_error(
                        {"service": svc, "method": meth, "args": "(1001000001096,)", "error": f"UserError('{e_key}', {{}})"},
                        "",
                        ui_state=r6_core_and_flex_state,
                    )
                )
        for svc, meth, args_s in (
            ("structureJumpBridgeMgr", "CmdJumpThroughStructureStargate", "(1001000001097,)"),
            ("structureControl", "TakeControl", "(1001000001097,)"),
            ("beyonce", "LockTarget", "(1001000001097,)"),
            ("beyonce", "CmdStop", "()"),
        ):
            self.assertFalse(
                self.oracle.is_expected_user_error(
                    {"service": svc, "method": meth, "args": args_s, "error": "UserError('NotDockable', {})"},
                    "",
                    ui_state=r6_core_and_flex_state,
                )
            )

        # BF-1539-T3D-R6-04: LaunchForCorporation extracts item_id properly & respects group_id=361 / cat-22 Jita / mobile proximity
        launch_state = {
            "session": {"charid": 42, "solarsystemid": 30000142, "shipid": 2002},
            "space": {
                "in_space": True,
                "solar_system_id": 30000142,
                "deployment_min_distances": {"gate_center_m": 30000.0},
                "deployment_entity": {"is_deploying": True, "blocked": True},
            },
            "inventory_state": {
                "item_metadata_by_id": {
                    "70031": {"type_id": 33474, "group_id": 1246, "category_id": 22},
                    "70035": {"type_id": 26888, "group_id": 361, "category_id": 22},
                }
            },
        }
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "stationSvc", "method": "LaunchForCorporation", "args": "(70035,)", "error": "UserError('DeploymentTooCloseToGate', {})"},
                "",
                ui_state=launch_state,
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "stationSvc", "method": "LaunchForCorporation", "args": "(70031,)", "error": "UserError('CantDeployBlocked', {})"},
                "",
                ui_state=launch_state,
            )
        )
        self._assert_verified(
            {"service": "stationSvc", "method": "LaunchForCorporation", "args": "([70031],)", "error": "UserError('DeploymentTooCloseToGate', {})"},
            launch_state,
            expected_key="DeploymentTooCloseToGate",
        )

        # R6 P2 checks: ego_radius_m fallback in _ball_center_distance_m + action-only anchor requirement on corp-age/Keepstar
        self.assertEqual(self.oracle._ball_center_distance_m({"distance_m": 49500.0, "radius_m": 1000.0}, ego_radius_m=800.0), 51300.0)
        self.assertFalse(
            self.oracle.is_expected_user_error(
                "UserError('CorporationTooYoungToAnchor', {})",
                "",
                ui_state={"ts": 2000000.0, "session": {"charid": 42, "corpid": 98000123, "solarsystemid": 30000144, "shipid": 2002}, "space": {"in_space": True}, "corp_state": {"corp_id": 98000123, "created_unix": 2000000 - 3600}},
                action={"type": "lock_target"},
            )
        )

    def test_structure_op_allowlists_undock_exclusion_and_untyped_dockable(self):
        # BF-1539-T3D-R7-01: StructureDockingDenied on non-docking RPCs & structureDocking.Undock/stationSvc.Undock when docking ACL revoked
        docked_acl_state = {
            "session": {"charid": 42, "solarsystemid": 30004759, "structureid": 1001000001095, "shipid": 2002},
            "structures_state": {
                "current_structure_id": 1001000001095,
                "solar_system_id": 30004759,
                "dockable_structures_loaded": True,
                "dockable_structure_ids": [],
                "structures_by_id": {
                    "1001000001095": {
                        "structure_id": 1001000001095,
                        "type_id": 35832,
                        "group_id": 1657,
                        "solar_system_id": 30004759,
                        "state": "ShieldVulnerable",
                        "acl_denied": True,
                        "docking_allowed": False,
                        "quantum_core_installed": True,
                    }
                },
            },
        }
        for svc, meth, args_s in (
            ("structureSettings", "SetStructureProfile", "(1001000001095, 4)"),
            ("structureCargoDelivery", "DropOffItems", "([777001], 2002, 1001000001095)"),
            ("stationSvc", "Undock", "()"),
            ("structureDocking", "Undock", "()"),
        ):
            for e_key in ("StructureDockingDenied", "StructureServiceAccessDenied", "StructureServiceUnavailable"):
                self.assertFalse(
                    self.oracle.is_expected_user_error(
                        {"service": svc, "method": meth, "args": args_s, "error": f"UserError('{e_key}', {{}})"},
                        "",
                        ui_state=docked_acl_state,
                    ),
                    f"{svc}.{meth} falsely exempted {e_key}",
                )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "structureControl", "method": "TakeControl", "args": "(1001000001095,)", "error": "UserError('StructureDockingDenied', {})"},
                "",
                ui_state=docked_acl_state,
            )
        )
        dock_only_acl_state = dict(docked_acl_state)
        dock_only_acl_state["structures_state"] = {
            "current_structure_id": 1001000001095,
            "solar_system_id": 30004759,
            "dockable_structures_loaded": True,
            "dockable_structure_ids": [],
            "structures_by_id": {
                "1001000001095": {
                    "structure_id": 1001000001095,
                    "type_id": 35832,
                    "group_id": 1657,
                    "solar_system_id": 30004759,
                    "state": "ShieldVulnerable",
                    "docking_allowed": False,
                    "quantum_core_installed": True,
                }
            },
        }
        for e_key in ("StructureDockingDenied", "StructureServiceAccessDenied", "StructureServiceUnavailable"):
            self.assertFalse(
                self.oracle.is_expected_user_error(
                    {"service": "structureControl", "method": "TakeControl", "args": "(1001000001095,)", "error": f"UserError('{e_key}', {{}})"},
                    "",
                    ui_state=dock_only_acl_state,
                )
            )

        # BF-1539-T3D-R7-02: DropOffItems on NoCore, unrelated docked/space RPCs on NoCore+acl_denied, and Fitting/Repair deed cross-check
        docked_nocore_acl_state = {
            "session": {"charid": 42, "solarsystemid": 30004759, "structureid": 1001000001002, "shipid": 2002},
            "space": {"in_space": False},
            "structures_state": {
                "current_structure_id": 1001000001002,
                "solar_system_id": 30004759,
                "structures_by_id": {
                    "1001000001002": {
                        "structure_id": 1001000001002,
                        "type_id": 35832,
                        "group_id": 1657,
                        "solar_system_id": 30004759,
                        "state": "NoCore",
                        "state_id": 101,
                        "quantum_core_installed": False,
                        "acl_denied": True,
                    }
                },
            },
        }
        for e_key in ("QuantumCoreRequired", "StructureServiceUnavailable", "StructureNotOperational"):
            self.assertFalse(
                self.oracle.is_expected_user_error(
                    {"service": "structureCargoDelivery", "method": "DropOffItems", "args": "([777001], 2002, 1001000001002)", "error": f"UserError('{e_key}', {{}})"},
                    "",
                    ui_state=docked_nocore_acl_state,
                )
            )
        unrelated_docked_calls = (
            ("account", "GetCashBalance", "()"),
            ("skillMgr2", "SaveSkillQueue", "([])"),
            ("mailMgr", "SendMail", "([42], 'hi', 'body')"),
            ("invbroker", "List", "()"),
            ("structureDeployment", "Unanchor", "(1001000001002,)"),
            ("structureDeployment", "RenameStructure", "(1001000001002, 'New')"),
            ("structureSettings", "SetStructureProfile", "(1001000001002, 1)"),
            ("structureAssetSafety", "MoveAllAssets", "(1001000001002,)"),
            ("beyonce", "CmdApproach", "(50001,)"),
            ("beyonce", "CmdKeepAtRange", "(50001, 5000)"),
        )
        for svc, meth, args_s in unrelated_docked_calls:
            for e_key in (
                "QuantumCoreRequired",
                "CannotUseFittingInStructureWithoutDeed",
                "CannotRepairInStructureWithoutDeed",
                "StructureNotOperational",
                "StructureServiceUnavailable",
                "StructureServiceAccessDenied",
            ):
                self.assertFalse(
                    self.oracle.is_expected_user_error(
                        {"service": svc, "method": meth, "args": args_s, "error": f"UserError('{e_key}', {{}})"},
                        "",
                        ui_state=docked_nocore_acl_state,
                    ),
                    f"{svc}.{meth} falsely exempted {e_key} in NoCore+acl_denied state",
                )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "repairSvc", "method": "RepairItemsInStructure", "args": "([777001],)", "error": "UserError('CannotUseFittingInStructureWithoutDeed', {})"},
                "",
                ui_state=docked_nocore_acl_state,
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "invbroker", "method": "MultiAdd", "args": "([777002], 2002, 0)", "error": "UserError('CannotRepairInStructureWithoutDeed', {})"},
                "",
                ui_state={**docked_nocore_acl_state, "inventory_state": {"item_metadata_by_id": {"777002": {"category_id": 7}}}},
            )
        )

        # BF-1539-T3D-R7-04: Untyped NPC station nearby_ball & InterBus 4318 / unknown-type structure fail closed; real dockable wire types without group_id verify ACL denial
        untyped_and_unknown_state = {
            "session": {"charid": 42, "solarsystemid": 30000142, "shipid": 2002},
            "space": {
                "in_space": True,
                "solar_system_id": 30000142,
                "nearby_balls": [{"item_id": 60003760, "distance_m": 1000.0}],
            },
            "structures_state": {
                "solar_system_id": 30000142,
                "dockable_structures_loaded": True,
                "dockable_structure_ids": [],
                "structures_by_id": {
                    "1001000004001": {"structure_id": 1001000004001, "type_id": 4318, "solar_system_id": 30000142, "state": "ShieldVulnerable"},
                    "1001000004002": {"structure_id": 1001000004002, "type_id": 999999, "solar_system_id": 30000142, "state": "ShieldVulnerable"},
                    "1001000004003": {"structure_id": 1001000004003, "solar_system_id": 30000142, "state": "ShieldVulnerable"},
                    "1001000004004": {"structure_id": 1001000004004, "type_id": 79172, "solar_system_id": 30000142, "state": "ShieldVulnerable"},
                },
            },
        }
        for bad_svc, bad_id in (("stationSvc", 60003760), ("structureDocking", 1001000004001), ("structureDocking", 1001000004002), ("structureDocking", 1001000004003)):
            for e_key in ("StructureDockingDenied", "StructureServiceAccessDenied", "StructureServiceUnavailable"):
                self.assertFalse(
                    self.oracle.is_expected_user_error(
                        {"service": bad_svc, "method": "Dock", "args": f"({bad_id},)", "error": f"UserError('{e_key}', {{}})"},
                        "",
                        ui_state=untyped_and_unknown_state,
                    ),
                    f"Fail-open on untyped/non-dockable {bad_id}",
                )
        self._assert_verified(
            {"service": "structureDocking", "method": "Dock", "args": "(1001000004004,)", "error": "UserError('StructureDockingDenied', {})"},
            untyped_and_unknown_state,
            expected_key="StructureServiceAccessDenied",
        )

        # R7 P2 checks: filament scan_balls respects ego_radius_m, non-Upwell ship Anchor in Jita fails closed on CantDeployBlocked, and cat-22 Anchor verifies DeploymentTooCloseToGate
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "invbroker", "method": "ActivateRandomJumpFilament", "args": "(70020,)", "error": "UserError('TooCloseToStructureOrStation', {})"},
                "",
                ui_state={
                    "session": {"charid": 42, "solarsystemid": 30004759, "shipid": 2002},
                    "space": {
                        "in_space": True,
                        "ego": {"radius_m": 5000.0},
                        "nearby_balls": [{"item_id": 60003760, "category_id": 3, "distance_m": 996000.0, "radius_m": 1000.0}],
                    },
                    "inventory_state": {"item_metadata_by_id": {"70020": {"type_id": 54442, "group_id": 4087, "category_id": 91}}},
                },
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "structureDeployment", "method": "Anchor", "args": "(70050,)", "error": "UserError('CantDeployBlocked', {})"},
                "",
                ui_state={
                    "session": {"charid": 42, "solarsystemid": 30000142, "shipid": 2002},
                    "space": {"in_space": True, "solar_system_id": 30000142, "security_status": 0.9},
                    "inventory_state": {"item_metadata_by_id": {"70050": {"type_id": 587, "group_id": 25, "category_id": 6}}},
                },
            )
        )
        self._assert_verified(
            {"service": "structureDeployment", "method": "Anchor", "args": "(70031,)", "error": "UserError('DeploymentTooCloseToGate', {})"},
            ui_state={
                "session": {"charid": 42, "solarsystemid": 30000144, "shipid": 2002},
                "space": {"in_space": True, "deployment_min_distances": {"gate_center_m": 30000.0}},
                "inventory_state": {"item_metadata_by_id": {"70031": {"type_id": 33474, "group_id": 1246, "category_id": 22}}},
            },
            expected_key="DeploymentTooCloseToGate",
        )

    def test_service_unavailable_destroyed_fitting_repair_and_unrent_office_guards(self):
        def _docked_state(
            state_name,
            state_id,
            *,
            type_id=35832,
            group_id=1657,
            quantum_core_installed=False,
            power_state="low_power",
            acl_denied=False,
            online_services=None,
        ):
            st_rec = {
                "structure_id": 1001000005001,
                "type_id": type_id,
                "group_id": group_id,
                "solar_system_id": 30004759,
                "state": state_name,
                "state_id": state_id,
                "quantum_core_installed": quantum_core_installed,
                "power_state": power_state,
                "acl_denied": acl_denied,
                "docking_allowed": not acl_denied,
                "denied_services": ["offices", "docking", "fitting", "repair"] if acl_denied else [],
            }
            if online_services is not None:
                st_rec["online_services"] = list(online_services)
            return {
                "session": {"charid": 42, "solarsystemid": 30004759, "structureid": 1001000005001, "shipid": 2002},
                "space": {"in_space": False, "solar_system_id": 30004759},
                "inventory_state": {
                    "item_metadata_by_id": {
                        "70002": {"type_id": 2488, "category_id": 7},
                        "70003": {"type_id": 35894, "group_id": 1321, "category_id": 66},
                    }
                },
                "structures_state": {
                    "solar_system_id": 30004759,
                    "dockable_structures_loaded": True,
                    "structures_by_id": {"1001000005001": st_rec},
                },
            }

        shield_uncored = _docked_state("ShieldVulnerable", 110, quantum_core_installed=False)
        shield_cored_acl_denied = _docked_state("ShieldVulnerable", 110, quantum_core_installed=True, acl_denied=True)
        fortizar_cored_acl_denied = _docked_state(
            "ShieldVulnerable",
            110,
            type_id=35833,
            quantum_core_installed=True,
            acl_denied=True,
            online_services=["market", "industry"],
        )
        nocore_state = _docked_state("NoCore", 101, quantum_core_installed=False, acl_denied=True)
        onlining_state = _docked_state("Onlining", 102, quantum_core_installed=False)
        anchoring_state = _docked_state("Anchoring", 2, quantum_core_installed=False, acl_denied=True)
        unanchored_state = _docked_state("Unanchored", 1, quantum_core_installed=False)
        anchor_vuln_state = _docked_state("AnchorVulnerable", 115, quantum_core_installed=False)
        destroyed_state = _docked_state("Destroyed", 0, quantum_core_installed=False, acl_denied=True)
        shield_not_op_power = _docked_state("ShieldVulnerable", 110, quantum_core_installed=True, power_state="not_operational")

        # StructureServiceUnavailable rejects ship fitting, repair, control, offices, clone-bay, and jump-bridge across states
        for state_fx in (shield_uncored, shield_cored_acl_denied, nocore_state, anchoring_state):
            for call in (
                {"service": "repairSvc", "method": "RepairItemsInStructure", "args": "([70001],)", "error": "UserError('StructureServiceUnavailable', {})"},
                {"service": "invbroker", "method": "Add", "args": "(70002, 2002, 27)", "error": "UserError('StructureServiceUnavailable', {})"},
                {"service": "invbroker", "method": "MultiAdd", "args": "([70002], 2002, 27)", "error": "UserError('StructureServiceUnavailable', {})"},
                {"service": "dogmaIM", "method": "SetModuleOnline", "args": "(2002, 80001)", "error": "UserError('StructureServiceUnavailable', {})"},
                {"service": "structureControl", "method": "TakeControl", "args": "(1001000005001,)", "error": "UserError('StructureServiceUnavailable', {})"},
                {"service": "structureControl", "method": "BoardStructure", "args": "(1001000005001,)", "error": "UserError('StructureServiceUnavailable', {})"},
                {"service": "officeManager", "method": "RentOffice", "args": "(1001000005001,)", "error": "UserError('StructureServiceUnavailable', {})"},
                {"service": "structureJumpBridgeMgr", "method": "CmdJumpThroughStructureStargate", "args": "(1001000005001,)", "error": "UserError('StructureServiceUnavailable', {})"},
                {"service": "jumpCloneSvc", "method": "InstallCloneInStructure", "args": "()", "error": "UserError('StructureServiceUnavailable', {})"},
                {"service": "jumpCloneSvc", "method": "CloneJump", "args": "(1,)", "error": "UserError('StructureServiceUnavailable', {})"},
            ):
                if state_fx is shield_cored_acl_denied and call["method"] in ("Add", "RentOffice"):
                    continue
                self.assertFalse(
                    self.oracle.is_expected_user_error(call, "", ui_state=state_fx),
                    f"StructureServiceUnavailable should fail closed for {call['method']} in state {state_fx['structures_state']['structures_by_id']['1001000005001']['state']}",
                )

        # Positive StructureServiceUnavailable / ACL paths vs non-ACL server CustomInfo RPCs
        for svc_call, acl_fx in (
            ({"service": "officeManager", "method": "RentOffice", "args": "(1001000005001,)", "error": "UserError('StructureServiceUnavailable', {})"}, shield_cored_acl_denied),
            ({"service": "officeManager", "method": "RentOffice", "args": "(1001000005001,)", "error": "UserError('StructureServiceAccessDenied', {})"}, shield_cored_acl_denied),
            ({"service": "invbroker", "method": "Add", "args": "(70002, 2002, 27)", "error": "UserError('StructureServiceUnavailable', {})"}, shield_cored_acl_denied),
            ({"service": "invbroker", "method": "Add", "args": "(70002, 2002, 27)", "error": "UserError('StructureServiceAccessDenied', {})"}, shield_cored_acl_denied),
            ({"service": "marketProxy", "method": "PlaceBuyOrder", "args": "(1001000005001, 34, 10.0, 1)", "error": "UserError('StructureServiceUnavailable', {})"}, fortizar_cored_acl_denied),
            ({"service": "industryProxy", "method": "InstallJob", "args": "(1001000005001,)", "error": "UserError('StructureServiceUnavailable', {})"}, fortizar_cored_acl_denied),
        ):
            self._assert_verified(svc_call, acl_fx)
        for non_acl_call in (
            {"service": "structureControl", "method": "TakeControl", "args": "(1001000005001,)", "error": "UserError('StructureServiceAccessDenied', {})"},
            {"service": "structureControl", "method": "BoardStructure", "args": "(1001000005001,)", "error": "UserError('StructureServiceAccessDenied', {})"},
            {"service": "structureJumpBridgeMgr", "method": "CmdJumpThroughStructureStargate", "args": "(1001000005001,)", "error": "UserError('StructureServiceAccessDenied', {})"},
            {"service": "jumpCloneSvc", "method": "InstallCloneInStructure", "args": "()", "error": "UserError('StructureServiceAccessDenied', {})"},
            {"service": "jumpCloneSvc", "method": "InstallClone", "args": "()", "error": "UserError('StructureServiceAccessDenied', {})"},
            {"service": "jumpCloneSvc", "method": "CloneJump", "args": "(1,)", "error": "UserError('StructureServiceAccessDenied', {})"},
        ):
            self.assertFalse(self.oracle.is_expected_user_error(non_acl_call, "", ui_state=shield_cored_acl_denied))

        self._assert_verified(
            {"service": "invbroker", "method": "Add", "args": "(70003, 1001000005001, 164)", "container_id": 1001000005001, "kwargs": {"online": True}, "error": "UserError('StructureServiceUnavailable', {})"},
            shield_uncored,
            expected_key="StructureServiceUnavailable",
        )
        for bad_kw in ({}, {"online": False}):
            self.assertFalse(
                self.oracle.is_expected_user_error(
                    {"service": "invbroker", "method": "Add", "args": "(70003, 1001000005001, 164)", "container_id": 1001000005001, "kwargs": bad_kw, "error": "UserError('StructureServiceUnavailable', {})"},
                    "",
                    ui_state=shield_uncored,
                )
            )
        for st_fx in (shield_uncored, nocore_state):
            self._assert_verified(
                {"service": "structureServices", "method": "ActivateStructureService", "args": "(1001000005001, 1)", "error": "UserError('StructureServiceUnavailable', {})"},
                st_fx,
                expected_key="StructureServiceUnavailable",
            )
        controlled_uncored = {
            "session": {"charid": 42, "solarsystemid": 30004759, "shipid": 1001000005001},
            "space": {"in_space": True, "solar_system_id": 30004759},
            "inventory_state": {
                "item_metadata_by_id": {
                    "80002": {"type_id": 35894, "group_id": 1321, "category_id": 66, "flag": 164},
                    "80003": {"type_id": 35921, "group_id": 1327, "category_id": 66, "flag": 27},
                }
            },
            "structures_state": shield_uncored["structures_state"],
        }
        self._assert_verified(
            {"service": "dogmaIM", "method": "SetModuleOnline", "args": "(1001000005001, 80002)", "error": "UserError('StructureServiceUnavailable', {})"},
            controlled_uncored,
            expected_key="StructureServiceUnavailable",
        )
        # Weapon-slot / unindexed structure SetModuleOnline, docked-ship SetModuleOnline, TakeModuleOffline, and LoadAmmo fail closed
        for bad_mod_call in (
            {"service": "dogmaIM", "method": "SetModuleOnline", "args": "(1001000005001, 80003)", "error": "UserError('StructureServiceUnavailable', {})"},
            {"service": "dogmaIM", "method": "SetModuleOnline", "args": "(1001000005001, 80003)", "error": "UserError('QuantumCoreRequired', {})"},
            {"service": "dogmaIM", "method": "SetModuleOnline", "args": "(1001000005001, 89999)", "error": "UserError('StructureServiceUnavailable', {})"},
            {"service": "dogmaIM", "method": "TakeModuleOffline", "args": "(1001000005001, 80002)", "error": "UserError('QuantumCoreRequired', {})"},
            {"service": "dogmaIM", "method": "TakeModuleOffline", "args": "(1001000005001, 80002)", "error": "UserError('StructureServiceUnavailable', {})"},
        ):
            self.assertFalse(self.oracle.is_expected_user_error(bad_mod_call, "", ui_state=controlled_uncored))
        for bad_ship_mod_err in (
            "QuantumCoreRequired",
            "CannotUseFittingInStructureWithoutDeed",
            "StructureNotOperational",
            "StructureServiceAccessDenied",
            "StructureServiceUnavailable",
        ):
            for bad_ship_fx in (nocore_state, anchoring_state, shield_cored_acl_denied):
                for bad_meth, bad_args in (
                    ("SetModuleOnline", "(2002, 80001)"),
                    ("TakeModuleOffline", "(2002, 80001)"),
                    ("LoadAmmo", "(2002, [80001], [90001])"),
                ):
                    self.assertFalse(
                        self.oracle.is_expected_user_error(
                            {"service": "dogmaIM", "method": bad_meth, "args": bad_args, "error": f"UserError('{bad_ship_mod_err}', {{}})"},
                            "",
                            ui_state=bad_ship_fx,
                        )
                    )
        # DropOffItems / CargoDropoff NotDockable fails closed on Unanchored, Anchoring, AnchorVulnerable Citadels and Customs Offices (2233)
        customs_office_fx = {
            "session": {"charid": 42, "solarsystemid": 30004759, "shipid": 2002},
            "space": {"in_space": True, "solar_system_id": 30004759},
            "structures_state": {
                "solar_system_id": 30004759,
                "structures_by_id": {"1001000005099": {"structure_id": 1001000005099, "type_id": 2233, "solar_system_id": 30004759, "state": "ShieldVulnerable", "state_id": 110}},
            },
        }
        for bad_dropoff_fx, sid_d in (
            (unanchored_state, 1001000005001),
            (anchoring_state, 1001000005001),
            (anchor_vuln_state, 1001000005001),
            (customs_office_fx, 1001000005099),
        ):
            for dm, da in (
                ("DropOffItems", f"([777001], 2002, {sid_d})"),
                ("CargoDropoff", f"({sid_d}, [777001])"),
            ):
                self.assertFalse(
                    self.oracle.is_expected_user_error(
                        {"service": "structureCargoDelivery", "method": dm, "args": da, "error": "UserError('NotDockable', {})"},
                        "",
                        ui_state=bad_dropoff_fx,
                    )
                )
        for st_fx in (nocore_state, anchoring_state, destroyed_state):
            self._assert_verified(
                {"service": "structureServices", "method": "CharacterCheckService", "args": "(1001000005001, 'cloning')", "error": "UserError('StructureServiceUnavailable', {})"},
                st_fx,
                expected_key="StructureServiceUnavailable",
            )

        # officeManager.UnrentOffice never enters structure ACL, operational, or service-unavailable exemptions
        for err_key in ("StructureNotOperational", "StructureServiceAccessDenied", "StructureServiceUnavailable"):
            self.assertFalse(
                self.oracle.is_expected_user_error(
                    {"service": "officeManager", "method": "UnrentOffice", "args": "(1001000005001,)", "error": f"UserError('{err_key}', {{}})"},
                    "",
                    ui_state=nocore_state,
                )
            )

        # Ship fitting StructureNotOperational is gated strictly to Unanchored / AnchorVulnerable / Anchoring
        for fit_call in (
            {"service": "invbroker", "method": "Add", "args": "(70002, 2002, 27)", "error": "UserError('StructureNotOperational', {})"},
            {"service": "invbroker", "method": "MultiAdd", "args": "([70002], 2002, 0)", "error": "UserError('StructureNotOperational', {})"},
        ):
            for bad_fit_state in (nocore_state, onlining_state, destroyed_state, shield_uncored, shield_not_op_power):
                self.assertFalse(self.oracle.is_expected_user_error(fit_call, "", ui_state=bad_fit_state))
            for ok_fit_state in (unanchored_state, anchoring_state, anchor_vuln_state):
                self._assert_verified(fit_call, ok_fit_state, expected_key="StructureNotOperational")

        # Repair StructureNotOperational requires non-operational state (or missing state with not_operational power) and rejects ShieldVulnerable
        unknown_state_not_op_power = _docked_state("", None, quantum_core_installed=True, power_state="not_operational")
        repair_not_op_call = {"service": "repairSvc", "method": "RepairItemsInStructure", "args": "([70001],)", "error": "UserError('StructureNotOperational', {})"}
        for bad_rep_state in (shield_uncored, shield_not_op_power):
            self.assertFalse(self.oracle.is_expected_user_error(repair_not_op_call, "", ui_state=bad_rep_state))
        for ok_rep_state in (nocore_state, anchoring_state, destroyed_state, unknown_state_not_op_power):
            self._assert_verified(repair_not_op_call, ok_rep_state, expected_key="StructureNotOperational")

        # Destroyed structures allow Repair* / JumpBridge (StructureNotOperational) & CharacterCheckService, and fail closed otherwise
        destroyed_space = {
            **destroyed_state,
            "session": {"charid": 42, "solarsystemid": 30004759, "shipid": 2002},
            "space": {"in_space": True, "solar_system_id": 30004759},
        }
        for destroyed_bad in (
            {"service": "structureDocking", "method": "Dock", "args": "(1001000005001,)", "error": "UserError('NotDockable', {})"},
            {"service": "structureDocking", "method": "Dock", "args": "(1001000005001,)", "error": "UserError('StructureServiceAccessDenied', {})"},
            {"service": "structureCargo", "method": "CargoDropoff", "args": "(1001000005001, [777001])", "error": "UserError('StructureNotOperational', {})"},
            {"service": "structureControl", "method": "TakeControl", "args": "(1001000005001,)", "error": "UserError('StructureNotOperational', {})"},
            {"service": "structureControl", "method": "TakeControl", "args": "(1001000005001,)", "error": "UserError('StructureServiceAccessDenied', {})"},
            {"service": "officeManager", "method": "RentOffice", "args": "(1001000005001,)", "error": "UserError('StructureNotOperational', {})"},
            {"service": "officeManager", "method": "RentOffice", "args": "(1001000005001,)", "error": "UserError('StructureServiceAccessDenied', {})"},
            {"service": "invbroker", "method": "Add", "args": "(70002, 2002, 27)", "error": "UserError('QuantumCoreRequired', {})"},
            {"service": "invbroker", "method": "Add", "args": "(70002, 2002, 27)", "error": "UserError('StructureServiceAccessDenied', {})"},
            {"service": "structureJumpBridge", "method": "CmdJumpThroughStructureStargate", "args": "(1001000005001,)", "error": "UserError('StructureNotOperational', {})"},
        ):
            self.assertFalse(self.oracle.is_expected_user_error(destroyed_bad, "", ui_state=destroyed_state))

        self._assert_verified(
            {"service": "structureJumpBridge", "method": "CmdJumpThroughStructureStargate", "args": "(1001000005001,)", "error": "UserError('StructureNotOperational', {})"},
            destroyed_space,
            expected_key="StructureNotOperational",
        )
        self._assert_verified(
            {"service": "structureServices", "method": "CharacterCheckService", "args": "(1001000005001, 'cloning')", "error": "UserError('StructureServiceAccessDenied', {})"},
            destroyed_state,
            expected_key="StructureServiceAccessDenied",
        )

        # Preserve action flag=0 on action-only context while concrete RPC ignores action flag hints; int-keyed item_metadata_by_id
        ctx_flag0 = self.oracle._extract_rpc_and_action_context(
            {"service": "", "method": ""},
            "QuantumCoreRequired",
            "UserError('QuantumCoreRequired', {})",
            action={"flag": 0},
        )
        self.assertEqual(ctx_flag0.get("bay_flag"), 0)
        ctx_rpc_no_act_flag = self.oracle._extract_rpc_and_action_context(
            {"service": "invbroker", "method": "MultiAdd", "args": "([70002], 2002)"},
            "QuantumCoreRequired",
            "UserError('QuantumCoreRequired', {})",
            action={"flag": 27},
        )
        self.assertIsNone(ctx_rpc_no_act_flag.get("bay_flag"))
        self._assert_verified(
            {"service": "structureDeployment", "method": "Anchor", "args": "(70031,)", "error": "UserError('DeploymentTooCloseToGate', {})"},
            ui_state={
                "session": {"charid": 42, "solarsystemid": 30000144, "shipid": 2002},
                "space": {"in_space": True, "deployment_min_distances": {"gate_center_m": 30000.0}},
                "inventory_state": {"item_metadata_by_id": {70031: {"type_id": 33474, "group_id": 1246, "category_id": 22}}},
            },
            expected_key="DeploymentTooCloseToGate",
        )

        # Action-only cargo_dropoff & take_control/board_structure match server operational state boundaries
        hull_reinf_state = _docked_state("HullReinforced", 113, quantum_core_installed=True)
        deploy_vuln_state = _docked_state("DeployVulnerable", 116, quantum_core_installed=True)
        space_state = {"session": {"charid": 42, "solarsystemid": 30004759, "shipid": 2002}, "space": {"in_space": True, "solar_system_id": 30004759}}
        for bad_cd_fx in (nocore_state, onlining_state, anchor_vuln_state, shield_not_op_power, shield_uncored):
            fx_cd = dict(space_state, structures_state=bad_cd_fx["structures_state"])
            self.assertFalse(
                self.oracle.is_expected_user_error(
                    {"service": "", "method": "", "error": "UserError('StructureNotOperational', {})"},
                    "",
                    ui_state=fx_cd,
                    action={"type": "cargo_dropoff", "structure_id": 1001000005001},
                )
            )
        for ok_cd_fx in (unanchored_state, anchoring_state, hull_reinf_state, deploy_vuln_state):
            fx_cd = dict(space_state, structures_state=ok_cd_fx["structures_state"])
            self._assert_verified(
                {"service": "", "method": "", "error": "UserError('StructureNotOperational', {})"},
                fx_cd,
                action={"type": "cargo_dropoff", "structure_id": 1001000005001},
                expected_key="StructureNotOperational",
            )
        for ctrl_act in ("take_control", "board_structure"):
            self._assert_verified(
                {"service": "", "method": "", "error": "UserError('StructureNotOperational', {})"},
                deploy_vuln_state,
                action={"type": ctrl_act, "structure_id": 1001000005001},
                expected_key="StructureNotOperational",
            )
            self.assertFalse(
                self.oracle.is_expected_user_error(
                    {"service": "", "method": "", "error": "UserError('StructureNotOperational', {})"},
                    "",
                    ui_state=dict(space_state, structures_state=deploy_vuln_state["structures_state"]),
                    action={"type": ctrl_act, "structure_id": 1001000005001},
                )
            )

        # QuantumCoreRequired rejects pre-operational (Unanchored/Anchoring/AnchorVulnerable) fitting/repair/ActivateStructureService and NoCore/Onlining repair
        for pre_op_fx in (unanchored_state, anchoring_state, anchor_vuln_state):
            for bad_qcr_call, bad_qcr_act in (
                ({"service": "invbroker", "method": "Add", "args": "(70002, 2002, 27)", "error": "UserError('CannotUseFittingInStructureWithoutDeed', {})"}, None),
                ({"service": "invbroker", "method": "MultiAdd", "args": "([70002], 2002, 0)", "error": "UserError('QuantumCoreRequired', {})"}, None),
                ({"service": "", "method": "", "error": "UserError('QuantumCoreRequired', {})"}, {"type": "fit_module", "structure_id": 1001000005001}),
                ({"service": "repairSvc", "method": "RepairItemsInStructure", "args": "([70001],)", "error": "UserError('CannotRepairInStructureWithoutDeed', {})"}, None),
                ({"service": "", "method": "", "error": "UserError('QuantumCoreRequired', {})"}, {"type": "repair", "structure_id": 1001000005001}),
                ({"service": "structureServices", "method": "ActivateStructureService", "args": "(1001000005001, 1)", "error": "UserError('StructureServiceUnavailable', {})"}, None),
                ({"service": "", "method": "", "error": "UserError('QuantumCoreRequired', {})"}, {"type": "activate_structure_service", "structure_id": 1001000005001}),
            ):
                self.assertFalse(
                    self.oracle.is_expected_user_error(bad_qcr_call, "", ui_state=pre_op_fx, action=bad_qcr_act)
                )
        for non_op_rep_fx in (nocore_state, onlining_state, shield_not_op_power):
            for rep_err in ("QuantumCoreRequired", "CannotRepairInStructureWithoutDeed"):
                self.assertFalse(
                    self.oracle.is_expected_user_error(
                        {"service": "repairSvc", "method": "RepairItemsInStructure", "args": "([70001],)", "error": f"UserError('{rep_err}', {{}})"},
                        "",
                        ui_state=non_op_rep_fx,
                    )
                )
        self._assert_verified(
            {"service": "repairSvc", "method": "RepairItemsInStructure", "args": "([70001],)", "error": "UserError('CannotRepairInStructureWithoutDeed', {})"},
            shield_uncored,
            expected_key="QuantumCoreRequired",
        )

        # Dock/CmdDock ACL checks must respect system match, dockable structure kind, and dockable state before acl_denied/denied_services
        def _dock_acl_fx(type_id, group_id, state_name, state_id, solar_system_id):
            return {
                "session": {"charid": 42, "solarsystemid": 30004759, "shipid": 2002},
                "space": {"in_space": True, "solar_system_id": 30004759},
                "structures_state": {
                    "solar_system_id": 30004759,
                    "dockable_structures_loaded": True,
                    "structures_by_id": {
                        "1001000005200": {
                            "structure_id": 1001000005200,
                            "type_id": type_id,
                            "group_id": group_id,
                            "solar_system_id": solar_system_id,
                            "state": state_name,
                            "state_id": state_id,
                            "acl_denied": True,
                            "denied_services": ["docking"],
                        }
                    },
                },
            }

        for bad_dock_fx in (
            _dock_acl_fx(35832, 1657, "Unanchored", 1, 30004759),
            _dock_acl_fx(35832, 1657, "Anchoring", 2, 30004759),
            _dock_acl_fx(35832, 1657, "AnchorVulnerable", 115, 30004759),
            _dock_acl_fx(35841, 2017, "ShieldVulnerable", 110, 30004759),
            _dock_acl_fx(81080, 4736, "ShieldVulnerable", 110, 30004759),
            _dock_acl_fx(2233, 1025, "ShieldVulnerable", 110, 30004759),
            _dock_acl_fx(35832, 1657, "ShieldVulnerable", 110, 30000142),
        ):
            for dm in ("Dock", "CmdDock"):
                for de in ("StructureDockingDenied", "StructureServiceAccessDenied"):
                    self.assertFalse(
                        self.oracle.is_expected_user_error(
                            {"service": "structureDocking", "method": dm, "args": "(1001000005200,)", "error": f"UserError('{de}', {{}})"},
                            "",
                            ui_state=bad_dock_fx,
                        )
                    )
        for ok_st, ok_id in (("ShieldVulnerable", 110), ("HullReinforced", 113)):
            self._assert_verified(
                {"service": "structureDocking", "method": "Dock", "args": "(1001000005200,)", "error": "UserError('StructureDockingDenied', {})"},
                _dock_acl_fx(35832, 1657, ok_st, ok_id, 30004759),
                expected_key="StructureServiceAccessDenied",
            )

        # Non-cored structures (78260, 79172, 32458, or requires_quantum_core=False) & Onlining SetModuleOnline fail closed for QuantumCoreRequired
        for nc_tid, nc_grp in ((79172, 4644), (32458, 4736), (35832, 1657)):
            for nc_state, nc_id in (("NoCore", 101), ("Onlining", 102), ("ShieldVulnerable", 110)):
                nc_entry = {
                    "structure_id": 1001000005300,
                    "type_id": nc_tid,
                    "group_id": nc_grp,
                    "solar_system_id": 30004759,
                    "state": nc_state,
                    "state_id": nc_id,
                }
                if nc_tid == 35832:
                    nc_entry["requires_quantum_core"] = False
                if nc_state == "ShieldVulnerable":
                    nc_entry["quantum_core_installed"] = False
                nc_docked = {
                    "session": {"charid": 42, "solarsystemid": 30004759, "structureid": 1001000005300, "shipid": 2002},
                    "inventory_state": {
                        "item_metadata_by_id": {
                            "70002": {"type_id": 2488, "category_id": 7},
                            "80002": {"type_id": 35894, "group_id": 1321, "category_id": 66, "flag": 164},
                        }
                    },
                    "structures_state": {"current_structure_id": 1001000005300, "structures_by_id": {"1001000005300": nc_entry}},
                }
                for nc_call in (
                    {"service": "invbroker", "method": "MultiAdd", "args": "([70002], 2002, 0)", "error": "UserError('CannotUseFittingInStructureWithoutDeed', {})"},
                    {"service": "structureServices", "method": "ActivateStructureService", "args": "(1001000005300, 1)", "error": "UserError('StructureServiceUnavailable', {})"},
                    {"service": "dogmaIM", "method": "SetModuleOnline", "args": "(1001000005300, 80002)", "error": "UserError('StructureServiceUnavailable', {})"},
                ):
                    self.assertFalse(self.oracle.is_expected_user_error(nc_call, "", ui_state=nc_docked))
        onlining_wire_fx = {
            "session": {"charid": 42, "solarsystemid": 30004759, "shipid": 1001000005001},
            "space": {"in_space": True, "solar_system_id": 30004759},
            "inventory_state": {"item_metadata_by_id": {"80002": {"type_id": 35894, "group_id": 1321, "category_id": 66, "flag": 164}}},
            "structures_state": {
                "solar_system_id": 30004759,
                "structures_by_id": {
                    "1001000005001": {
                        "structure_id": 1001000005001,
                        "type_id": 35832,
                        "group_id": 1657,
                        "solar_system_id": 30004759,
                        "state": "Onlining",
                        "state_id": 102,
                    }
                },
            },
        }
        for online_err in ("StructureServiceUnavailable", "QuantumCoreRequired"):
            self.assertFalse(
                self.oracle.is_expected_user_error(
                    {"service": "dogmaIM", "method": "SetModuleOnline", "args": "(1001000005001, 80002)", "error": f"UserError('{online_err}', {{}})"},
                    "",
                    ui_state=onlining_wire_fx,
                )
            )
        onlining_wire_fx["structures_state"]["structures_by_id"]["1001000005001"]["state"] = "NoCore"
        onlining_wire_fx["structures_state"]["structures_by_id"]["1001000005001"]["state_id"] = 101
        self._assert_verified(
            {"service": "dogmaIM", "method": "SetModuleOnline", "args": "(1001000005001, 80002)", "error": "UserError('StructureServiceUnavailable', {})"},
            onlining_wire_fx,
            expected_key="StructureServiceUnavailable",
        )

        # Concrete RPCs ignore action['service'], CharacterCheckService(sid, 1) ignores core on ShieldVulnerable, and Market HullReinforced / Offices DeployVulnerable+FLEX fail closed
        abandoned_citadel_fx = {
            "session": {"charid": 42, "solarsystemid": 30004759, "structureid": 1001000005400, "shipid": 2002},
            "inventory_state": {"item_metadata_by_id": {"70002": {"type_id": 2488, "category_id": 7}}},
            "structures_state": {
                "current_structure_id": 1001000005400,
                "solar_system_id": 30004759,
                "dockable_structures_loaded": True,
                "dockable_structure_ids": [1001000005400],
                "structures_by_id": {
                    "1001000005400": {
                        "structure_id": 1001000005400,
                        "type_id": 35832,
                        "group_id": 1657,
                        "solar_system_id": 30004759,
                        "state": "ShieldVulnerable",
                        "state_id": 110,
                        "quantum_core_installed": True,
                        "upkeep_state": 3,
                        "power_state": "abandoned",
                        "acl_denied": False,
                        "docking_allowed": True,
                    }
                },
            },
        }
        for poisoned_act in ({"service": "repair"}, {"structure_service": "repair"}, {"service": "docking"}):
            for concrete_call in (
                {"service": "officeManager", "method": "RentOffice", "args": "(1001000005400,)", "error": "UserError('StructureServiceAccessDenied', {})"},
                {"service": "officeManager", "method": "RentOffice", "args": "(1001000005400,)", "error": "UserError('StructureServiceUnavailable', {})"},
                {"service": "invbroker", "method": "Add", "args": "(70002, 2002, 27)", "error": "UserError('StructureServiceAccessDenied', {})"},
                {"service": "marketProxy", "method": "PlaceBuyOrder", "args": "(1001000005400, 34, 10.0, 1)", "error": "UserError('StructureServiceAccessDenied', {})"},
                {"service": "industryProxy", "method": "InstallJob", "args": "(1001000005400,)", "error": "UserError('StructureServiceAccessDenied', {})"},
            ):
                self.assertFalse(
                    self.oracle.is_expected_user_error(concrete_call, "", ui_state=abandoned_citadel_fx, action=poisoned_act)
                )
        self._assert_verified(
            {"service": "structureSettings", "method": "CharacterCheckService", "args": "(1001000005400, 8)", "error": "UserError('StructureServiceUnavailable', {})"},
            abandoned_citadel_fx,
            expected_key="StructureServiceUnavailable",
        )
        for dock_chk_err in ("StructureServiceAccessDenied", "StructureServiceUnavailable"):
            self.assertFalse(
                self.oracle.is_expected_user_error(
                    {"service": "structureSettings", "method": "CharacterCheckService", "args": "(1001000005001, 1)", "error": f"UserError('{dock_chk_err}', {{}})"},
                    "",
                    ui_state=shield_uncored,
                )
            )
        self._assert_verified(
            {"service": "structureSettings", "method": "CharacterCheckService", "args": "(1001000005001, 4)", "error": "UserError('StructureServiceUnavailable', {})"},
            shield_uncored,
            expected_key="StructureServiceUnavailable",
        )
        self._assert_verified(
            {"service": "structureSettings", "method": "CharacterCheckService", "args": "(1001000005001, 1)", "error": "UserError('StructureServiceAccessDenied', {})"},
            nocore_state,
            expected_key="StructureServiceAccessDenied",
        )
        hull_reinf_acl = _docked_state("HullReinforced", 113, quantum_core_installed=True, acl_denied=True)
        deploy_vuln_acl = _docked_state("DeployVulnerable", 116, quantum_core_installed=True, acl_denied=True)
        for bad_mkt_err in ("StructureServiceAccessDenied", "StructureServiceUnavailable"):
            self.assertFalse(
                self.oracle.is_expected_user_error(
                    {"service": "marketProxy", "method": "PlaceBuyOrder", "args": "(1001000005001, 34, 10.0, 1)", "error": f"UserError('{bad_mkt_err}', {{}})"},
                    "",
                    ui_state=hull_reinf_acl,
                )
            )
        flex_acl_fx = {
            "session": {"charid": 42, "solarsystemid": 30004759, "structureid": 1001000005500, "shipid": 2002},
            "structures_state": {
                "current_structure_id": 1001000005500,
                "structures_by_id": {
                    "1001000005500": {
                        "structure_id": 1001000005500,
                        "type_id": 35841,
                        "group_id": 2017,
                        "solar_system_id": 30004759,
                        "state": "ShieldVulnerable",
                        "state_id": 110,
                        "quantum_core_installed": True,
                        "acl_denied": True,
                        "denied_services": ["offices"],
                    }
                },
            },
        }
        for bad_off_fx, off_sid in ((deploy_vuln_acl, 1001000005001), (flex_acl_fx, 1001000005500)):
            for bad_off_meth in ("RentOffice", "RentFactionOffice"):
                for bad_off_err in ("StructureServiceAccessDenied", "StructureServiceUnavailable"):
                    self.assertFalse(
                        self.oracle.is_expected_user_error(
                            {"service": "officeManager", "method": bad_off_meth, "args": f"({off_sid},)", "error": f"UserError('{bad_off_err}', {{}})"},
                            "",
                            ui_state=bad_off_fx,
                        )
                    )

        # Space-only RPCs fail closed when docked, off-system, or when cargo_dropoff hits FLEX StructureNotOperational
        docked_anchoring_citadel = _docked_state("Anchoring", 2, quantum_core_installed=False, acl_denied=True)
        for space_only_call in (
            {"service": "structureDocking", "method": "Dock", "args": "(1001000005001,)", "error": "UserError('NotDockable', {})"},
            {"service": "structureDocking", "method": "CmdDock", "args": "(1001000005001,)", "error": "UserError('StructureDockingDenied', {})"},
            {"service": "structureCargoDelivery", "method": "DropOffItems", "args": "([777001], 2002, 1001000005001)", "error": "UserError('StructureNotOperational', {})"},
            {"service": "structureCargo", "method": "CargoDropoff", "args": "(1001000005001, [777001])", "error": "UserError('StructureNotOperational', {})"},
            {"service": "structureJumpBridgeMgr", "method": "CmdJumpThroughStructureStargate", "args": "(1001000005001,)", "error": "UserError('StructureNotOperational', {})"},
        ):
            self.assertFalse(self.oracle.is_expected_user_error(space_only_call, "", ui_state=docked_anchoring_citadel))
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "structureDocking", "method": "Dock", "args": "(1001000005001,)", "error": "UserError('StructureDockingDenied', {})"},
                "",
                ui_state=_docked_state("ShieldVulnerable", 110, type_id=35833, quantum_core_installed=True, acl_denied=True),
            )
        )
        off_sys_space_anchoring = {
            "session": {"charid": 42, "solarsystemid": 30000142, "shipid": 2002},
            "space": {"in_space": True, "solar_system_id": 30000142},
            "structures_state": docked_anchoring_citadel["structures_state"],
        }
        flex_space_fx = {
            "session": {"charid": 42, "solarsystemid": 30004759, "shipid": 2002},
            "space": {"in_space": True, "solar_system_id": 30004759},
            "structures_state": flex_acl_fx["structures_state"],
        }
        for bad_off_sys_call in (
            {"service": "structureDocking", "method": "Dock", "args": "(1001000005001,)", "error": "UserError('NotDockable', {})"},
            {"service": "structureCargoDelivery", "method": "DropOffItems", "args": "([777001], 2002, 1001000005001)", "error": "UserError('StructureNotOperational', {})"},
        ):
            self.assertFalse(self.oracle.is_expected_user_error(bad_off_sys_call, "", ui_state=off_sys_space_anchoring))
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "structureCargoDelivery", "method": "DropOffItems", "args": "([777001], 2002, 1001000005500)", "error": "UserError('StructureNotOperational', {})"},
                "",
                ui_state=flex_space_fx,
            )
        )
        self._assert_verified(
            {"service": "structureCargoDelivery", "method": "DropOffItems", "args": "([777001], 2002, 1001000005500)", "error": "UserError('NotDockable', {})"},
            flex_space_fx,
            expected_key="StructureNotDockable",
        )

        # Market/Industry ACL rejects Medium Astrahus (35832), omitted online_services, and FLEX hulls
        astrahus_with_market_list = _docked_state(
            "ShieldVulnerable", 110, type_id=35832, quantum_core_installed=True, acl_denied=True, online_services=["market", "industry"]
        )
        fortizar_missing_svcs = _docked_state(
            "ShieldVulnerable", 110, type_id=35833, quantum_core_installed=True, acl_denied=True, online_services=None
        )
        flex_with_svcs = {
            **flex_acl_fx,
            "structures_state": {
                "current_structure_id": 1001000005500,
                "solar_system_id": 30004759,
                "structures_by_id": {
                    "1001000005500": {
                        **flex_acl_fx["structures_state"]["structures_by_id"]["1001000005500"],
                        "online_services": ["market", "industry"],
                    }
                },
            },
        }
        for bad_mkt_fx, mkt_sid in ((astrahus_with_market_list, 1001000005001), (fortizar_missing_svcs, 1001000005001), (flex_with_svcs, 1001000005500)):
            for mkt_err in ("StructureServiceAccessDenied", "StructureServiceUnavailable"):
                self.assertFalse(
                    self.oracle.is_expected_user_error(
                        {"service": "marketProxy", "method": "PlaceBuyOrder", "args": f"({mkt_sid}, 34, 10.0, 1)", "error": f"UserError('{mkt_err}', {{}})"},
                        "",
                        ui_state=bad_mkt_fx,
                    )
                )
        for bad_ind_fx, ind_sid in ((fortizar_missing_svcs, 1001000005001), (flex_with_svcs, 1001000005500)):
            for ind_err in ("StructureServiceAccessDenied", "StructureServiceUnavailable"):
                self.assertFalse(
                    self.oracle.is_expected_user_error(
                        {"service": "industryProxy", "method": "InstallJob", "args": f"({ind_sid},)", "error": f"UserError('{ind_err}', {{}})"},
                        "",
                        ui_state=bad_ind_fx,
                    )
                )

        # CharacterCheckService fails closed with empty/missing req_svc and rejects StructureServiceUnavailable for docking (service_id=1)
        for chk_fx in (shield_uncored, nocore_state, anchoring_state):
            for chk_err in ("StructureServiceAccessDenied", "StructureServiceUnavailable"):
                self.assertFalse(
                    self.oracle.is_expected_user_error(
                        {"service": "structureSettings", "method": "CharacterCheckService", "args": "(1001000005001,)", "error": f"UserError('{chk_err}', {{}})"},
                        "",
                        ui_state=chk_fx,
                    )
                )
        for chk_dock_fx in (shield_cored_acl_denied, nocore_state, anchoring_state):
            self.assertFalse(
                self.oracle.is_expected_user_error(
                    {"service": "structureSettings", "method": "CharacterCheckService", "args": "(1001000005001, 1)", "error": "UserError('StructureServiceUnavailable', {})"},
                    "",
                    ui_state=chk_dock_fx,
                )
            )
        self._assert_verified(
            {"service": "structureSettings", "method": "CharacterCheckService", "args": "(1001000005001, 1)", "error": "UserError('StructureDockingDenied', {})"},
            shield_cored_acl_denied,
            expected_key="StructureServiceAccessDenied",
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "structureSettings", "method": "CharacterCheckService", "args": "(1001000005001, 2)", "error": "UserError('StructureDockingDenied', {})"},
                "",
                ui_state=shield_cored_acl_denied,
            )
        )

        # Conflicting corp_state.corp_id vs session.corpid fails closed for CorporationTooYoungToAnchor
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "structureDeployment", "method": "Anchor", "args": "(35832,)", "error": "UserError('CorporationTooYoungToAnchor', {})"},
                "",
                ui_state={
                    "ts": 2000000.0,
                    "session": {"charid": 42, "corpid": 98000123, "solarsystemid": 30004759, "shipid": 2002},
                    "space": {"in_space": True, "solar_system_id": 30004759},
                    "corp_state": {"corp_id": 98000999, "is_player_corp": True, "created_unix": 1999000.0},
                },
            )
        )

    def test_exact_method_allowlists_bay_flag_and_docked_session_guards(self):
        # (a) In-space dogmaIM.Activate/Deactivate/Overload firing at or selecting a NoCore/acl_denied Citadel fails closed
        in_space_nocore_citadel = {
            "session": {"charid": 42, "solarsystemid": 30004759, "shipid": 2002},
            "space": {
                "in_space": True,
                "solar_system_id": 30004759,
                "selected_item": {"item_id": 1001000001002, "type_id": 35832, "group_id": 1657, "category_id": 65},
            },
            "structures_state": {
                "solar_system_id": 30004759,
                "structures_by_id": {
                    "1001000001002": {
                        "structure_id": 1001000001002,
                        "type_id": 35832,
                        "group_id": 1657,
                        "solar_system_id": 30004759,
                        "state": "NoCore",
                        "state_id": 101,
                        "quantum_core_installed": False,
                        "acl_denied": True,
                    }
                },
            },
        }
        for meth, args_s in (
            ("Activate", "(88001, 'targetAttack', 1001000001002)"),
            ("Deactivate", "(88001,)"),
            ("Overload", "(88001,)"),
        ):
            for e_key in ("QuantumCoreRequired", "CannotUseFittingInStructureWithoutDeed", "StructureNotOperational", "StructureServiceUnavailable", "StructureServiceAccessDenied"):
                self.assertFalse(
                    self.oracle.is_expected_user_error(
                        {"service": "dogmaIM", "method": meth, "args": args_s, "error": f"UserError('{e_key}', {{}})"},
                        "",
                        ui_state=in_space_nocore_citadel,
                    ),
                    f"dogmaIM.{meth} falsely exempted {e_key}",
                )

        # (b) Docked read-only marketProxy / jumpCloneSvc queries with online_services=[] fail closed, while mutating order/clone RPCs verify
        docked_no_modules = {
            "session": {"charid": 42, "solarsystemid": 30004759, "structureid": 1001000001010, "shipid": 2002},
            "structures_state": {
                "current_structure_id": 1001000001010,
                "solar_system_id": 30004759,
                "dockable_structures_loaded": True,
                "dockable_structure_ids": [1001000001010],
                "structures_by_id": {
                    "1001000001010": {
                        "structure_id": 1001000001010,
                        "type_id": 35832,
                        "group_id": 1657,
                        "solar_system_id": 30004759,
                        "state": "ShieldVulnerable",
                        "state_id": 110,
                        "quantum_core_installed": True,
                        "online_services": [],
                        "docking_allowed": True,
                    }
                },
            },
        }
        for svc, meth, args_s in (
            ("marketProxy", "GetOrders", "(34,)"),
            ("marketProxy", "GetRegionBest", "()"),
            ("marketProxy", "GetCharOrders", "()"),
            ("marketProxy", "GetMarketGroups", "()"),
            ("marketProxy", "GetNewPriceHistory", "(34,)"),
            ("jumpCloneSvc", "GetCloneState", "()"),
        ):
            for e_key in ("StructureServiceAccessDenied", "StructureServiceUnavailable"):
                self.assertFalse(
                    self.oracle.is_expected_user_error(
                        {"service": svc, "method": meth, "args": args_s, "error": f"UserError('{e_key}', {{}})"},
                        "",
                        ui_state=docked_no_modules,
                    ),
                    f"{svc}.{meth} falsely exempted {e_key}",
                )
        # Offline market/clone-bay modules emit service-specific errors rather than StructureServiceAccessDenied;
        # CharacterCheckService verifies offline module, online+ACL-denied PlaceBuyOrder verifies ACL denial, and InstallCloneInStructure fails closed
        for svc, meth, args_s in (
            ("marketProxy", "PlaceBuyOrder", "(1001000001010, 34, 10.0, 1)"),
            ("jumpCloneSvc", "InstallCloneInStation", "()"),
            ("jumpCloneSvc", "InstallCloneInStructure", "()"),
        ):
            self.assertFalse(
                self.oracle.is_expected_user_error(
                    {"service": svc, "method": meth, "args": args_s, "error": "UserError('StructureServiceAccessDenied', {})"},
                    "",
                    ui_state=docked_no_modules,
                )
            )
        self._assert_verified(
            {"service": "structureSettings", "method": "CharacterCheckService", "args": "(1001000001010, 4)", "error": "UserError('StructureServiceAccessDenied', {})"},
            docked_no_modules,
            expected_key="StructureServiceAccessDenied",
        )
        docked_online_acl_denied = {
            "session": {"charid": 42, "solarsystemid": 30004759, "structureid": 1001000001010, "shipid": 2002},
            "structures_state": {
                "current_structure_id": 1001000001010,
                "solar_system_id": 30004759,
                "dockable_structures_loaded": True,
                "dockable_structure_ids": [1001000001010],
                "structures_by_id": {
                    "1001000001010": {
                        "structure_id": 1001000001010,
                        "type_id": 35833,
                        "group_id": 1657,
                        "solar_system_id": 30004759,
                        "state": "ShieldVulnerable",
                        "state_id": 110,
                        "quantum_core_installed": True,
                        "online_services": ["market", "cloning"],
                        "acl_denied": True,
                        "docking_allowed": True,
                    }
                },
            },
        }
        self._assert_verified(
            {"service": "marketProxy", "method": "PlaceBuyOrder", "args": "(1001000001010, 34, 10.0, 1)", "error": "UserError('StructureServiceAccessDenied', {})"},
            docked_online_acl_denied,
            expected_key="StructureServiceAccessDenied",
        )
        for clone_acl_err in ("StructureServiceAccessDenied", "StructureServiceUnavailable"):
            self.assertFalse(
                self.oracle.is_expected_user_error(
                    {"service": "jumpCloneSvc", "method": "InstallCloneInStructure", "args": "()", "error": f"UserError('{clone_acl_err}', {{}})"},
                    "",
                    ui_state=docked_online_acl_denied,
                )
            )

        # (c) CharacterHasService / CharacterGetService / RelinquishControl / GetJumpBridgesWithMyAccess / GetNearbyJumpBridges fail closed
        docked_nocore = {
            "session": {"charid": 42, "solarsystemid": 30004759, "structureid": 1001000001002, "shipid": 2002},
            "structures_state": {
                "current_structure_id": 1001000001002,
                "solar_system_id": 30004759,
                "structures_by_id": {
                    "1001000001002": {
                        "structure_id": 1001000001002,
                        "type_id": 35832,
                        "group_id": 1657,
                        "solar_system_id": 30004759,
                        "state": "NoCore",
                        "state_id": 101,
                        "quantum_core_installed": False,
                        "acl_denied": True,
                    }
                },
            },
        }
        for svc, meth, args_s in (
            ("structureSettings", "CharacterHasService", "(1001000001002, 4)"),
            ("structureSettings", "CharacterGetService", "(1001000001002, 4)"),
            ("structureControl", "RelinquishControl", "(1001000001002,)"),
            ("structureControl", "ReleaseControl", "(1001000001002,)"),
            ("structureControl", "EjectFromStructure", "(1001000001002,)"),
            ("structureJumpBridgeMgr", "GetJumpBridgesWithMyAccess", "()"),
            ("structureJumpBridgeMgr", "GetNearbyJumpBridges", "()"),
        ):
            for e_key in ("QuantumCoreRequired", "StructureNotOperational", "StructureServiceUnavailable", "StructureServiceAccessDenied"):
                self.assertFalse(
                    self.oracle.is_expected_user_error(
                        {"service": svc, "method": meth, "args": args_s, "error": f"UserError('{e_key}', {{}})"},
                        "",
                        ui_state=docked_nocore,
                    ),
                    f"{svc}.{meth} falsely exempted {e_key}",
                )

        # (d) Non-fitting invbroker.MultiAdd (Cargo=5, Hangar=4, invalid slot=27) fails closed in NoCore;
        # auto-fit MultiAdd(0) with confirmed module metadata & Add(..., 27) verify QuantumCoreRequired
        for non_fit_flag in (4, 5, 27, 92, 164):
            for e_key in ("QuantumCoreRequired", "CannotUseFittingInStructureWithoutDeed", "StructureNotOperational", "StructureServiceUnavailable"):
                self.assertFalse(
                    self.oracle.is_expected_user_error(
                        {"service": "invbroker", "method": "MultiAdd", "args": f"([777001], 2002, {non_fit_flag})", "error": f"UserError('{e_key}', {{}})"},
                        "",
                        ui_state={**docked_nocore, "inventory_state": {"item_metadata_by_id": {"777001": {"category_id": 7}}}},
                    ),
                    f"MultiAdd flag={non_fit_flag} falsely exempted {e_key}",
                )
        self._assert_verified(
            {"service": "invbroker", "method": "MultiAdd", "args": "([777001], 2002, 0)", "error": "UserError('CannotUseFittingInStructureWithoutDeed', {})"},
            {**docked_nocore, "inventory_state": {"item_metadata_by_id": {"777001": {"category_id": 7}}}},
            expected_key="QuantumCoreRequired",
        )
        self._assert_verified(
            {"service": "invbroker", "method": "Add", "args": "(777001, 2002, 27)", "error": "UserError('CannotUseFittingInStructureWithoutDeed', {})"},
            {**docked_nocore, "inventory_state": {"item_metadata_by_id": {"777001": {"category_id": 7}}}},
            expected_key="QuantumCoreRequired",
        )

        # (e) Docked-only ops in space against selected_item NoCore Citadel fail closed
        for svc, meth, args_s, e_key in (
            ("dogmaIM", "TryFit", "([777001],)", "CannotUseFittingInStructureWithoutDeed"),
            ("repairSvc", "RepairItemsInStructure", "([777001],)", "CannotRepairInStructureWithoutDeed"),
            ("marketProxy", "PlaceBuyOrder", "()", "QuantumCoreRequired"),
            ("jumpCloneSvc", "CloneJump", "(1,)", "QuantumCoreRequired"),
            ("corpStationMgr", "RentOffice", "(10,)", "StructureNotOperational"),
        ):
            self.assertFalse(
                self.oracle.is_expected_user_error(
                    {"service": svc, "method": meth, "args": args_s, "error": f"UserError('{e_key}', {{}})"},
                    "",
                    ui_state=in_space_nocore_citadel,
                ),
                f"In-space {svc}.{meth} falsely exempted {e_key}",
            )

        # R8 P2 #2 & #3 checks: StructureServiceUnavailable does not exempt Dock/DropOffItems, and empty-args Drop/LaunchForCorporation fails closed on stale deployment_entity in Jita
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "structureDocking", "method": "Dock", "args": "(1001000001004,)", "error": "UserError('StructureServiceUnavailable', {})"},
                "",
                ui_state={
                    "session": {"charid": 42, "solarsystemid": 30004759, "shipid": 2002},
                    "space": {"in_space": True},
                    "structures_state": {"dockable_structures_loaded": True, "dockable_structure_ids": [], "structures_by_id": {"1001000001004": {"structure_id": 1001000001004, "type_id": 35832, "group_id": 1657, "solar_system_id": 30004759, "state": "ShieldVulnerable"}}},
                },
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "structureCargoDelivery", "method": "DropOffItems", "args": "([777001], 2002, 1001000001012)", "error": "UserError('StructureServiceUnavailable', {})"},
                "",
                ui_state={
                    "session": {"charid": 42, "solarsystemid": 30004759, "shipid": 2002},
                    "space": {"in_space": True},
                    "structures_state": {"structures_by_id": {"1001000001012": {"structure_id": 1001000001012, "type_id": 35832, "group_id": 1657, "solar_system_id": 30004759, "state": "DeployVulnerable", "state_id": 116, "quantum_core_installed": True}}},
                },
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "stationSvc", "method": "LaunchForCorporation", "args": "()", "error": "UserError('CantDeployBlocked', {})"},
                "",
                ui_state={
                    "session": {"charid": 42, "solarsystemid": 30000142, "shipid": 2002},
                    "space": {"in_space": True, "solar_system_id": 30000142, "security_status": 0.9, "deployment_entity": {"is_deploying": True, "blocked": True}},
                },
            )
        )

    def test_industry_invbroker_market_fuel_bay_weapons_and_state_code_guards(self):
        """Regression tests covering industry, invbroker slot/auto-fit, market, fuel bay, weapons, and state-code guards."""
        nocore_id = 1001000001002
        healthy_id = 1001000001001
        unanchored_id = 1001000001099
        jita_id = 60003760
        acl_online_id = 1001000001055
        shield_uncored_id = 1001000001066
        structures = {
            str(nocore_id): {
                "structure_id": nocore_id,
                "type_id": 35832,
                "group_id": 1657,
                "solar_system_id": 30004759,
                "state": "NoCore",
                "state_id": 101,
                "quantum_core_installed": False,
                "online_services": [],
                "docking_allowed": True,
            },
            str(healthy_id): {
                "structure_id": healthy_id,
                "type_id": 35832,
                "group_id": 1657,
                "solar_system_id": 30004759,
                "state": "ShieldVulnerable",
                "state_id": 110,
                "quantum_core_installed": True,
                "online_services": ["market", "fitting", "industry", "cloning"],
                "docking_allowed": True,
            },
            str(acl_online_id): {
                "structure_id": acl_online_id,
                "type_id": 35833,
                "group_id": 1657,
                "solar_system_id": 30004759,
                "state": "ShieldVulnerable",
                "state_id": 110,
                "quantum_core_installed": True,
                "online_services": ["market", "industry", "cloning"],
                "acl_denied": True,
                "docking_allowed": True,
            },
            str(shield_uncored_id): {
                "structure_id": shield_uncored_id,
                "type_id": 35832,
                "group_id": 1657,
                "solar_system_id": 30004759,
                "state": "ShieldVulnerable",
                "state_id": 110,
                "quantum_core_installed": False,
                "online_services": [],
                "docking_allowed": True,
            },
            str(unanchored_id): {
                "structure_id": unanchored_id,
                "type_id": 35832,
                "group_id": 1657,
                "solar_system_id": 30004759,
                "state": "Unanchored",
                "state_id": 1,
                "quantum_core_installed": False,
            },
        }
        docked_nocore = {
            "session": {"charid": 42, "solarsystemid": 30004759, "structureid": nocore_id, "shipid": 2002},
            "structures_state": {"current_structure_id": nocore_id, "solar_system_id": 30004759, "structures_by_id": structures},
        }
        docked_acl_online = {
            "session": {"charid": 42, "solarsystemid": 30004759, "structureid": acl_online_id, "shipid": 2002},
            "structures_state": {"current_structure_id": acl_online_id, "solar_system_id": 30004759, "structures_by_id": structures},
        }
        docked_shield_uncored = {
            "session": {"charid": 42, "solarsystemid": 30004759, "structureid": shield_uncored_id, "shipid": 2002},
            "structures_state": {"current_structure_id": shield_uncored_id, "solar_system_id": 30004759, "structures_by_id": structures},
        }
        docked_jita = {
            "session": {"charid": 42, "solarsystemid": 30000142, "stationid": jita_id, "shipid": 2002},
            "structures_state": {"solar_system_id": 30004759, "structures_by_id": structures},
        }
        in_space_selected_nocore = {
            "session": {"charid": 42, "solarsystemid": 30004759, "shipid": 2002},
            "space": {
                "in_space": True,
                "solar_system_id": 30004759,
                "selected_item": {"item_id": nocore_id, "type_id": 35832, "category_id": 65},
                "active_target_id": nocore_id,
                "nearby_balls": [{"item_id": nocore_id, "type_id": 35832, "category_id": 65, "distance_m": 15000.0}],
            },
            "structures_state": {"solar_system_id": 30004759, "structures_by_id": structures},
        }

        # industryManager CompleteJob/CompleteManyJobs/CancelJob fail closed everywhere;
        # InstallJob in NoCore/offline/space/NPC fails closed; online+ACL-denied InstallJob verifies cleanly
        for svc, meth, args_s in (
            ("industryManager", "CompleteJob", "(9001,)"),
            ("industryManager", "CompleteManyJobs", "([9001],)"),
            ("industryManager", "CancelJob", "(9001,)"),
            ("industryManager", "InstallJob", "({'blueprintTypeID': 687},)"),
            ("industryManager", "InstallJob", f"({{'facilityID': {jita_id}, 'blueprintTypeID': 687}},)"),
            ("industryManager", "InstallJob", f"(KeyVal(facilityID={jita_id}, blueprintTypeID=687),)"),
            ("industryManager", "InstallJob", f"(77701, 687, 1, 1, {jita_id})"),
            ("industryManager", "InstallJob", f"({{'facilityID': {healthy_id}, 'blueprintTypeID': 687}},)"),
        ):
            for state_label, st_obj in (("docked_nocore", docked_nocore), ("in_space", in_space_selected_nocore)):
                for e_key in ("QuantumCoreRequired", "StructureNotOperational", "StructureServiceUnavailable", "StructureServiceAccessDenied"):
                    self.assertFalse(
                        self.oracle.is_expected_user_error(
                            {"service": svc, "method": meth, "args": args_s, "error": f"UserError('{e_key}', {{}})"},
                            "",
                            ui_state=st_obj,
                        ),
                        f"{svc}.{meth} {args_s} in {state_label} falsely exempted {e_key}",
                    )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "industryManager", "method": "InstallJob", "args": f"({{'facilityID': {acl_online_id}}},)", "error": "UserError('StructureServiceUnavailable', {})"},
                "",
                ui_state=in_space_selected_nocore,
            )
        )
        self._assert_verified(
            {"service": "industryManager", "method": "InstallJob", "args": "({'blueprintTypeID': 687},)", "error": "UserError('StructureServiceUnavailable', {})"},
            docked_acl_online,
            expected_key="StructureServiceUnavailable",
        )
        self._assert_verified(
            {"service": "industryManager", "method": "InstallJob", "args": f"(77701, 687, 1, 1, {acl_online_id})", "error": "UserError('StructureServiceAccessDenied', {})"},
            docked_jita,
            expected_key="StructureServiceAccessDenied",
        )

        # SaveFitting, DestroyInstalledClone, InstallCloneInStation, and Reprocess fail closed under structure verifiers
        for svc, meth, args_s in (
            ("charFittingMgr", "SaveFitting", "({'name': 'fit'},)"),
            ("corpFittingMgr", "SaveFitting", "({'name': 'fit'},)"),
            ("jumpCloneSvc", "DestroyInstalledClone", "(1,)"),
            ("jumpCloneSvc", "InstallCloneInStation", "()"),
            ("reprocessingSvc", "Reprocess", "([777001],)"),
        ):
            for st_obj in (docked_nocore, docked_acl_online):
                for e_key in ("QuantumCoreRequired", "CannotUseFittingInStructureWithoutDeed", "StructureNotOperational", "StructureServiceUnavailable", "StructureServiceAccessDenied"):
                    self.assertFalse(
                        self.oracle.is_expected_user_error(
                            {"service": svc, "method": meth, "args": args_s, "error": f"UserError('{e_key}', {{}})"},
                            "",
                            ui_state=st_obj,
                        ),
                        f"{svc}.{meth} falsely exempted {e_key}",
                    )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "repairSvc", "method": "RepairItemsInStructure", "args": "([777001],)", "error": "UserError('StructureServiceAccessDenied', {})"},
                "",
                ui_state=docked_acl_online,
            )
        )

        # invbroker: 2-arg Add, invalid flags 1..3, MergeItemsIntoContainers, MultiAdd with explicit fitting flags,
        # MultiAdd/Add flag=0 on non-modules or non-ship containers, Add(0) while controlling structure, and Add(164) in NoCore fail closed;
        # Add(164) verifies QuantumCoreRequired ONLY in ShieldVulnerable+quantum_core_installed=False (excluding FittingDeed/NotOperational)
        mod_state = dict(docked_nocore)
        mod_state["inventory_state"] = {
            "item_metadata_by_id": {
                "777001": {"category_id": 7},
                "777002": {"category_id": 32},
                "777003": {"category_id": 8},
                "777004": {"type_id": 35894, "group_id": 1321, "category_id": 66},
            }
        }
        mod_shield_uncored = {**docked_shield_uncored, "inventory_state": mod_state["inventory_state"]}
        bad_inv_calls = (
            ("invbroker", "Add", "(777001, 2002)"),
            ("invbroker", "Add", "(777001, 2002, 0)"),  # missing item metadata in docked_nocore
            ("invbroker", "Add", "(777001, 2002, 1)"),
            ("invbroker", "Add", "(777001, 2002, 2)"),
            ("invbroker", "Add", "(777001, 2002, 3)"),
            ("invbroker", "Add", "(777001, 2002, 164)"),  # NoCore rejects with StructureFittingLockedInState, not QuantumCoreRequired
            ("invbroker", "MergeItemsIntoContainers", "(777001, 2002)"),
            ("invbroker", "MergeItemsIntoContainers", "(777001, 2002, 27)"),
            ("invbroker", "MergeItemsIntoContainers", "(777001, 2002, 0)"),
            ("invbroker", "MultiAdd", "([777001], 2002)"),
            ("invbroker", "MultiAdd", "([777001], 2002, 0)"),
            ("invbroker", "MultiAdd", "([777001], 2002, 27)"),
        )
        for svc, meth, args_s in bad_inv_calls:
            for e_key in ("QuantumCoreRequired", "CannotUseFittingInStructureWithoutDeed", "StructureNotOperational", "StructureServiceUnavailable", "StructureServiceAccessDenied"):
                self.assertFalse(
                    self.oracle.is_expected_user_error(
                        {"service": svc, "method": meth, "args": args_s, "error": f"UserError('{e_key}', {{}})"},
                        "",
                        ui_state=docked_nocore,
                    ),
                    f"{svc}.{meth} {args_s} falsely exempted {e_key} without fitting confirmation",
                )
        for explicit_slot in (27, 92, 125, 164):
            self.assertFalse(
                self.oracle.is_expected_user_error(
                    {"service": "invbroker", "method": "MultiAdd", "args": f"([777001], 2002, {explicit_slot})", "error": "UserError('QuantumCoreRequired', {})"},
                    "",
                    ui_state=mod_state,
                ),
                f"MultiAdd explicit slot flag={explicit_slot} falsely exempted QuantumCoreRequired",
            )
        for non_mod_cat in (4, 6, 8, 18):
            non_mod_state = dict(docked_nocore)
            non_mod_state["inventory_state"] = {"item_metadata_by_id": {"777001": {"category_id": non_mod_cat}}}
            for meth, args_s in (
                ("MultiAdd", "([777001], 2002)"),
                ("MultiAdd", "([777001], 2002, 0)"),
                ("Add", "(777001, 2002, 0)"),
            ):
                self.assertFalse(
                    self.oracle.is_expected_user_error(
                        {"service": "invbroker", "method": meth, "args": args_s, "error": "UserError('QuantumCoreRequired', {})"},
                        "",
                        ui_state=non_mod_state,
                    ),
                    f"invbroker.{meth} {args_s} with non-module cat={non_mod_cat} falsely exempted QuantumCoreRequired",
                )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "invbroker", "method": "Add", "args": "(777003, 2002, 27)", "error": "UserError('CannotUseFittingInStructureWithoutDeed', {})"},
                "",
                ui_state=mod_state,
            )
        )
        # Structure-controlled flag=0 and non-ship container_id MultiAdd/Add(0) fail closed
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "invbroker", "method": "Add", "args": "(777001, 2002, 0)", "error": "UserError('QuantumCoreRequired', {})"},
                "",
                ui_state={"session": {"charid": 42, "solarsystemid": 30004759, "shipid": nocore_id}, "inventory_state": mod_state["inventory_state"], "structures_state": {"structures_by_id": structures}},
            )
        )
        for meth, args_s in (("MultiAdd", "([777001], 2002)"), ("MultiAdd", "([777001], 2002, 0)"), ("Add", "(777001, 2002, 0)")):
            self.assertFalse(
                self.oracle.is_expected_user_error(
                    {"service": "invbroker", "method": meth, "args": args_s, "container_id": nocore_id, "error": "UserError('QuantumCoreRequired', {})"},
                    "",
                    ui_state=mod_state,
                )
            )
        for meth, args_s in (
            ("MultiAdd", "([777001], 2002)"),
            ("MultiAdd", "([777001, 777002], 2002, 0)"),
            ("Add", "(777001, 2002, 0)"),
        ):
            self._assert_verified(
                {"service": "invbroker", "method": meth, "args": args_s, "error": "UserError('QuantumCoreRequired', {})"},
                mod_state,
                expected_key="QuantumCoreRequired",
            )
        for fit_flag in (0, 27, 92, 125):
            for bad_cid in (nocore_id, 99999):
                for bad_fit_err in (
                    "QuantumCoreRequired",
                    "CannotUseFittingInStructureWithoutDeed",
                    "StructureNotOperational",
                    "StructureServiceAccessDenied",
                    "StructureServiceUnavailable",
                ):
                    self.assertFalse(
                        self.oracle.is_expected_user_error(
                            {"service": "invbroker", "method": "Add", "args": f"(777001, 2002, {fit_flag})", "container_id": bad_cid, "error": f"UserError('{bad_fit_err}', {{}})"},
                            "",
                            ui_state=mod_state,
                        )
                    )
            self.assertFalse(
                self.oracle.is_expected_user_error(
                    {"service": "invbroker", "method": "Add", "args": f"(777001, 2002, {fit_flag})", "container_id": acl_online_id, "error": "UserError('StructureServiceAccessDenied', {})"},
                    "",
                    ui_state={**docked_acl_online, "inventory_state": mod_state["inventory_state"]},
                )
            )
        for fit_flag in (0, 92):
            self._assert_verified(
                {"service": "invbroker", "method": "Add", "args": f"(777001, 2002, {fit_flag})", "error": "UserError('CannotUseFittingInStructureWithoutDeed', {})"},
                mod_state,
                expected_key="QuantumCoreRequired",
            )
        self._assert_verified(
            {"service": "invbroker", "method": "Add", "args": "(777004, 2002, 164)", "container_id": shield_uncored_id, "kwargs": {"online": True}, "error": "UserError('QuantumCoreRequired', {})"},
            mod_shield_uncored,
            expected_key="QuantumCoreRequired",
        )
        self._assert_verified(
            {"service": "invbroker", "method": "Add", "args": "(777004, 2002, 164)", "container_id": shield_uncored_id, "kwargs": {"online": True}, "error": "UserError('StructureServiceUnavailable', {})"},
            mod_shield_uncored,
            expected_key="StructureServiceUnavailable",
        )
        # Ship-bound container_id=2002, unindexed/non-service metadata, omitted online, and explicit online=False fail closed on Add(..., 164)
        mod_shield_uncored_bad_meta = {
            **mod_shield_uncored,
            "inventory_state": {
                "item_metadata_by_id": {
                    **mod_state["inventory_state"]["item_metadata_by_id"],
                    "777005": {},
                    "777006": {"category_id": 66, "group_id": 99999, "type_id": 99999},
                }
            },
        }
        for bad_164_call in (
            {"service": "invbroker", "method": "Add", "args": "(777004, 2002, 164)", "container_id": 2002, "kwargs": {"online": True}},
            {"service": "invbroker", "method": "Add", "args": "(777099, 2002, 164)", "container_id": shield_uncored_id, "kwargs": {"online": True}},
            {"service": "invbroker", "method": "Add", "args": "(777005, 2002, 164)", "container_id": shield_uncored_id, "kwargs": {"online": True}},
            {"service": "invbroker", "method": "Add", "args": "(777006, 2002, 164)", "container_id": shield_uncored_id, "kwargs": {"online": True}},
            {"service": "invbroker", "method": "Add", "args": "(777004, 2002, 164)", "container_id": shield_uncored_id},
            {"service": "invbroker", "method": "Add", "args": "(777004, 2002, 164)", "container_id": shield_uncored_id, "kwargs": {}},
            {"service": "invbroker", "method": "Add", "args": "(777004, 2002, 164)", "container_id": shield_uncored_id, "kwargs": {"online": False}},
        ):
            for bad_164_err in ("QuantumCoreRequired", "StructureServiceUnavailable"):
                self.assertFalse(
                    self.oracle.is_expected_user_error(
                        {**bad_164_call, "error": f"UserError('{bad_164_err}', {{}})"},
                        "",
                        ui_state=mod_shield_uncored_bad_meta,
                    )
                )
        for bad_164_err in ("QuantumCoreRequired", "StructureServiceUnavailable", "CannotUseFittingInStructureWithoutDeed", "StructureNotOperational"):
            self.assertFalse(
                self.oracle.is_expected_user_error(
                    {"service": "invbroker", "method": "Add", "args": "(777001, 2002, 164)", "error": f"UserError('{bad_164_err}', {{}})"},
                    "",
                    ui_state=mod_shield_uncored,
                )
            )
        for bad_164_err in ("CannotUseFittingInStructureWithoutDeed", "StructureNotOperational"):
            self.assertFalse(
                self.oracle.is_expected_user_error(
                    {"service": "invbroker", "method": "Add", "args": "(777004, 2002, 164)", "error": f"UserError('{bad_164_err}', {{}})"},
                    "",
                    ui_state=mod_shield_uncored,
                )
            )

        # Market order RPCs respect explicit stationID, fail closed in NoCore/offline/ModifyOrder, and verify ACL denial when online
        for svc, meth, args_s in (
            ("marketProxy", "PlaceBuyOrder", f"({nocore_id}, 34, 5.0, 10)"),
            ("marketProxy", "PlaceBuyOrder", f"({jita_id}, 34, 5.0, 10)"),
            ("marketProxy", "PlaceBuyOrder", f"({healthy_id}, 34, 5.0, 10)"),
            ("marketProxy", "BuyMultipleItems", f"({nocore_id}, [(34, 1)])"),
            ("marketProxy", "BuyMultipleItems", f"({jita_id}, [(34, 1)])"),
            ("marketProxy", "BuyMultipleItems", f"({healthy_id}, [(34, 1)])"),
            ("marketProxy", "PlaceMultiSellOrder", f"([{{'stationID': {jita_id}, 'typeID': 34, 'itemID': 777001, 'price': 5.0, 'quantity': 1}}], False, 14)"),
            ("marketProxy", "ModifyOrder", "(9001, 10.0)"),
        ):
            for e_key in ("QuantumCoreRequired", "StructureNotOperational", "StructureServiceUnavailable", "StructureServiceAccessDenied"):
                self.assertFalse(
                    self.oracle.is_expected_user_error(
                        {"service": svc, "method": meth, "args": args_s, "error": f"UserError('{e_key}', {{}})"},
                        "",
                        ui_state=docked_nocore,
                    ),
                    f"Docked remote/nocore market {svc}.{meth} {args_s} falsely exempted {e_key}",
                )
        for st_obj in (docked_nocore, in_space_selected_nocore):
            for meth, args_s in (
                ("PlaceBuyOrder", f"({nocore_id}, 34, 5.0, 10)"),
                ("BuyMultipleItems", f"({nocore_id}, [(34, 1)])"),
            ):
                self.assertFalse(
                    self.oracle.is_expected_user_error(
                        {"service": "marketProxy", "method": meth, "args": args_s, "error": "UserError('StructureServiceUnavailable', {})"},
                        "",
                        ui_state=st_obj,
                    )
                )
        self._assert_verified(
            {"service": "marketProxy", "method": "PlaceBuyOrder", "args": f"({acl_online_id}, 34, 5.0, 10)", "error": "UserError('StructureServiceUnavailable', {})"},
            in_space_selected_nocore,
            expected_key="StructureServiceUnavailable",
        )
        self._assert_verified(
            {"service": "marketProxy", "method": "BuyMultipleItems", "args": f"({acl_online_id}, [(34, 1)])", "error": "UserError('StructureServiceAccessDenied', {})"},
            in_space_selected_nocore,
            expected_key="StructureServiceAccessDenied",
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "marketProxy", "method": "PlaceBuyOrder", "args": f"({jita_id}, 34, 5.0, 10)", "error": "UserError('StructureServiceUnavailable', {})"},
                "",
                ui_state=in_space_selected_nocore,
            )
        )

        # ship.Drop never enters CantDeployBlocked or DeploymentTooCloseTo*
        drop_space_state = {
            "session": {"charid": 42, "solarsystemid": 30000142, "shipid": 2002},
            "space": {
                "in_space": True,
                "solar_system_id": 30000142,
                "security_status": 0.9,
                "deploy_blocked": True,
                "deployment_min_distances": {"station_center_m": 100.0, "gate_center_m": 100.0, "structure_center_m": 100.0, "celestial_center_m": 100.0},
            },
            "inventory_state": {"item_metadata_by_id": {"70031": {"type_id": 33474, "group_id": 1246, "category_id": 22}}},
        }
        for e_key in ("CantDeployBlocked", "TooCloseToStructureOrStation", "DeploymentTooCloseToGate", "DeploymentTooCloseToStation", "DeploymentTooCloseToStructure", "DeploymentTooCloseToSameType", "DeploymentTooCloseToCelestial"):
            self.assertFalse(
                self.oracle.is_expected_user_error(
                    {"service": "ship", "method": "Drop", "args": "(70031,)", "error": f"UserError('{e_key}', {{}})"},
                    "",
                    ui_state=drop_space_state,
                ),
                f"ship.Drop falsely exempted {e_key}",
            )

        # Cross-corp _merge_ui_state_snapshots never leaks prior young corp_state onto a new corp
        old_corp_snap = {
            "ts": 2000000.0,
            "session": {"charid": 42, "corpid": 98000111, "solarsystemid": 30000144, "shipid": 2002},
            "space": {"in_space": True, "solar_system_id": 30000144},
            "corp_state": {"corp_id": 98000111, "is_player_corp": True, "created_unix": 2000000 - 120, "corp_age_s": 120.0},
        }
        for new_corp_snap in (
            {"ts": 2000005.0, "session": {"charid": 42, "corpid": 98000222, "solarsystemid": 30000144, "shipid": 2002}, "space": {"in_space": True, "solar_system_id": 30000144}},
            {"ts": 2000005.0, "session": {"charid": 42, "corpid": 98000222, "solarsystemid": 30000144, "shipid": 2002}, "space": {"in_space": True, "solar_system_id": 30000144}, "corp_state": {"corp_id": None}},
        ):
            merged_switch = playtester._merge_ui_state_snapshots(new_corp_snap, old_corp_snap)
            self.assertFalse(
                self.oracle.is_expected_user_error(
                    {"service": "structureDeployment", "method": "Anchor", "error": "UserError('CorporationTooYoungToAnchor', {})"},
                    "",
                    ui_state=merged_switch,
                )
            )

        # AddToFuelBay: ONLY Unanchored (state_id=1) exempts StructureNotOperational; numeric state_id=100 (OnlineDeprecated) fails closed;
        # structureWeapons.* never uses victim args[0] OR non-structure docked shipid fallback
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "structure", "method": "AddToFuelBay", "args": f"({nocore_id}, 4247, 100)", "error": "UserError('StructureNotOperational', {})"},
                "",
                ui_state=docked_nocore,
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "structure", "method": "AddToFuelBay", "args": f"({unanchored_id}, 4247, 100)", "error": "UserError('StructureServiceUnavailable', {})"},
                "",
                ui_state=in_space_selected_nocore,
            )
        )
        self._assert_verified(
            {"service": "structure", "method": "AddToFuelBay", "args": f"({unanchored_id}, 4247, 100)", "error": "UserError('StructureNotOperational', {})"},
            in_space_selected_nocore,
            expected_key="StructureNotOperational",
        )
        self._assert_verified(
            {"service": "structure", "method": "AddToFuelBay", "args": "(1001000001077, 4247, 100)", "error": "UserError('StructureNotOperational', {})"},
            {
                "session": {"charid": 42, "solarsystemid": 30004759, "shipid": 2002},
                "space": {"in_space": True, "solar_system_id": 30004759},
                "structures_state": {"structures_by_id": {"1001000001077": {"structure_id": 1001000001077, "type_id": 35832, "group_id": 1657, "solar_system_id": 30004759, "state_id": 1}}},
            },
            expected_key="StructureNotOperational",
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "structure", "method": "AddToFuelBay", "args": "(1001000001078, 4247, 100)", "error": "UserError('StructureNotOperational', {})"},
                "",
                ui_state={
                    "session": {"charid": 42, "solarsystemid": 30004759, "shipid": 2002},
                    "space": {"in_space": True, "solar_system_id": 30004759},
                    "structures_state": {"structures_by_id": {"1001000001078": {"structure_id": 1001000001078, "type_id": 35832, "group_id": 1657, "solar_system_id": 30004759, "state_id": 100}}},
                },
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "structureWeapons", "method": "LockTarget", "args": f"({nocore_id},)", "error": "UserError('StructureNotOperational', {})"},
                "",
                ui_state={"session": {"charid": 42, "solarsystemid": 30004759, "shipid": healthy_id}, "space": {"in_space": True, "solar_system_id": 30004759}, "structures_state": {"structures_by_id": structures}},
            )
        )
        for meth, args_s in (("CmdAttack", "(99001,)"), ("LockTarget", "(99001,)")):
            self.assertFalse(
                self.oracle.is_expected_user_error(
                    {"service": "structureWeapons", "method": meth, "args": args_s, "error": "UserError('StructureNotOperational', {})"},
                    "",
                    ui_state=docked_nocore,
                ),
                f"structureWeapons.{meth} while docked in regular shipid=2002 falsely exempted StructureNotOperational",
            )
        pilot_nocore_state = {
            "session": {"charid": 42, "solarsystemid": 30004759, "shipid": nocore_id},
            "space": {"in_space": True, "solar_system_id": 30004759},
            "structures_state": {"structures_by_id": structures},
        }
        self._assert_verified(
            {"service": "structureWeapons", "method": "CmdAttack", "args": "(99001,)", "error": "UserError('StructureNotOperational', {})"},
            pilot_nocore_state,
            expected_key="StructureNotOperational",
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "structureWeapons", "method": "CmdAttack", "args": "(99001,)", "error": "UserError('StructureServiceUnavailable', {})"},
                "",
                ui_state=pilot_nocore_state,
            )
        )

        # Keepstar unindexed ID, CloneJump missing clone bay, Destroyed ACL breadth, and empty method/action guards
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "structureDeployment", "method": "Anchor", "args": "(35834,)", "error": "UserError('KeepstarPerSystemLimit', {})"},
                "",
                ui_state={
                    "session": {"charid": 42, "solarsystemid": 30004759, "shipid": 2002},
                    "space": {"in_space": True, "solar_system_id": 30004759},
                    "structures_state": {"solar_system_id": 30004759, "xlarge_citadel_ids_in_system": [1009999999999], "structures_by_id": {}},
                },
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "jumpCloneSvc", "method": "CloneJump", "args": "(1,)", "error": "UserError('StructureServiceAccessDenied', {})"},
                "",
                ui_state={
                    "session": {"charid": 42, "solarsystemid": 30004759, "structureid": healthy_id},
                    "structures_state": {"solar_system_id": 30004759, "structures_by_id": {str(healthy_id): {**structures[str(healthy_id)], "online_services": []}}},
                },
            )
        )
        destroyed_state = {
            "session": {"charid": 42, "solarsystemid": 30004759, "structureid": 1001000001088, "shipid": 2002},
            "space": {"in_space": True, "solar_system_id": 30004759},
            "structures_state": {
                "solar_system_id": 30004759,
                "structures_by_id": {
                    "1001000001088": {"structure_id": 1001000001088, "type_id": 35832, "group_id": 1657, "solar_system_id": 30004759, "state": "Destroyed", "state_id": 0}
                },
            },
        }
        for svc, meth, args_s in (
            ("marketProxy", "PlaceBuyOrder", "(1001000001088, 34, 5.0, 1)"),
            ("industryManager", "InstallJob", "({'blueprintTypeID': 687},)"),
            ("reprocessingSvc", "Reprocess", "([777001],)"),
            ("repairSvc", "RepairItemsInStructure", "([777001],)"),
            ("jumpCloneSvc", "InstallCloneInStation", "()"),
            ("jumpCloneSvc", "InstallCloneInStructure", "()"),
            ("structureControl", "TakeControl", "(1001000001088,)"),
        ):
            self.assertFalse(
                self.oracle.is_expected_user_error(
                    {"service": svc, "method": meth, "args": args_s, "error": "UserError('StructureServiceAccessDenied', {})"},
                    "",
                    ui_state=destroyed_state,
                ),
                f"Destroyed {svc}.{meth} falsely exempted StructureServiceAccessDenied",
            )
        in_space_selected_flex = {
            "session": {"charid": 42, "solarsystemid": 30004759, "shipid": 2002},
            "space": {"in_space": True, "solar_system_id": 30004759, "selected_item": {"item_id": 1001000001003, "type_id": 35841, "category_id": 65}},
            "structures_state": {
                "solar_system_id": 30004759,
                "structures_by_id": {"1001000001003": {"structure_id": 1001000001003, "type_id": 35841, "group_id": 2017, "solar_system_id": 30004759, "state": "ShieldVulnerable"}},
            },
        }
        for state_obj in (docked_nocore, in_space_selected_nocore, in_space_selected_flex):
            for e_key in (
                "StructureNotDockable",
                "NotDockable",
                "QuantumCoreRequired",
                "StructureNotOperational",
                "StructureServiceAccessDenied",
                "StructureServiceUnavailable",
            ):
                self.assertFalse(
                    self.oracle.is_expected_user_error(
                        {"error": f"UserError('{e_key}', {{}})"},
                        "",
                        ui_state=state_obj,
                        action={},
                    )
                )

        # BF-1539-T3D-01: CharacterCheckService rejects stale power_state=='not_operational' when state is explicitly ShieldVulnerable+cored
        shield_not_op_check_state = {
            "session": {"charid": 42, "solarsystemid": 30004759, "structureid": 1001000001020, "shipid": 2002},
            "space": {"in_space": False, "solar_system_id": 30004759},
            "structures_state": {
                "solar_system_id": 30004759,
                "dockable_structures_loaded": True,
                "structures_by_id": {
                    "1001000001020": {
                        "structure_id": 1001000001020,
                        "type_id": 35832,
                        "group_id": 1657,
                        "solar_system_id": 30004759,
                        "state": "ShieldVulnerable",
                        "state_id": 110,
                        "quantum_core_installed": True,
                        "power_state": "not_operational",
                        "online_services": ["market", "medical"],
                        "docking_allowed": True,
                    }
                },
            },
        }
        for svc_id, chk_err in (
            (1, "StructureDockingDenied"),
            (1, "StructureServiceAccessDenied"),
            (2, "StructureServiceAccessDenied"),
            (2, "StructureServiceUnavailable"),
            (3, "StructureServiceUnavailable"),
            (5, "StructureServiceAccessDenied"),
            (6, "StructureServiceAccessDenied"),
        ):
            self.assertFalse(
                self.oracle.is_expected_user_error(
                    {"service": "structureSettings", "method": "CharacterCheckService", "args": f"(1001000001020, {svc_id})", "error": f"UserError('{chk_err}', {{}})"},
                    "",
                    ui_state=shield_not_op_check_state,
                )
            )

        # BF-1539-T3D-02: Conflicting same-step flight_recorder kwargs (online=True vs online=False) fail closed
        conflicting_fr = {
            "macho_exceptions": [
                {"service": "invbroker", "method": "Add", "args": "(777004, 2002, 164)", "kwargs": {"online": True}, "error": "UserError('QuantumCoreRequired', {})"},
                {"service": "invbroker", "method": "Add", "args": "(777004, 2002, 164)", "kwargs": {"online": False}, "error": "UserError('QuantumCoreRequired', {})"},
            ],
            "macho_calls": [],
        }
        self.assertFalse(
            self.oracle.is_expected_user_error(
                "UserError('QuantumCoreRequired', {})",
                "",
                ui_state=mod_shield_uncored,
                flight_recorder=conflicting_fr,
            )
        )

        # BF-1539-T3D-03: Flight-recorder cat-66 structure modules without container_id and MultiAdd/Add without non-structure shipid fail closed
        for slot_f in (27, 92, 125):
            for fit_err in ("QuantumCoreRequired", "CannotUseFittingInStructureWithoutDeed", "StructureNotOperational", "StructureServiceAccessDenied", "StructureServiceUnavailable"):
                self.assertFalse(
                    self.oracle.is_expected_user_error(
                        {"service": "invbroker", "method": "Add", "args": f"(777004, 2002, {slot_f})", "error": f"UserError('{fit_err}', {{}})"},
                        "",
                        ui_state=mod_state,
                    )
                )
        for bad_sess in (
            {"charid": 42, "solarsystemid": 30004759, "structureid": nocore_id, "shipid": nocore_id},
            {"charid": 42, "solarsystemid": 30004759, "structureid": nocore_id},
        ):
            bad_ship_fx = {**mod_state, "session": bad_sess}
            for bad_fit_call in (
                {"service": "invbroker", "method": "MultiAdd", "args": "([777001], 2002, 0)", "error": "UserError('QuantumCoreRequired', {})"},
                {"service": "invbroker", "method": "MultiAdd", "args": "([777001], 2002, 0)", "error": "UserError('CannotUseFittingInStructureWithoutDeed', {})"},
                {"service": "invbroker", "method": "Add", "args": "(777001, 2002, 27)", "error": "UserError('QuantumCoreRequired', {})"},
            ):
                self.assertFalse(self.oracle.is_expected_user_error(bad_fit_call, "", ui_state=bad_ship_fx))

        # BF-1539-T3D-04: Docked ship fitting ignores per-character acl_denied=True when denied_services does not disable fitting
        per_char_acl_only_state = {
            **mod_state,
            "structures_state": {
                **mod_state["structures_state"],
                "current_structure_id": acl_online_id,
                "structures_by_id": {
                    **structures,
                    str(acl_online_id): {
                        **structures[str(acl_online_id)],
                        "acl_denied": True,
                        "docking_allowed": False,
                        "denied_services": ["offices"],
                    },
                },
            },
            "session": {"charid": 42, "solarsystemid": 30004759, "structureid": acl_online_id, "shipid": 2002},
        }
        for bad_fit_acl_call in (
            {"service": "invbroker", "method": "Add", "args": "(777001, 2002, 27)", "error": "UserError('StructureServiceUnavailable', {})"},
            {"service": "invbroker", "method": "Add", "args": "(777001, 2002, 27)", "error": "UserError('StructureServiceAccessDenied', {})"},
            {"service": "invbroker", "method": "MultiAdd", "args": "([777001], 2002, 0)", "error": "UserError('StructureServiceUnavailable', {})"},
            {"service": "fittingMgr", "method": "TryFit", "args": "()", "error": "UserError('StructureServiceAccessDenied', {})"},
        ):
            self.assertFalse(self.oracle.is_expected_user_error(bad_fit_acl_call, "", ui_state=per_char_acl_only_state))

        # BF-1539-T3D-R10-01: Poisoned action['service']/['structure_service'] NEVER overrides concrete RPCs
        for p_act in ({"service": "offices"}, {"structure_service": "docking"}, {"service": "reprocessing"}, {"service": "repair"}, {"service": "fitting"}):
            for bad_concrete_call in (
                {"service": "structureSettings", "method": "CharacterCheckService", "args": f"({shield_uncored_id},)", "error": "UserError('StructureServiceUnavailable', {})"},
                {"service": "structureSettings", "method": "CharacterCheckService", "args": f"({shield_uncored_id},)", "error": "UserError('StructureDockingDenied', {})"},
                {"service": "structureSettings", "method": "CharacterCheckService", "args": f"({shield_uncored_id}, 9999)", "error": "UserError('StructureServiceAccessDenied', {})"},
                {"service": "invbroker", "method": "MultiAdd", "args": "([777001], 2002)", "error": "UserError('CannotRepairInStructureWithoutDeed', {})"},
                {"service": "structureServices", "method": "ActivateStructureService", "args": f"({shield_uncored_id}, 9999)", "error": "UserError('CannotUseFittingInStructureWithoutDeed', {})"},
                {"service": "structureServices", "method": "ActivateStructureService", "args": f"({shield_uncored_id}, 9999)", "error": "UserError('CannotRepairInStructureWithoutDeed', {})"},
            ):
                self.assertFalse(
                    self.oracle.is_expected_user_error(bad_concrete_call, "", ui_state=mod_shield_uncored, action=p_act)
                )
            for bad_multiadd_acl in (
                {"service": "invbroker", "method": "MultiAdd", "args": "([777001], 2002)", "error": "UserError('StructureServiceUnavailable', {})"},
                {"service": "invbroker", "method": "MultiAdd", "args": "([777001], 2002)", "error": "UserError('StructureServiceAccessDenied', {})"},
            ):
                self.assertFalse(
                    self.oracle.is_expected_user_error(bad_multiadd_acl, "", ui_state=per_char_acl_only_state, action=p_act)
                )

        # BF-1539-T3D-R10-02: Ship-bound container_id == 2002 resolves docked session structureid across QuantumCoreRequired, StructureNotOperational, and StructureServiceAccessDenied
        for ship_cid_call, ship_cid_fx, exp_k in (
            ({"service": "invbroker", "method": "Add", "args": "(777001, 2002, 0)", "container_id": 2002, "error": "UserError('QuantumCoreRequired', {})"}, mod_state, "QuantumCoreRequired"),
            ({"service": "invbroker", "method": "Add", "args": "(777001, 2002, 27)", "container_id": 2002, "error": "UserError('CannotUseFittingInStructureWithoutDeed', {})"}, mod_state, "QuantumCoreRequired"),
            ({"service": "invbroker", "method": "MultiAdd", "args": "([777001], 2002)", "container_id": 2002, "error": "UserError('QuantumCoreRequired', {})"}, mod_state, "QuantumCoreRequired"),
            ({"service": "invbroker", "method": "MultiAdd", "args": "([777001], 2002, 0)", "container_id": 2002, "error": "UserError('CannotUseFittingInStructureWithoutDeed', {})"}, mod_state, "QuantumCoreRequired"),
            (
                {"service": "invbroker", "method": "Add", "args": "(777001, 2002, 27)", "container_id": 2002, "error": "UserError('StructureNotOperational', {})"},
                {**mod_state, "session": {"charid": 42, "solarsystemid": 30004759, "structureid": unanchored_id, "shipid": 2002}},
                "StructureNotOperational",
            ),
            (
                {"service": "invbroker", "method": "MultiAdd", "args": "([777001], 2002, 0)", "container_id": 2002, "error": "UserError('StructureServiceAccessDenied', {})"},
                {
                    **mod_state,
                    "session": {"charid": 42, "solarsystemid": 30004759, "structureid": acl_online_id, "shipid": 2002},
                    "structures_state": {
                        **mod_state["structures_state"],
                        "current_structure_id": acl_online_id,
                        "structures_by_id": {
                            **structures,
                            str(acl_online_id): {
                                **structures[str(acl_online_id)],
                                "denied_services": ["fitting"],
                            },
                        },
                    },
                },
                "StructureServiceAccessDenied",
            ),
        ):
            self._assert_verified(ship_cid_call, ship_cid_fx, expected_key=exp_k)

        # BF-1539-T3D-R11-01: Concrete RPCs ignore action online/flag/container_id hints, and 1-arg SetModuleOnline never routes docked ship calls to structureid
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "invbroker", "method": "Add", "args": "(777004, 2002, 164)", "kwargs": {}, "error": "UserError('QuantumCoreRequired', {})"},
                "",
                ui_state=mod_shield_uncored,
                action={"online": True},
            )
        )
        for bad_2arg_call, bad_2arg_act in (
            ({"service": "invbroker", "method": "Add", "args": "(777001, 2002)", "error": "UserError('QuantumCoreRequired', {})"}, {"flag": 27}),
            ({"service": "invbroker", "method": "Add", "args": "(777004, 2002)", "error": "UserError('QuantumCoreRequired', {})"}, {"flag": 164, "online": True}),
            ({"service": "invbroker", "method": "Add", "args": "(777004, 2002)", "error": "UserError('StructureServiceUnavailable', {})"}, {"flag": 164, "online": True}),
        ):
            self.assertFalse(self.oracle.is_expected_user_error(bad_2arg_call, "", ui_state=mod_shield_uncored, action=bad_2arg_act))
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "dogmaIM", "method": "SetModuleOnline", "args": "(1001000005001, 80003)", "error": "UserError('QuantumCoreRequired', {})"},
                "",
                ui_state={**mod_shield_uncored, "inventory_state": {"item_metadata_by_id": {"80003": {"type_id": 35921, "group_id": 1327, "category_id": 66, "flag": 27}}}},
                action={"flag": 164},
            )
        )
        docked_svc_mod_fx = {
            **mod_shield_uncored,
            "inventory_state": {"item_metadata_by_id": {"80002": {"type_id": 35894, "group_id": 1321, "category_id": 66, "flag": 164, "location_id": shield_uncored_id}}},
        }
        for args_1arg in ("(80002,)", "(80002, 'online')"):
            for err_k in ("QuantumCoreRequired", "StructureServiceUnavailable"):
                self.assertFalse(
                    self.oracle.is_expected_user_error(
                        {"service": "dogmaIM", "method": "SetModuleOnline", "args": args_1arg, "container_id": shield_uncored_id, "error": f"UserError('{err_k}', {{}})"},
                        "",
                        ui_state=docked_svc_mod_fx,
                        action={"container_id": shield_uncored_id},
                    )
                )

        # BF-1539-T3D-R11-02: SetModuleOnline requires confirmed flag 164..=171 and matching location_id when present
        bad_svc_mod_meta = {
            **mod_shield_uncored,
            "inventory_state": {
                "item_metadata_by_id": {
                    "80004": {"type_id": 35894, "group_id": 1321, "category_id": 66},
                    "80005": {"type_id": 35894, "group_id": 1321, "category_id": 66, "flag_id": None},
                    "80006": {"type_id": 35894, "group_id": 1321, "category_id": 66, "flag": 164, "location_id": healthy_id},
                }
            },
        }
        for bad_mid in (80004, 80005, 80006):
            for err_k in ("QuantumCoreRequired", "StructureServiceUnavailable"):
                self.assertFalse(
                    self.oracle.is_expected_user_error(
                        {"service": "dogmaIM", "method": "SetModuleOnline", "args": f"({shield_uncored_id}, {bad_mid})", "error": f"UserError('{err_k}', {{}})"},
                        "",
                        ui_state=bad_svc_mod_meta,
                    )
                )

        # BF-1539-T3D-R11-03: Explicit ship fitting slots (11..=34, 92..=94, 125..=132) fail closed when item_metadata_by_id omits the item
        for bad_slot in (27, 92, 125):
            for err_k in ("QuantumCoreRequired", "CannotUseFittingInStructureWithoutDeed", "StructureNotOperational", "StructureServiceAccessDenied", "StructureServiceUnavailable"):
                self.assertFalse(
                    self.oracle.is_expected_user_error(
                        {"service": "invbroker", "method": "Add", "args": f"(777099, 2002, {bad_slot})", "error": f"UserError('{err_k}', {{}})"},
                        "",
                        ui_state=mod_state,
                    )
                )

        # BF-1539-T3D-R11-04: TakeControl/BoardStructure enforce dock (non-FLEX) and undocked same-system active-ship (FLEX) preconditions
        for non_docked_citadel in (in_space_selected_nocore, docked_jita):
            for ctrl_m in ("TakeControl", "BoardStructure"):
                self.assertFalse(
                    self.oracle.is_expected_user_error(
                        {"service": "structureControl", "method": ctrl_m, "args": f"({nocore_id},)", "error": "UserError('StructureNotOperational', {})"},
                        "",
                        ui_state=non_docked_citadel,
                    )
                )
        flex_deploy_vuln_sid = 1001000001999
        flex_st = {"structure_id": flex_deploy_vuln_sid, "type_id": 35841, "group_id": 2017, "solar_system_id": 30004759, "state": "DeployVulnerable", "state_id": 116}
        flex_ctrl_ok_fx = {
            "session": {"charid": 42, "solarsystemid": 30004759, "shipid": 2002},
            "space": {"in_space": True, "solar_system_id": 30004759},
            "structures_state": {"solar_system_id": 30004759, "structures_by_id": {str(flex_deploy_vuln_sid): flex_st}},
        }
        self._assert_verified(
            {"service": "structureControl", "method": "TakeControl", "args": f"({flex_deploy_vuln_sid},)", "error": "UserError('StructureNotOperational', {})"},
            flex_ctrl_ok_fx,
            expected_key="StructureNotOperational",
        )
        for bad_flex_ctrl_fx in (
            {**flex_ctrl_ok_fx, "session": {"charid": 42, "solarsystemid": 30000142, "shipid": 2002}, "space": {"in_space": True, "solar_system_id": 30000142}},
            {**flex_ctrl_ok_fx, "session": {"charid": 42, "solarsystemid": 30004759, "structureid": nocore_id, "shipid": 2002}, "space": {"in_space": False, "solar_system_id": 30004759}},
            {**flex_ctrl_ok_fx, "session": {"charid": 42, "solarsystemid": 30004759}},
            {**flex_ctrl_ok_fx, "session": {"charid": 42, "solarsystemid": 30004759, "shipid": flex_deploy_vuln_sid}},
        ):
            self.assertFalse(
                self.oracle.is_expected_user_error(
                    {"service": "structureControl", "method": "TakeControl", "args": f"({flex_deploy_vuln_sid},)", "error": "UserError('StructureNotOperational', {})"},
                    "",
                    ui_state=bad_flex_ctrl_fx,
                )
            )

        # BF-1539-T3D-R12-01: Concrete RPCs never inherit action item_id/module_id, structure_id/target_id, or deploy type/group/category/rig_size hints
        ctrl_uncored_both_mods = {
            **mod_shield_uncored,
            "session": {"charid": 42, "solarsystemid": 30004759, "structureid": shield_uncored_id, "shipid": shield_uncored_id},
            "inventory_state": {
                "item_metadata_by_id": {
                    "80002": {"type_id": 35894, "group_id": 1321, "category_id": 66, "flag": 164, "location_id": shield_uncored_id},
                    "80003": {"type_id": 35921, "group_id": 1327, "category_id": 66, "flag": 27, "location_id": shield_uncored_id},
                }
            },
        }
        for err_k in ("QuantumCoreRequired", "StructureServiceUnavailable"):
            self.assertFalse(
                self.oracle.is_expected_user_error(
                    {"service": "dogmaIM", "method": "SetModuleOnline", "args": "(80003, 'online')", "error": f"UserError('{err_k}', {{}})"},
                    "",
                    ui_state=ctrl_uncored_both_mods,
                    action={"type": "click_widget", "item_id": 80002, "module_id": 80002},
                )
            )
        docked_healthy_fx = {
            **mod_state,
            "session": {"charid": 42, "solarsystemid": 30004759, "structureid": healthy_id, "shipid": 2002},
            "structures_state": {
                **mod_state["structures_state"],
                "current_structure_id": healthy_id,
            },
        }
        for err_k in ("StructureServiceAccessDenied", "StructureServiceUnavailable"):
            self.assertFalse(
                self.oracle.is_expected_user_error(
                    {"service": "structureSettings", "method": "CharacterCheckService", "args": "(2,)", "error": f"UserError('{err_k}', {{}})"},
                    "",
                    ui_state=docked_healthy_fx,
                    action={"type": "click_widget", "structure_id": acl_online_id, "target_id": shield_uncored_id},
                )
            )
        upwell_hint_leak_state = {
            "session": {"charid": 42, "solarsystemid": 30004759, "shipid": 2002},
            "space": {
                "in_space": True,
                "solar_system_id": 30004759,
                "deployment_min_distances": {"station_center_m": 2000000.0, "gate_center_m": 2000000.0, "structure_center_m": 2000000.0},
                "deployment_entity": {"is_deploying": True, "type_id": 35834, "anchor_min_distances": {"station_center_m": 100000.0}},
            },
            "structures_state": {
                "solar_system_id": 30004759,
                "structures_by_id": {"1001000001031": {"structure_id": 1001000001031, "type_id": 35834, "group_id": 1657, "rig_size": 4, "solar_system_id": 30004759, "state": "ShieldVulnerable"}},
            },
        }
        mobile_hint_leak_state = {
            "session": {"charid": 42, "solarsystemid": 30004759, "shipid": 2002},
            "space": {
                "in_space": True,
                "solar_system_id": 30004759,
                "deployment_min_distances": {
                    "gate_center_m": 65000.0,
                    "structure_center_m": 30000.0,
                    "celestial_center_m": 4000.0,
                    "group_min_center_m": {"1246": 4000.0},
                },
            },
        }
        for dep_call, dep_fx, dep_act in (
            (
                {"service": "structureDeployment", "method": "Anchor", "args": "(1000000999,)", "error": "UserError('KeepstarPerSystemLimit', {})"},
                upwell_hint_leak_state,
                {"type": "click_widget", "type_id": 35834, "group_id": 1657, "category_id": 65, "rig_size": 4},
            ),
            (
                {"service": "structureDeployment", "method": "Anchor", "args": "(1000000999,)", "error": "UserError('TooCloseToStructureOrStation', {})"},
                upwell_hint_leak_state,
                {"type": "click_widget", "type_id": 35834, "group_id": 1657, "category_id": 65, "rig_size": 4},
            ),
            (
                {"service": "stationSvc", "method": "DeployItem", "args": "(7000099,)", "error": "UserError('DeploymentTooCloseToGate', {})"},
                mobile_hint_leak_state,
                {"type": "click_widget", "group_id": 1275, "category_id": 22},
            ),
            (
                {"service": "stationSvc", "method": "DeployItem", "args": "(7000099,)", "error": "UserError('DeploymentTooCloseToStructure', {})"},
                mobile_hint_leak_state,
                {"type": "click_widget", "group_id": 1275, "category_id": 22},
            ),
            (
                {"service": "stationSvc", "method": "DeployItem", "args": "(7000099,)", "error": "UserError('DeploymentTooCloseToCelestial', {})"},
                mobile_hint_leak_state,
                {"type": "click_widget", "group_id": 1246, "category_id": 22},
            ),
            (
                {"service": "stationSvc", "method": "DeployItem", "args": "(7000099,)", "error": "UserError('DeploymentTooCloseToSameType', {})"},
                mobile_hint_leak_state,
                {"type": "click_widget", "group_id": 1246, "category_id": 22},
            ),
        ):
            self.assertFalse(
                self.oracle.is_expected_user_error(dep_call, "", ui_state=dep_fx, action=dep_act)
            )

        # BF-1539-T3D-R12-02: Sparse service-module metadata fails closed, and 2-arg SetModuleOnline(mod_id, 'online') piloting FLEX in space resolves session.shipid
        for sparse_rec in (
            {"flag": 164},
            {"category_id": 66, "flag": 164},
            {"flag": 164, "location_id": shield_uncored_id},
        ):
            sparse_fx = {
                **mod_shield_uncored,
                "inventory_state": {"item_metadata_by_id": {"80010": sparse_rec}},
            }
            for err_k in ("QuantumCoreRequired", "StructureServiceUnavailable"):
                self.assertFalse(
                    self.oracle.is_expected_user_error(
                        {"service": "dogmaIM", "method": "SetModuleOnline", "args": f"({shield_uncored_id}, 80010)", "error": f"UserError('{err_k}', {{}})"},
                        "",
                        ui_state=sparse_fx,
                    )
                )
        flex_uncored_sid = 1001000001998
        big_svc_mod_id = 1001000080002
        flex_pilot_space_fx = {
            "session": {"charid": 42, "solarsystemid": 30004759, "shipid": flex_uncored_sid},
            "space": {"in_space": True, "solar_system_id": 30004759},
            "structures_state": {
                "solar_system_id": 30004759,
                "structures_by_id": {
                    str(flex_uncored_sid): {
                        "structure_id": flex_uncored_sid,
                        "type_id": 35841,
                        "group_id": 2017,
                        "solar_system_id": 30004759,
                        "state": "ShieldVulnerable",
                        "state_id": 110,
                        "quantum_core_installed": False,
                        "online_services": [],
                    }
                },
            },
            "inventory_state": {
                "item_metadata_by_id": {
                    "80002": {"type_id": 35894, "group_id": 1321, "category_id": 66, "flag": 164, "location_id": flex_uncored_sid},
                    str(big_svc_mod_id): {"type_id": 35894, "group_id": 1321, "category_id": 66, "flag": 164, "location_id": flex_uncored_sid},
                    "80003": {"type_id": 35921, "group_id": 1327, "category_id": 66, "flag": 27, "location_id": flex_uncored_sid},
                }
            },
        }
        for svc_mid in (80002, big_svc_mod_id):
            self._assert_verified(
                {"service": "dogmaIM", "method": "SetModuleOnline", "args": f"({svc_mid}, 'online')", "error": "UserError('QuantumCoreRequired', {})"},
                flex_pilot_space_fx,
                expected_key="QuantumCoreRequired",
            )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "dogmaIM", "method": "SetModuleOnline", "args": "(80003, 'online')", "error": "UserError('QuantumCoreRequired', {})"},
                "",
                ui_state=flex_pilot_space_fx,
            )
        )


class TestTrack3eZeroUserErrorMarkers(unittest.TestCase):
    oracle = playtester.PlaytesterBugOracle

    def _assert_verified(self, err_obj, ui_state, *, expected_key, action=None, expected_text=""):
        ok, det = self.oracle.classify_expected_user_error(
            err_obj, expected_text, ui_state=ui_state, action=action
        )
        self.assertTrue(ok, f"Expected pass for {expected_key}, got det={det}, err={err_obj}")
        self.assertIsInstance(det, dict)
        self.assertEqual(det.get("key"), expected_key)
        self.assertEqual(det.get("mechanism"), "precondition_verified")
        self.assertIs(det.get("verified"), True)
        return det

    def test_courier_not_at_destination_station_contract_and_mission(self):
        c_err = {
            "service": "contractProxy",
            "method": "CompleteContract",
            "args": "(5501,)",
            "error": "UserError('CourierNotAtDestinationStation', {})",
        }
        wrong_dock_fx = {
            "session": {"charid": 42, "stationid": 60003760},
            "contracts_state": {
                "contracts_by_id": {
                    "5501": {"contract_id": 5501, "contract_type": "Courier", "status": "InProgress", "end_station_id": 60008494, "acceptor_id": 42}
                }
            },
        }
        self._assert_verified(c_err, wrong_dock_fx, expected_key="CourierNotAtDestinationStation")
        # Omitted acceptor_id, different acceptor_id (issuer/non-acceptor), or for_corp MUST fail closed (ContractOwnershipViolation first)
        for bad_c in (
            {"contract_id": 5501, "contract_type": "Courier", "status": "InProgress", "end_station_id": 60008494},
            {"contract_id": 5501, "contract_type": "Courier", "status": "InProgress", "end_station_id": 60008494, "acceptor_id": 99},
            {"contract_id": 5501, "contract_type": "Courier", "status": "InProgress", "end_station_id": 60008494, "acceptor_id": 42, "for_corp": True},
        ):
            self.assertFalse(
                self.oracle.is_expected_user_error(
                    c_err,
                    "",
                    ui_state={"session": {"charid": 42, "stationid": 60003760}, "contracts_state": {"contracts_by_id": {"5501": bad_c}}},
                )
            )

        # Contradictions & missing state/metadata fail closed
        at_dest_fx = {
            "session": {"charid": 42, "stationid": 60008494},
            "contracts_state": wrong_dock_fx["contracts_state"],
        }
        self.assertFalse(self.oracle.is_expected_user_error(c_err, "", ui_state=at_dest_fx))
        self.assertFalse(self.oracle.is_expected_user_error(c_err, "", ui_state={"session": {"charid": 42, "stationid": 60003760}}))
        self.assertFalse(self.oracle.is_expected_user_error(c_err, "CourierNotAtDestinationStation", ui_state=None))
        # Unrelated contract method or omitted contract_type/status fails closed
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {**c_err, "method": "CreateContract"},
                "",
                ui_state=wrong_dock_fx,
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                c_err,
                "",
                ui_state={
                    "session": {"charid": 42, "stationid": 60003760},
                    "contracts_state": {"contracts_by_id": {"5501": {"contract_id": 5501, "end_station_id": 60008494}}},
                },
            )
        )

        # Courier mission completion via agentMgr.DoAction(6, agentID, missionID) requires agent co-location
        m_err = {
            "service": "agentMgr",
            "method": "DoAction",
            "args": "(6, 3020034, 7701)",
            "error": "UserError('CustomInfo', {'info': 'CourierNotAtDestinationStation: destination station 60008494'})",
        }
        m_fx = {
            "session": {"charid": 42, "solarsystemid2": 30000142, "stationid": 60003760},
            "agents_state": {
                "agents_by_id": {
                    "3020034": {"agent_id": 3020034, "solar_system_id": 30000142, "station_id": 60003760}
                },
                "missions_by_id": {
                    "7701": {"mission_id": 7701, "agent_id": 3020034, "is_courier": True, "dest_station_id": 60008494}
                },
            },
        }
        self._assert_verified(m_err, m_fx, expected_key="CourierNotAtDestinationStation")
        m_at_dest = {"session": {"charid": 42, "solarsystemid2": 30000142, "stationid": 60008494}, "agents_state": m_fx["agents_state"]}
        self.assertFalse(self.oracle.is_expected_user_error(m_err, "", ui_state=m_at_dest))
        # Missing agents_by_id, undocked, unrelated third station, or different system must FAIL CLOSED (Rust emits AgentNotCoLocated)
        self.assertFalse(
            self.oracle.is_expected_user_error(
                m_err,
                "",
                ui_state={"session": {"charid": 42, "solarsystemid2": 30000142, "stationid": 60003760}, "agents_state": {"missions_by_id": m_fx["agents_state"]["missions_by_id"]}},
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                m_err,
                "",
                ui_state={"session": {"charid": 42, "solarsystemid": 30000142}, "agents_state": m_fx["agents_state"]},
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                m_err,
                "",
                ui_state={"session": {"charid": 42, "solarsystemid2": 30000142, "stationid": 60004000}, "agents_state": m_fx["agents_state"]},
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                m_err,
                "",
                ui_state={"session": {"charid": 42, "solarsystemid2": 30000144, "stationid": 60003760}, "agents_state": m_fx["agents_state"]},
            )
        )
        # In-space courier agent within 2500 m center distance passes; > 2500 m fails closed
        m_space_near = {
            "session": {"charid": 42, "solarsystemid": 30000142},
            "agents_state": {
                "agents_by_id": {"3020034": {"agent_id": 3020034, "solar_system_id": 30000142, "station_id": None}},
                "missions_by_id": m_fx["agents_state"]["missions_by_id"],
            },
            "space": {"in_space": True, "ego": {"radius_m": 100.0}, "nearby_balls": [{"item_id": 3020034, "distance_m": 1500.0, "radius_m": 50.0}]},
        }
        self._assert_verified(m_err, m_space_near, expected_key="CourierNotAtDestinationStation")
        m_space_far = {
            **m_space_near,
            "space": {"in_space": True, "ego": {"radius_m": 100.0}, "nearby_balls": [{"item_id": 3020034, "distance_m": 3000.0, "radius_m": 50.0}]},
        }
        self.assertFalse(self.oracle.is_expected_user_error(m_err, "", ui_state=m_space_far))
        # Non-DoAction(6) and omitted is_courier fail closed
        self.assertFalse(self.oracle.is_expected_user_error({**m_err, "args": "(2, 3020034, 7701)"}, "", ui_state=m_fx))
        self.assertFalse(
            self.oracle.is_expected_user_error(
                m_err,
                "",
                ui_state={
                    "session": m_fx["session"],
                    "agents_state": {
                        "agents_by_id": m_fx["agents_state"]["agents_by_id"],
                        "missions_by_id": {"7701": {"mission_id": 7701, "agent_id": 3020034, "dest_station_id": 60008494}},
                    },
                },
            )
        )

    def test_item_cannot_be_contracted_courier_cargo_and_asset_safety_wrap(self):
        err_courier = {
            "service": "contractProxy",
            "method": "CreateContract",
            "args": "(1, 0, 0, 1440, 1, 60003760, 60003760, 1000.0, 0.0, 0.0, 't', 'd', [(91001, 1)], [], [], False)",
            "error": "UserError('ItemCannotBeContracted', {})",
        }
        courier_fx = {
            "session": {"charid": 42, "stationid": 60003760},
            "inventory_state": {
                "station_inventory_complete": True,
                "item_metadata_by_id": {
                    "91001": {"type_id": 34, "location_id": 60003760, "custom_name": "courier_cargo:42:7701"}
                },
            },
        }
        det = self._assert_verified(err_courier, courier_fx, expected_key="ItemCannotBeContracted")
        self.assertEqual(det.get("precondition"), "courier_mission_item_non_contractable")

        # Missing session charid fails closed
        self.assertFalse(
            self.oracle.is_expected_user_error(
                err_courier,
                "",
                ui_state={"inventory_state": courier_fx["inventory_state"]},
            )
        )

        # Concrete RPC must NOT inherit action.item_id
        self.assertFalse(
            self.oracle.is_expected_user_error(
                err_courier,
                "",
                ui_state={"session": {"charid": 42}, "inventory_state": {"item_metadata_by_id": {"99999": {"type_id": 60, "is_asset_safety_wrap": True}, "91001": {"type_id": 34, "location_id": 60003760}}}},
                action={"type": "click_widget", "item_id": 99999},
            )
        )

        # Empty RPC context must fail closed
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"error": "UserError('ItemCannotBeContracted', {})", "args": "(1, 0, 0, 1440, 1, 60003760, 60003760, 1000.0, 0.0, 0.0, 't', 'd', [(91001, 1)], [], [], False)"},
                "",
                ui_state=courier_fx,
            )
        )

        # Direct Asset Safety wrap (type_id=60) cannot be contracted; direct child inside wrap returns ItemInsideContainer (must fail closed)
        err_wrap = {
            "service": "contractProxy",
            "method": "CreateContract",
            "args": "(1, 0, 0, 1440, 1, 60003760, 60003760, 1000.0, 0.0, 0.0, 't', 'd', [91000], [], [], False)",
            "error": "UserError('CustomInfo', {'info': 'ItemCannotBeContracted: Item 91000 is an Asset Safety wrap'})",
        }
        wrap_fx = {
            "session": {"charid": 42, "stationid": 60003760},
            "inventory_state": {
                "station_inventory_complete": True,
                "item_metadata_by_id": {
                    "91000": {"type_id": 60, "location_id": 60003760, "is_asset_safety_wrap": True},
                    "91002": {"type_id": 587, "location_id": 91000},
                },
            },
        }
        det_w = self._assert_verified(err_wrap, wrap_fx, expected_key="ItemCannotBeContracted")
        self.assertEqual(det_w.get("precondition"), "asset_safety_wrap_non_contractable")
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {**err_wrap, "args": "(1, 0, 0, 1440, 1, 60003760, 60003760, 1000.0, 0.0, 0.0, 't', 'd', [91002], [], [], False)"},
                "",
                ui_state=wrap_fx,
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                err_wrap,
                "",
                ui_state={"session": {"charid": 42}, "inventory_state": {"item_metadata_by_id": {"91002": {"type_id": 587, "location_id": 60003760}}}},
            )
        )
        # Courier contracts (type 3 / 'Courier') check CannotContractNonEmptyContainer BEFORE ItemCannotBeContracted
        courier_non_empty_wrap_err = {
            "service": "contractProxy",
            "method": "CreateContract",
            "args": "(3, 0, 0, 1440, 1, 60003760, 60008494, 1000.0, 0.0, 0.0, 't', 'd', [91000], [], [], False)",
            "error": "UserError('ItemCannotBeContracted', {})",
        }
        self.assertFalse(self.oracle.is_expected_user_error(courier_non_empty_wrap_err, "", ui_state=wrap_fx))
        # Empty wrap on Courier contract with omitted/incomplete station_inventory_complete MUST fail closed
        empty_wrap_missing_comp_fx = {
            "session": {"charid": 42, "stationid": 60003760},
            "inventory_state": {
                "item_metadata_by_id": {
                    "91000": {"type_id": 60, "location_id": 60003760, "is_asset_safety_wrap": True},
                }
            },
        }
        self.assertFalse(self.oracle.is_expected_user_error(courier_non_empty_wrap_err, "", ui_state=empty_wrap_missing_comp_fx))
        self._assert_verified(
            courier_non_empty_wrap_err,
            {
                "session": {"charid": 42, "stationid": 60003760},
                "inventory_state": {**empty_wrap_missing_comp_fx["inventory_state"], "station_inventory_complete": True},
            },
            expected_key="ItemCannotBeContracted",
        )
        courier_container_with_cargo_fx = {
            "session": {"charid": 42, "stationid": 60003760},
            "inventory_state": {
                "station_inventory_complete": True,
                "item_metadata_by_id": {
                    "91005": {"type_id": 23, "group_id": 12, "location_id": 60003760},
                    "91001": {"type_id": 34, "location_id": 91005, "custom_name": "courier_cargo:42:7701"},
                },
            },
        }
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {**courier_non_empty_wrap_err, "args": "({'contractType': 'Courier', 'itemList': [91005]},)"},
                "",
                ui_state=courier_container_with_cargo_fx,
            )
        )
        # ItemExchange inside container CAN reach ItemCannotBeContracted, and empty courier item on Courier still verifies
        self._assert_verified(
            {**err_courier, "args": "(3, 0, 0, 1440, 1, 60003760, 60008494, 1000.0, 0.0, 0.0, 't', 'd', [(91001, 1)], [], [], False)"},
            courier_fx,
            expected_key="ItemCannotBeContracted",
        )
        # F-02: ItemInsideContainer precedence aborts descendant traversal & subsequent candidates whenever candidate is inside container/wrap
        nested_wrap_ship_fx = {
            "session": {"charid": 42, "stationid": 60003760},
            "inventory_state": {
                "station_inventory_complete": True,
                "item_metadata_by_id": {
                    "91000": {"type_id": 60, "location_id": 60003760, "is_asset_safety_wrap": True},
                    "91002": {"type_id": 587, "location_id": 91000},
                    "91003": {"type_id": 34, "location_id": 91002, "in_asset_safety_wrap": True},
                },
            },
        }
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {**err_wrap, "args": "(1, 0, 0, 1440, 1, 60003760, 60003760, 1000.0, 0.0, 0.0, 't', 'd', [91002], [], [], False)"},
                "",
                ui_state=nested_wrap_ship_fx,
            )
        )
        nested_cont_ship_courier_fx = {
            "session": {"charid": 42, "stationid": 60003760},
            "inventory_state": {
                "station_inventory_complete": True,
                "item_metadata_by_id": {
                    "91000": {"type_id": 23, "group_id": 12, "location_id": 60003760},
                    "91002": {"type_id": 587, "location_id": 91000},
                    "91003": {"type_id": 34, "location_id": 91002, "custom_name": "courier_cargo:42:7701"},
                },
            },
        }
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {**err_courier, "args": "(1, 0, 0, 1440, 1, 60003760, 60003760, 1000.0, 0.0, 0.0, 't', 'd', [91002], [], [], False)"},
                "",
                ui_state=nested_cont_ship_courier_fx,
            )
        )
        # Multi-item [item_in_container, wrap] hits ItemInsideContainer on 91002 BEFORE reaching wrap 91000
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {**err_wrap, "args": "(1, 0, 0, 1440, 1, 60003760, 60003760, 1000.0, 0.0, 0.0, 't', 'd', [91002, 91000], [], [], False)"},
                "",
                ui_state=wrap_fx,
            )
        )
        # Conversely, direct candidate `courier_cargo:` inside container fires courier ItemCannotBeContracted (contracts_service.rs:968) BEFORE ItemInsideContainer (977)
        self._assert_verified(
            err_courier,
            {
                "session": {"charid": 42, "stationid": 60003760},
                "inventory_state": {
                    "station_inventory_complete": True,
                    "item_metadata_by_id": {
                        "91005": {"type_id": 23, "group_id": 12, "location_id": 60003760, "flag_id": 4},
                        "91001": {"type_id": 34, "location_id": 91005, "custom_name": "courier_cargo:42:7701"},
                    },
                },
            },
            expected_key="ItemCannotBeContracted",
        )
        # T3E-03: Rust CreateContract validates contractType, active ship, and direct-item location/flag BEFORE ItemCannotBeContracted
        for bad_ct_args in (
            "(99, 0, 0, 1440, 1, 60003760, 60003760, 1000.0, 0.0, 0.0, 't', 'd', [(91001, 1)], [], [], False)",
            "({'contractType': 'Loan', 'itemList': [91001]},)",
            "({'contractType': 'courier', 'itemList': [91001]},)",
            "({'itemList': [91001]},)",
        ):
            self.assertFalse(self.oracle.is_expected_user_error({**err_courier, "args": bad_ct_args}, "", ui_state=courier_fx))
        hangar_cont_courier_fx = {
            "session": {"charid": 42, "stationid": 60003760, "shipid": 99001},
            "inventory_state": {
                "station_inventory_complete": True,
                "item_metadata_by_id": {
                    "91005": {"type_id": 23, "group_id": 12, "location_id": 60003760, "flag_id": 4},
                    "91001": {"type_id": 34, "location_id": 91005, "flag_id": 4, "custom_name": "courier_cargo:42:7701"},
                },
            },
        }
        cont_courier_err = {**err_courier, "args": "(1, 0, 0, 1440, 1, 60003760, 60003760, 1000.0, 0.0, 0.0, 't', 'd', [91005], [], [], False)"}
        self._assert_verified(cont_courier_err, hangar_cont_courier_fx, expected_key="ItemCannotBeContracted")
        # Active ship as candidate OR descendant emits CannotContractActiveShip BEFORE ItemCannotBeContracted
        self.assertFalse(
            self.oracle.is_expected_user_error(
                cont_courier_err,
                "",
                ui_state={**hangar_cont_courier_fx, "session": {"charid": 42, "stationid": 60003760, "shipid": 91005}},
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                cont_courier_err,
                "",
                ui_state={
                    **hangar_cont_courier_fx,
                    "inventory_state": {
                        "station_inventory_complete": True,
                        "item_metadata_by_id": {
                            "91005": {"type_id": 23, "group_id": 12, "location_id": 60003760, "flag_id": 4},
                            "99001": {"type_id": 587, "location_id": 91005, "flag_id": 4},
                            "91001": {"type_id": 34, "location_id": 91005, "flag_id": 4, "custom_name": "courier_cargo:42:7701"},
                        },
                    },
                },
            )
        )
        # Non-hangar flag or wrong station on direct candidate fails closed BEFORE descendants or later candidates
        for bad_cand_meta in (
            {"type_id": 23, "group_id": 12, "location_id": 60003760, "flag_id": 5},
            {"type_id": 23, "group_id": 12, "location_id": 60003760, "flag_id": 116},
            {"type_id": 23, "group_id": 12, "location_id": 60008494, "flag_id": 4},
        ):
            self.assertFalse(
                self.oracle.is_expected_user_error(
                    cont_courier_err,
                    "",
                    ui_state={
                        "session": {"charid": 42, "stationid": 60003760},
                        "inventory_state": {
                            "station_inventory_complete": True,
                            "item_metadata_by_id": {
                                "91005": bad_cand_meta,
                                "91001": {"type_id": 34, "location_id": 91005, "flag_id": 4, "custom_name": "courier_cargo:42:7701"},
                            },
                        },
                    },
                )
            )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {**err_wrap, "args": "(1, 0, 0, 1440, 1, 60003760, 60003760, 1000.0, 0.0, 0.0, 't', 'd', [91005, 91000], [], [], False)"},
                "",
                ui_state={
                    "session": {"charid": 42, "stationid": 60003760},
                    "inventory_state": {
                        "station_inventory_complete": True,
                        "item_metadata_by_id": {
                            "91005": {"type_id": 34, "location_id": 60003760, "flag_id": 5},
                            "91000": {"type_id": 60, "location_id": 60003760, "is_asset_safety_wrap": True},
                        },
                    },
                },
            )
        )

    def test_industry_slots_full_bucket_and_skill_consistency(self):
        mfg_err = {
            "service": "industryManager",
            "method": "InstallJob",
            "args": "({'blueprintID': 8801, 'activityID': 1, 'runs': 1},)",
            "error": "UserError('CustomInfo', {'info': 'IndustrySlotsFull: Character 42 has used all 2/2 slots for activity 1'})",
        }
        full_fx = {
            "session": {"charid": 42, "stationid": 60003760},
            "skills_state": {"trained_skill_levels": {"3387": 1, "24625": 0, "3406": 0, "24624": 0}},
            "industry_state": {
                "jobs_loaded": True,
                "manufacturing_used": 2,
                "manufacturing_max": 2,
                "research_used": 0,
                "research_max": 1,
                "reactions_used": 0,
                "reactions_max": 1,
            },
        }
        self._assert_verified(mfg_err, full_fx, expected_key="IndustrySlotsFull")
        # TRACK3E-01: missing charid, undocked session, or non-dispatched service (industrySvc) must fail closed
        self.assertFalse(
            self.oracle.is_expected_user_error(
                mfg_err,
                "",
                ui_state={"session": {"charid": 42}, "skills_state": full_fx["skills_state"], "industry_state": full_fx["industry_state"]},
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                mfg_err,
                "",
                ui_state={"skills_state": full_fx["skills_state"], "industry_state": full_fx["industry_state"]},
            )
        )
        self.assertFalse(self.oracle.is_expected_user_error({**mfg_err, "service": "industrySvc"}, "", ui_state=full_fx))
        # Integer skill keys in trained_skill_levels must behave identically to string keys
        int_key_fx = {
            "session": full_fx["session"],
            "skills_state": {"trained_skill_levels": {3387: 1, 24625: 0, 3406: 0, 24624: 0}},
            "industry_state": full_fx["industry_state"],
        }
        self._assert_verified(mfg_err, int_key_fx, expected_key="IndustrySlotsFull")

        # Under cap, empty skills {}, unknown activityID=99, loaded=False, or research activity=4 fails closed
        under_cap_fx = {
            **full_fx,
            "industry_state": {**full_fx["industry_state"], "manufacturing_used": 1},
        }
        self.assertFalse(self.oracle.is_expected_user_error(mfg_err, "", ui_state=under_cap_fx))
        empty_skills_fx = {
            "skills_state": {"trained_skill_levels": {}},
            "industry_state": {**full_fx["industry_state"], "manufacturing_used": 1, "manufacturing_max": 1},
        }
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "industryManager", "method": "InstallJob", "args": "({'blueprintID': 8801, 'activityID': 1, 'runs': 1},)", "error": "UserError('IndustrySlotsFull', {})"},
                "",
                ui_state=empty_skills_fx,
            )
        )
        not_loaded_fx = {
            **full_fx,
            "industry_state": {**full_fx["industry_state"], "jobs_loaded": False},
        }
        self.assertFalse(self.oracle.is_expected_user_error(mfg_err, "", ui_state=not_loaded_fx))
        sci_mismatch_err = {
            "service": "industryManager",
            "method": "InstallJob",
            "args": "({'blueprintID': 8801, 'activityID': 4, 'runs': 1},)",
            "error": "UserError('IndustrySlotsFull', {})",
        }
        self.assertFalse(self.oracle.is_expected_user_error(sci_mismatch_err, "", ui_state=full_fx))
        bad_act_err = {
            "service": "industryManager",
            "method": "InstallJob",
            "args": "({'blueprintID': 8801, 'activityID': 99, 'runs': 1},)",
            "error": "UserError('IndustrySlotsFull', {})",
        }
        self.assertFalse(
            self.oracle.is_expected_user_error(
                bad_act_err,
                "",
                ui_state={**full_fx, "industry_state": {**full_fx["industry_state"], "research_used": 1}},
            )
        )
        # Current origin/main V24 industry slot UserErrors: MaxFactorySlotUsageReached (activity 1) & MaxResearchFacilitySlotUsageReached (3,4,5,8)
        v24_mfg_full_err = {
            "service": "industryManager",
            "method": "InstallJob",
            "args": "({'blueprintID': 8801, 'activityID': 1, 'runs': 1},)",
            "error": "UserError('MaxFactorySlotUsageReached', {'current': 2, 'max': 2})",
        }
        self._assert_verified(v24_mfg_full_err, full_fx, expected_key="IndustrySlotsFull")
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {**v24_mfg_full_err, "error": "UserError('MaxFactorySlotUsageReached', {'current': 9, 'max': 2})"},
                "",
                ui_state=full_fx,
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {**v24_mfg_full_err, "args": "({'blueprintID': 8801, 'activityID': 4, 'runs': 1},)"},
                "",
                ui_state={**full_fx, "industry_state": {**full_fx["industry_state"], "research_used": 1}},
            )
        )
        v24_sci_full_err = {
            "service": "industryManager",
            "method": "InstallJob",
            "args": "({'blueprintID': 8801, 'activityID': 4, 'runs': 1},)",
            "error": "UserError('MaxResearchFacilitySlotUsageReached', {'current': 1, 'max': 1})",
        }
        self._assert_verified(
            v24_sci_full_err,
            {**full_fx, "industry_state": {**full_fx["industry_state"], "research_used": 1}},
            expected_key="IndustrySlotsFull",
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {**v24_sci_full_err, "args": "({'blueprintID': 8801, 'activityID': 1, 'runs': 1},)"},
                "",
                ui_state=full_fx,
            )
        )

    def test_agent_not_colocated_station_space_and_courier_exception(self):
        ag_err = {
            "service": "agentMgr",
            "method": "DoAction",
            "args": "(2, 3020034)",
            "error": "UserError('AgentNotCoLocated', {})",
        }
        # Real docked EVE session populates solarsystemid2 (solarsystemid is None while docked)
        diff_station_fx = {
            "session": {"charid": 42, "solarsystemid2": 30000142, "stationid": 60003760},
            "agents_state": {
                "agents_by_id": {
                    "3020034": {"agent_id": 3020034, "solar_system_id": 30000142, "station_id": 60003754}
                }
            },
        }
        self._assert_verified(ag_err, diff_station_fx, expected_key="AgentNotCoLocated")
        same_station_fx = {
            "session": {"charid": 42, "solarsystemid2": 30000142, "stationid": 60003754},
            "agents_state": diff_station_fx["agents_state"],
        }
        self.assertFalse(self.oracle.is_expected_user_error(ag_err, "", ui_state=same_station_fx))
        # Unrelated RPC or remote-allowed action=5 fails closed
        self.assertFalse(self.oracle.is_expected_user_error({**ag_err, "service": "character"}, "", ui_state=diff_station_fx))
        self.assertFalse(self.oracle.is_expected_user_error({**ag_err, "args": "(5, 3020034)"}, "", ui_state=diff_station_fx))

        # Space agent requires center distance > 2500m; off-grid absent from ballpark or missing center_distance_m fails closed
        sp_ag_fx = {
            "session": {"charid": 42, "solarsystemid": 30000142},
            "space": {"in_space": True, "nearby_balls": [{"item_id": 3020099, "distance_m": 2200.0, "center_distance_m": 2800.0}]},
            "agents_state": {"agents_by_id": {"3020099": {"agent_id": 3020099, "solar_system_id": 30000142, "station_id": None}}},
        }
        sp_err = {"service": "agentMgr", "method": "DoAction", "args": "(3, 3020099)", "error": "UserError('AgentNotCoLocated', {})"}
        self._assert_verified(sp_err, sp_ag_fx, expected_key="AgentNotCoLocated")
        sp_near_fx = {**sp_ag_fx, "space": {"in_space": True, "nearby_balls": [{"item_id": 3020099, "distance_m": 1200.0, "center_distance_m": 1500.0}]}}
        self.assertFalse(self.oracle.is_expected_user_error(sp_err, "", ui_state=sp_near_fx))
        sp_surface_only_fx = {**sp_ag_fx, "space": {"in_space": True, "nearby_balls": [{"item_id": 3020099, "distance_m": 4200.0}]}}
        self.assertFalse(self.oracle.is_expected_user_error(sp_err, "", ui_state=sp_surface_only_fx))
        sp_offgrid_fx = {
            **sp_ag_fx,
            "space": {"in_space": True, "ballpark_ready": True, "nearby_balls_truncated": False, "ballpark_item_ids": [], "ballpark_ids_truncated": False, "nearby_balls": []},
        }
        self.assertFalse(self.oracle.is_expected_user_error(sp_err, "", ui_state=sp_offgrid_fx))

        # Unbound 2-arg DoAction(6, agentID) with loaded non-courier mission vs unloaded mission metadata & destination courier turn-in
        unbound_complete_err = {"service": "agentMgr", "method": "DoAction", "args": "(6, 3020034)", "error": "UserError('AgentNotCoLocated', {})"}
        self.assertFalse(self.oracle.is_expected_user_error(unbound_complete_err, "", ui_state=diff_station_fx))
        unbound_non_cour_fx = {
            "session": {"charid": 42, "solarsystemid2": 30000142, "stationid": 60003760},
            "agents_state": {
                "agents_by_id": diff_station_fx["agents_state"]["agents_by_id"],
                "missions_by_id": {"7702": {"mission_id": 7702, "agent_id": 3020034, "is_courier": False}},
            },
        }
        self._assert_verified(unbound_complete_err, unbound_non_cour_fx, expected_key="AgentNotCoLocated")
        cour_turnin_err = {"service": "agentMgr", "method": "DoAction", "args": "(6, 3020034, 7701)", "error": "UserError('AgentNotCoLocated', {})"}
        cour_dest_fx = {
            "session": {"charid": 42, "solarsystemid2": 30000142, "stationid": 60003760},
            "agents_state": {
                "agents_by_id": diff_station_fx["agents_state"]["agents_by_id"],
                "missions_by_id": {"7701": {"mission_id": 7701, "agent_id": 3020034, "is_courier": True, "dest_station_id": 60003760}},
            },
        }
        self.assertFalse(self.oracle.is_expected_user_error(cour_turnin_err, "", ui_state=cour_dest_fx))

        # Docked same-system space agent: offer actions (1, 2, 8) and R&D StartResearch (12) fail closed; R&D BuyDatacores (14) requires station match
        docked_same_sys_fx = {
            "session": {"charid": 42, "solarsystemid2": 30000142, "stationid": 60003760},
            "agents_state": sp_ag_fx["agents_state"],
        }
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "agentMgr", "method": "DoAction", "args": "(2, 3020099)", "error": "UserError('AgentNotCoLocated', {})"},
                "",
                ui_state=docked_same_sys_fx,
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "agentMgr", "method": "DoAction", "args": "(12, 3020099)", "error": "UserError('AgentNotCoLocated', {})"},
                "",
                ui_state=docked_same_sys_fx,
            )
        )
        self._assert_verified(
            {"service": "agentMgr", "method": "DoAction", "args": "(14, 3020099)", "error": "UserError('AgentNotCoLocated', {})"},
            docked_same_sys_fx,
            expected_key="AgentNotCoLocated",
        )
        # F-01: omitted or unparseable station_id in agents_by_id MUST fail closed (never treated as space agent while docked!)
        for bad_ag_rec in (
            {"agent_id": 3020034, "solar_system_id": 30000142},
            {"agent_id": 3020034, "solar_system_id": 30000142, "station_id": "unknown"},
        ):
            bad_ag_fx = {
                "session": {"charid": 42, "solarsystemid2": 30000142, "stationid": 60003760},
                "agents_state": {
                    "agents_by_id": {"3020034": bad_ag_rec},
                    "missions_by_id": {"7702": {"mission_id": 7702, "agent_id": 3020034, "is_courier": False}},
                },
            }
            for act_i in (3, 6, 14):
                self.assertFalse(
                    self.oracle.is_expected_user_error(
                        {"service": "agentMgr", "method": "DoAction", "args": f"({act_i}, 3020034)", "error": "UserError('AgentNotCoLocated', {})"},
                        "",
                        ui_state=bad_ag_fx,
                    ),
                    f"Expected fail-closed for action {act_i} with {bad_ag_rec}",
                )
        # TRACK3E-03: R&D StartResearch(12) requires agent_type_id == 4; Locator(15/16) requires is_locator == True
        rnd_undocked_fx = {
            "session": {"charid": 42, "solarsystemid": 30000142},
            "agents_state": {"agents_by_id": {"3020034": {"agent_id": 3020034, "solar_system_id": 30000142, "station_id": 60003754, "agent_type_id": 4}}},
        }
        self._assert_verified({"service": "agentMgr", "method": "DoAction", "args": "(12, 3020034)", "error": "UserError('AgentNotCoLocated', {})"}, rnd_undocked_fx, expected_key="AgentNotCoLocated")
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "agentMgr", "method": "DoAction", "args": "(12, 3020034)", "error": "UserError('AgentNotCoLocated', {})"},
                "",
                ui_state={**rnd_undocked_fx, "agents_state": {"agents_by_id": {"3020034": {"agent_id": 3020034, "solar_system_id": 30000142, "station_id": 60003754, "agent_type_id": 2}}}},
            )
        )
        loc_fx = {
            "session": {"charid": 42, "solarsystemid2": 30000142, "stationid": 60003760},
            "agents_state": {"agents_by_id": {"3020034": {"agent_id": 3020034, "solar_system_id": 30000142, "station_id": 60003754, "is_locator": True}}},
        }
        self._assert_verified({"service": "agentMgr", "method": "DoAction", "args": "(15, 3020034, 90000002)", "error": "UserError('AgentNotCoLocated', {})"}, loc_fx, expected_key="AgentNotCoLocated")
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "agentMgr", "method": "DoAction", "args": "(15, 3020034, 90000002)", "error": "UserError('AgentNotCoLocated', {})"},
                "",
                ui_state=diff_station_fx,
            )
        )
        # T3E-04: DoAction(3|4|6) checks authoritative m_rec["agent_id"] (mismatched args[1] fails closed even when caller supplies a far agent)
        colocated_mission_fx = {
            "session": {"charid": 42, "solarsystemid2": 30000142, "stationid": 60003760},
            "agents_state": {
                "agents_by_id": {
                    "3020034": {"agent_id": 3020034, "solar_system_id": 30000142, "station_id": 60003754},
                    "3020035": {"agent_id": 3020035, "solar_system_id": 30000142, "station_id": 60003760},
                },
                "missions_by_id": {
                    "7702": {"mission_id": 7702, "agent_id": 3020035, "is_courier": False},
                },
            },
        }
        for act_m in (3, 4, 6):
            self.assertFalse(
                self.oracle.is_expected_user_error(
                    {"service": "agentMgr", "method": "DoAction", "args": f"({act_m}, 3020034, 7702)", "error": "UserError('AgentNotCoLocated', {})"},
                    "",
                    ui_state=colocated_mission_fx,
                )
            )

    def test_insufficient_fuel_module_and_jump_and_unscanned_fuel_bay_fail_closed(self):
        dd_err = {
            "service": "superWeaponMgr",
            "method": "ActivateSinglePointTargetedModule",
            "args": "(9101, 2003)",
            "error": "UserError('CustomInfo', {'info': 'InsufficientFuel: Insufficient superweapon fuel (type 16274): need 500, have 200'})",
        }
        slash_dd_err = {
            "service": "superWeaponMgr",
            "method": "ActivateSlashModule",
            "args": "(9101, (1.0, 0.0, 0.0))",
            "error": "UserError('CustomInfo', {'info': 'InsufficientFuel: Insufficient superweapon fuel (type 16274): need 500, have 200'})",
        }
        low_fuel_fx = {
            "session": {"charid": 42, "solarsystemid": 30000142},
            "space": {"in_space": True},
            "skills_state": {"trained_skill_levels": {"22043": 5, "27906": 5, "21610": 2}},
            "ship_state": {
                "special_fuel_bay_capacity_m3": 5000.0,
                "modules": [{"item_id": 9101, "type_id": 24550, "group_id": 588, "fuel_type_id": 16274, "fuel_quantity": 500}],
            },
            "inventory_state": {
                "cargo_seen": True,
                "cargo_item_quantities": {"16274": 50},
                "fuel_bay_seen": True,
                "fuel_bay_item_quantities": {"16274": 150},
            },
        }
        self._assert_verified(dd_err, low_fuel_fx, expected_key="InsufficientFuel")
        self._assert_verified(slash_dd_err, low_fuel_fx, expected_key="InsufficientFuel")
        # TRACK3E-02: docked pilot, missing in_space, missing charid, and Cyno/Jump Portal modules (NotEnoughFuel) MUST fail closed
        self.assertFalse(
            self.oracle.is_expected_user_error(
                dd_err,
                "",
                ui_state={**low_fuel_fx, "session": {"charid": 42, "solarsystemid2": 30000142, "stationid": 60003760}, "space": {"in_space": False}},
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                dd_err,
                "",
                ui_state={**low_fuel_fx, "space": {"in_space": False}},
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                dd_err,
                "",
                ui_state={**low_fuel_fx, "session": {}},
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "dogmaIM", "method": "Activate", "args": "(9102, 0)", "error": "UserError('CustomInfo', {'info': 'InsufficientFuel: need 500, have 200'})"},
                "",
                ui_state={
                    **low_fuel_fx,
                    "ship_state": {
                        "special_fuel_bay_capacity_m3": 5000.0,
                        "modules": [{"item_id": 9102, "type_id": 21096, "group_id": 658, "name": "Cynosural Field Generator I", "fuel_type_id": 16274, "fuel_quantity": 500}],
                    },
                },
            )
        )

        # Unscanned fuel bay on a ship with a fuel bay OR missing special_fuel_bay_capacity_m3 fails closed!
        unscanned_fb_fx = {
            **low_fuel_fx,
            "inventory_state": {"cargo_seen": True, "cargo_item_quantities": {"16274": 50}, "fuel_bay_seen": False},
        }
        self.assertFalse(self.oracle.is_expected_user_error(dd_err, "", ui_state=unscanned_fb_fx))
        missing_cap_fx = {
            **low_fuel_fx,
            "ship_state": {"modules": low_fuel_fx["ship_state"]["modules"]},
            "inventory_state": {"cargo_seen": True, "cargo_item_quantities": {"16274": 50}, "fuel_bay_seen": False},
        }
        self.assertFalse(self.oracle.is_expected_user_error(dd_err, "", ui_state=missing_cap_fx))

        # Enough fuel in cargo + fuel bay fails closed!
        enough_fx = {
            **low_fuel_fx,
            "inventory_state": {"cargo_seen": True, "cargo_item_quantities": {"16274": 200}, "fuel_bay_seen": True, "fuel_bay_item_quantities": {"16274": 400}},
        }
        self.assertFalse(self.oracle.is_expected_user_error(dd_err, "", ui_state=enough_fx))

        # Group-515 Triage Module II uses Tactical Logistics Reconfiguration (75 stront at lvl 5, NOT Siege 250/125)
        triage_err = {
            "service": "dogmaIM",
            "method": "Activate",
            "args": "(9201, 0)",
            "error": "UserError('CustomInfo', {'info': 'InsufficientFuel: Insufficient fuel (type 16275): need 75, have 50'})",
        }
        triage_fx = {
            "session": {"charid": 42, "solarsystemid": 30000142},
            "space": {"in_space": True},
            "skills_state": {"trained_skill_levels": {"27906": 5}},
            "ship_state": {
                "special_fuel_bay_capacity_m3": 0.0,
                "modules": [{"item_id": 9201, "type_id": 27951, "group_id": 515, "name": "Triage Module II", "fuel_type_id": 16275, "fuel_quantity": 200}],
            },
            "inventory_state": {"cargo_seen": True, "cargo_item_quantities": {"16275": 50}},
        }
        self._assert_verified(triage_err, triage_fx, expected_key="InsufficientFuel")
        # Server wrongly demanding Siege amount (125) or unloaded skills ({}) fails closed!
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {**triage_err, "error": "UserError('CustomInfo', {'info': 'InsufficientFuel: need 125, have 50'})"},
                "",
                ui_state=triage_fx,
            )
        )
        self.assertFalse(self.oracle.is_expected_user_error(triage_err, "", ui_state={**triage_fx, "skills_state": {"trained_skill_levels": {}}}))

        # Triage ignores low dogma fuel_quantity (uses skill formula 75); Siege uses 250 - 25*lvl (125 at lvl 5)
        self._assert_verified(
            {
                "service": "dogmaIM",
                "method": "Activate",
                "args": "(9201, 0)",
                "error": "UserError('CustomInfo', {'info': 'InsufficientFuel: need 75, have 50'})",
            },
            {
                **triage_fx,
                "ship_state": {
                    "special_fuel_bay_capacity_m3": 0.0,
                    "modules": [{"item_id": 9201, "type_id": 27951, "group_id": 515, "name": "Triage Module II", "fuel_type_id": 16275, "fuel_quantity": 25}],
                },
            },
            expected_key="InsufficientFuel",
        )
        # Entosis Link scans all ship holds (including special_bays); Stront in Fleet Hangar (155) or incomplete ship inventory fails closed
        entosis_err = {
            "service": "dogmaIM",
            "method": "Activate",
            "args": "(9203, 0)",
            "error": "UserError('CustomInfo', {'info': 'InsufficientFuel: need 1, have 0'})",
        }
        entosis_fx = {
            "session": {"charid": 42, "solarsystemid": 30000142},
            "space": {"in_space": True},
            "skills_state": {"trained_skill_levels": {"3387": 1}},
            "ship_state": {
                "special_fuel_bay_capacity_m3": 0.0,
                "modules": [{"item_id": 9203, "type_id": 34593, "group_id": 1313, "name": "Entosis Link I", "fuel_type_id": 16275, "fuel_quantity": 1}],
            },
            "inventory_state": {
                "cargo_seen": True,
                "cargo_item_quantities": {},
                "drone_bay_item_quantities": {},
                "active_ship_inventory_complete": True,
                "special_bays": {"155": {"flag_id": 155, "item_quantities": {}}},
            },
        }
        self._assert_verified(entosis_err, entosis_fx, expected_key="InsufficientFuel")
        self.assertFalse(
            self.oracle.is_expected_user_error(
                entosis_err,
                "",
                ui_state={**entosis_fx, "inventory_state": {**entosis_fx["inventory_state"], "special_bays": {"155": {"flag_id": 155, "item_quantities": {"16275": 5}}}}},
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                entosis_err,
                "",
                ui_state={**entosis_fx, "inventory_state": {**entosis_fx["inventory_state"], "drone_bay_item_quantities": {"16275": 2}}},
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                entosis_err,
                "",
                ui_state={**entosis_fx, "inventory_state": {"cargo_seen": True, "cargo_item_quantities": {}, "active_ship_inventory_complete": False}},
            )
        )

        # Non-strict group-515 module (Industrial Core) only triggers InsufficientFuel when 0 < avail < need (avail == 0 fails closed!)
        ind_core_err = {
            "service": "dogmaIM",
            "method": "Activate",
            "args": "(9202, 0)",
            "error": "UserError('CustomInfo', {'info': 'InsufficientFuel: Insufficient fuel (type 16274): need 500, have 100'})",
        }
        ind_core_fx = {
            "session": {"charid": 42, "solarsystemid": 30000142},
            "space": {"in_space": True},
            "skills_state": {"trained_skill_levels": {"22043": 5}},
            "ship_state": {
                "special_fuel_bay_capacity_m3": 0.0,
                "modules": [{"item_id": 9202, "type_id": 28583, "group_id": 515, "name": "Industrial Core I", "fuel_type_id": 16274, "fuel_quantity": 500}],
            },
            "inventory_state": {"cargo_seen": True, "cargo_item_quantities": {"16274": 100}},
        }
        self._assert_verified(ind_core_err, ind_core_fx, expected_key="InsufficientFuel")
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {**ind_core_err, "error": "UserError('CustomInfo', {'info': 'InsufficientFuel: need 500, have 0'})"},
                "",
                ui_state={**ind_core_fx, "inventory_state": {"cargo_seen": True, "cargo_item_quantities": {"16274": 0}}},
            )
        )

        # Jump drive insufficient fuel computed independently from coordinates + JFC (21610) + JDC range (21611): 2.0 LY * 500 * 0.8 = 800
        jmp_err = {
            "service": "structureCynoBeaconMgr",
            "method": "CmdJumpToStructureBeacon",
            "args": "(30002813, 900001)",
            "error": "UserError('CustomInfo', {'info': 'InsufficientFuel: Jump requires 800 units of type 16274, only 300 available'})",
        }
        jmp_fx = {
            "session": {"charid": 42, "solarsystemid": 30000142},
            "space": {
                "in_space": True,
                "solar_system_coords_ly": {"30000142": [0.0, 0.0, 0.0], "30002813": [2.0, 0.0, 0.0]},
                "solar_system_meta": {
                    "30000142": {"region_id": 10000002, "security_status": 0.9459},
                    "30002813": {"region_id": 10000033, "security_status": 0.2826},
                },
            },
            "skills_state": {"trained_skill_levels": {"21610": 2, "21611": 2}},
            "ship_state": {"can_jump": True, "jump_fuel_type_id": 16274, "jump_fuel_per_ly_base": 500.0, "jump_drive_range_ly": 5.0, "special_fuel_bay_capacity_m3": 4000.0},
            "inventory_state": {"cargo_seen": True, "cargo_item_quantities": {}, "fuel_bay_seen": True, "fuel_bay_item_quantities": {"16274": 300}},
        }
        self._assert_verified(jmp_err, jmp_fx, expected_key="InsufficientFuel")
        # F-03: 1-arg CmdJumpToStructureBeacon(structureID) resolves target system from structures_state["structures_by_id"] (NOT "by_id")
        jmp_1arg_err = {
            "service": "structureCynoBeaconMgr",
            "method": "CmdJumpToStructureBeacon",
            "args": "(900001,)",
            "error": "UserError('CustomInfo', {'info': 'InsufficientFuel: Jump requires 800 units of type 16274, only 300 available'})",
        }
        jmp_1arg_fx = {
            **jmp_fx,
            "structures_state": {"structures_by_id": {"900001": {"structure_id": 900001, "solar_system_id": 30002813}}},
        }
        self._assert_verified(jmp_1arg_err, jmp_1arg_fx, expected_key="InsufficientFuel")
        self.assertFalse(
            self.oracle.is_expected_user_error(
                jmp_1arg_err,
                "",
                ui_state={**jmp_fx, "structures_state": {"by_id": {"900001": {"structure_id": 900001, "solar_system_id": 30002813}}}},
            )
        )
        # F-03: out-of-range jump (> max_range = 7.0 LY) and forbidden space targets (high-sec Perimeter, WH, Abyssal, Zarzakh, Pochven) MUST fail closed
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {**jmp_err, "error": "UserError('CustomInfo', {'info': 'InsufficientFuel: Jump requires 10000 units of type 16274, only 300 available'})"},
                "",
                ui_state={**jmp_fx, "space": {**jmp_fx["space"], "solar_system_coords_ly": {"30000142": [0.0, 0.0, 0.0], "30002813": [25.0, 0.0, 0.0]}}},
            )
        )
        for bad_tgt, bad_meta in (
            (30000144, {"region_id": 10000002, "security_status": 0.949}),
            (31000001, {"region_id": 11000001, "security_status": -1.0, "wormhole_class_id": 1}),
            (32000001, {"region_id": 12000001, "security_status": -1.0, "wormhole_class_id": 19}),
            (30100000, {"region_id": 10001000, "security_status": -1.0}),
            (30000021, {"region_id": 10000070, "security_status": -1.0, "wormhole_class_id": 25}),
        ):
            self.assertFalse(
                self.oracle.is_expected_user_error(
                    {**jmp_err, "args": f"({bad_tgt}, 900001)"},
                    "",
                    ui_state={
                        **jmp_fx,
                        "space": {
                            "in_space": True,
                            "solar_system_coords_ly": {"30000142": [0.0, 0.0, 0.0], str(bad_tgt): [2.0, 0.0, 0.0]},
                            "solar_system_meta": {"30000142": {"region_id": 10000002, "security_status": 0.9459}, str(bad_tgt): bad_meta},
                        },
                    },
                ),
                f"Expected fail-closed for forbidden jump target {bad_tgt}",
            )
        # Only space_nav_travel InsufficientFuel RPCs verify as jump fuel; no base rate (dogma-modified jump_fuel_per_ly only) fails closed!
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {**jmp_err, "service": "beyonce", "method": "CmdJumpToFleetModuleBeacon", "args": "(99, 2002, 30002813)"},
                "",
                ui_state=jmp_fx,
            )
        )
        # TRACK3E-05: CmdJumpToStructureBeacon ignores dict args[0] and kwargs['solarSystemID']
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {**jmp_err, "args": "({'solarSystemID': 30002813, 'structureID': 900001},)"},
                "",
                ui_state=jmp_fx,
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {**jmp_err, "args": "()", "kwargs": {"solarSystemID": 30002813, "structureID": 900001}},
                "",
                ui_state=jmp_fx,
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                jmp_err,
                "",
                ui_state={**jmp_fx, "ship_state": {"can_jump": True, "jump_fuel_type_id": 16274, "jump_fuel_per_ly": 400.0, "jump_drive_range_ly": 5.0, "special_fuel_bay_capacity_m3": 4000.0}},
            )
        )
        # Server overcharge bug (claims need=2000 vs independent 800) fails closed!
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {**jmp_err, "error": "UserError('CustomInfo', {'info': 'InsufficientFuel: Jump requires 2000 units of type 16274, only 300 available'})"},
                "",
                ui_state=jmp_fx,
            )
        )
        self.assertFalse(self.oracle.is_expected_user_error(jmp_err, "", ui_state={**jmp_fx, "skills_state": {"trained_skill_levels": {}}}))

        # BF-04: bare InsufficientFuel without RPC or module context fails closed even when ship has a fueled module,
        # whereas a traceless module traceback frame (ModuleButton/ActivateEffect) verifies.
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"error": "UserError('InsufficientFuel', {})"},
                "",
                ui_state=triage_fx,
            )
        )
        self._assert_verified(
            {
                "error": "UserError('CustomInfo', {'info': 'InsufficientFuel: need 75, have 50'})",
                "trace": '  File "eve/client/script/ui/inflight/shipModuleButton.py", line 88, in OnStateChange\n',
            },
            triage_fx,
            expected_key="InsufficientFuel",
        )
        # T3E-02: mixed non-fuel/fuel loadout when is_specific=False, non-588 superWeaponMgr, missing charid on jump, and unnamed group-1313 Entosis all fail closed
        mixed_mod_fx = {
            **triage_fx,
            "ship_state": {
                "special_fuel_bay_capacity_m3": 0.0,
                "modules": [
                    {"item_id": 9209, "type_id": 440, "group_id": 46, "name": "1MN Afterburner I"},
                    *triage_fx["ship_state"]["modules"],
                ],
            },
        }
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {
                    "error": "UserError('CustomInfo', {'info': 'InsufficientFuel: need 75, have 50'})",
                    "trace": '  File "eve/client/script/ui/inflight/shipModuleButton.py", line 88, in OnStateChange\n',
                },
                "",
                ui_state=mixed_mod_fx,
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {
                    "service": "superWeaponMgr",
                    "method": "ActivateSinglePointTargetedModule",
                    "args": "(9201, 2003)",
                    "error": "UserError('CustomInfo', {'info': 'InsufficientFuel: need 75, have 50'})",
                },
                "",
                ui_state=triage_fx,
            )
        )
        self.assertFalse(self.oracle.is_expected_user_error(jmp_err, "", ui_state={**jmp_fx, "session": {"solarsystemid": 30000142}}))
        unnamed_1313_fx = {
            **entosis_fx,
            "ship_state": {
                "special_fuel_bay_capacity_m3": 0.0,
                "modules": [{"item_id": 9203, "type_id": 9934593, "group_id": 1313, "name": "Auxiliary Module", "fuel_type_id": 16275, "fuel_quantity": 1}],
            },
        }
        self._assert_verified(entosis_err, unnamed_1313_fx, expected_key="InsufficientFuel")
        self.assertFalse(
            self.oracle.is_expected_user_error(
                entosis_err,
                "",
                ui_state={**unnamed_1313_fx, "inventory_state": {**unnamed_1313_fx["inventory_state"], "active_ship_inventory_complete": False}},
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                entosis_err,
                "",
                ui_state={**unnamed_1313_fx, "inventory_state": {**unnamed_1313_fx["inventory_state"], "special_bays": {"155": {"flag_id": 155, "item_quantities": {"16275": 3}}}}},
            )
        )

    def test_ship_out_of_boarding_range_and_docked_bay_host(self):
        b_err = {"service": "ship", "method": "Board", "args": "(7001,)", "error": "UserError('ShipOutOfBoardingRange', {})"}
        far_fx = {
            "session": {"charid": 42, "solarsystemid": 30000142, "shipid": 2002},
            "space": {"in_space": True, "ego": {"in_warp": False, "mode": 0}, "nearby_balls": [{"item_id": 7001, "distance_m": 2501.0}]},
        }
        self._assert_verified(b_err, far_fx, expected_key="ShipOutOfBoardingRange")
        near_fx = {**far_fx, "space": {"in_space": True, "ego": {"in_warp": False, "mode": 0}, "nearby_balls": [{"item_id": 7001, "distance_m": 2499.0}]}}
        self.assertFalse(self.oracle.is_expected_user_error(b_err, "", ui_state=near_fx))
        # Unrelated service/method (including dogmaIM / LaunchShipFromBay which emit OutOfRange) fails closed
        self.assertFalse(self.oracle.is_expected_user_error({**b_err, "service": "beyonce", "method": "WarpTo"}, "", ui_state=far_fx))
        self.assertFalse(self.oracle.is_expected_user_error({**b_err, "service": "dogmaIM", "method": "Board"}, "", ui_state=far_fx))
        self.assertFalse(self.oracle.is_expected_user_error({**b_err, "method": "LaunchShipFromBay", "args": "(8001, 8002)"}, "", ui_state=far_fx))

        # Bay host center distance > 2500m in space, and docked wrong-station host (missing or same-station host fails closed!)
        bay_err = {"service": "ship", "method": "BoardStoredShip", "args": "(8001, 8002)", "error": "UserError('ShipOutOfBoardingRange', {})"}
        bay_sp_fx = {
            "session": {"charid": 42, "solarsystemid": 30000142, "shipid": 2002},
            "space": {"in_space": True, "ego": {"in_warp": False, "mode": 0}, "nearby_balls": [{"item_id": 8001, "distance_m": 2300.0, "center_distance_m": 2800.0}]},
        }
        self._assert_verified(bay_err, bay_sp_fx, expected_key="ShipOutOfBoardingRange")
        bay_dock_fx = {
            "session": {"charid": 42, "stationid": 60003760},
            "inventory_state": {"station_inventory_complete": True, "item_metadata_by_id": {"8001": {"type_id": 28606, "location_id": 60008494}}},
        }
        self._assert_verified(bay_err, bay_dock_fx, expected_key="ShipOutOfBoardingRange")
        self.assertFalse(
            self.oracle.is_expected_user_error(
                bay_err,
                "",
                ui_state={"session": {"charid": 42, "stationid": 60003760}, "inventory_state": {"station_inventory_complete": True, "item_metadata_by_id": {}}},
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                bay_err,
                "",
                ui_state={"session": {"charid": 42, "stationid": 60003760}, "inventory_state": {"station_inventory_complete": True, "item_metadata_by_id": {"8001": {"type_id": 28606, "location_id": 60003760}}}},
            )
        )

    def test_slash_errors_and_window_blocked_verifiers(self):
        gm_fx = {
            "session": {"charid": 42, "role": 0x6162004000000000},
            "slash_state": {"commands_loaded": True, "remote_commands": ["advancetime", "getattr", "giveisk", "heal", "help", "moveme", "spawn", "structure", "whoami"]},
        }
        qa_only_fx = {
            "session": {"charid": 42, "role": 0x0010000000000000},
            "slash_state": {"commands_loaded": True, "remote_commands": ["getattr", "location", "moveme", "online", "survey", "translocate", "whoami"]},
        }
        player_fx = {"session": {"charid": 42, "role": 0x6000000000000000}}
        no_role_fx = {"session": {"charid": 42}, "slash_state": gm_fx["slash_state"]}

        # SlashCommandList: requires explicit RPC context + slashcmd; empty for player, non-empty list for GM
        self._assert_verified(
            {"service": "slash", "method": "SlashCmd", "args": "('/',)", "error": "UserError('SlashError', {'reason': 'Commands: []'})"},
            player_fx,
            expected_key="SlashCommandList",
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"error": "UserError('SlashError', {'reason': 'Commands: []'})"},
                "",
                ui_state=player_fx,
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "slash", "method": "FetchRemoteCommandList", "args": "()", "error": "UserError('SlashError', {'reason': 'Commands: []'})"},
                "",
                ui_state=player_fx,
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "slash", "method": "SlashCmd", "args": "('/',)", "error": "UserError('SlashError', {'reason': 'Commands: []'})"},
                "",
                ui_state=gm_fx,
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "slash", "method": "SlashCmd", "args": "('/',)", "error": "UserError('SlashError', {'reason': \"Commands: ['heal']\"})"},
                "",
                ui_state=player_fx,
            )
        )
        # Pre-character slash.SlashCmd('/') requires userid (require_auth); publicQaToolsServer requires charid
        self._assert_verified(
            {"service": "slash", "method": "SlashCmd", "args": "('/',)", "error": "UserError('SlashError', {'reason': 'Commands: []'})"},
            {"session": {"userid": 1001, "role": 0x6000000000000000}},
            expected_key="SlashCommandList",
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "slash", "method": "SlashCmd", "args": "('/',)", "error": "UserError('SlashError', {'reason': 'Commands: []'})"},
                "",
                ui_state={"session": {"role": 0x6000000000000000}},
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "slash", "method": "SlashCmd", "args": "('/',)", "error": "UserError('SlashError', {'reason': 'Commands: []'})"},
                "",
                ui_state={"session": {"userid": None, "charid": 42, "role": 0x6000000000000000}},
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "publicQaToolsServer", "method": "SlashCmd", "args": "('/',)", "error": "UserError('SlashError', {'reason': \"Commands: ['heal']\"})"},
                "",
                ui_state={"session": {"userid": 1001, "role": 0x6162004000000000}},
            )
        )
        self._assert_verified(
            {"service": "slash", "method": "SlashCmd", "args": "('/',)", "error": "UserError('SlashError', {'reason': \"Commands: ['heal']\"})"},
            gm_fx,
            expected_key="SlashCommandList",
        )

        # UnknownSlashCommand: GM role required for unregistered heads; QA-only lacks ROLE_GM_MASK so fails closed!
        self._assert_verified(
            {"service": "slash", "method": "SlashCmd", "args": "('/unknowncmd',)", "error": "UserError('SlashError', {'reason': \"UnknownSlashCommand: Unknown '/unknowncmd'\"})"},
            gm_fx,
            expected_key="UnknownSlashCommand",
        )
        self._assert_verified(
            {"service": "slash", "method": "SlashCmd", "args": "('/WHOAMI',)", "error": "UserError('SlashError', {'reason': \"UnknownSlashCommand: Unknown '/WHOAMI'\"})"},
            gm_fx,
            expected_key="UnknownSlashCommand",
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "slash", "method": "SlashCmd", "args": "('/unknowncmd',)", "error": "UserError('SlashError', {'reason': \"UnknownSlashCommand: Unknown '/unknowncmd'\"})"},
                "",
                ui_state=qa_only_fx,
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "slash", "method": "SlashCmd", "args": "('/STRUCTURE',)", "error": "UserError('SlashError', {'reason': \"UnknownSlashCommand: Unknown '/STRUCTURE'\"})"},
                "",
                ui_state=gm_fx,
            )
        )
        # TRACK3E-05: registered commands in _SLASH_COMMAND_MIN_ROLES (even absent from cached remote_commands) fail closed on UnknownSlashCommand;
        # slash.SlashCmd ignores kwargs['cmd'], and CmdJumpToStructureBeacon ignores dict args[0]
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "slash", "method": "SlashCmd", "args": "('/ban 42',)", "error": "UserError('SlashError', {'reason': \"UnknownSlashCommand: Unknown '/ban'\"})"},
                "",
                ui_state=gm_fx,
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "slash", "method": "SlashCmd", "args": "('/fit 587',)", "error": "UserError('SlashError', {'reason': \"UnknownSlashCommand: Unknown '/fit'\"})"},
                "",
                ui_state=gm_fx,
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "slash", "method": "SlashCmd", "args": "()", "kwargs": {"cmd": "/giveisk me nope"}, "error": "UserError('SlashError', {'reason': 'InvalidSlashArgument: bad'})"},
                "",
                ui_state=gm_fx,
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "slash", "method": "SlashCmd", "args": "('/unknowncmd',)", "error": "UserError('SlashError', {'reason': \"UnknownSlashCommand: Unknown '/unknowncmd'\"})"},
                "",
                ui_state=no_role_fx,
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "slash", "method": "SlashCmd", "args": "('/unknowncmd',)", "error": "UserError('SlashError', {'reason': \"UnknownSlashCommand: Unknown '/unknowncmd'\"})"},
                "",
                ui_state=player_fx,
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "slash", "method": "SlashCmd", "args": "('/unknowncmd',)", "error": "UserError('SlashError', {'reason': \"UnknownSlashCommand: Unknown '/unknowncmd'\"})"},
                "",
                ui_state={"session": gm_fx["session"], "slash_state": {"commands_loaded": False, "remote_commands": []}},
            )
        )

        # InvalidSlashArgument: enforces per-command min_role, server /getattr + 2-arg /spawn semantics, and quote-aware tokenization
        self._assert_verified(
            {"service": "slash", "method": "SlashCmd", "args": "('/giveisk me nope',)", "error": "UserError('SlashError', {'reason': 'InvalidSlashArgument: bad amount'})"},
            gm_fx,
            expected_key="InvalidSlashArgument",
        )
        self._assert_verified(
            {"service": "slash", "method": "SlashCmd", "args": "('/setattr me badattr 1.0',)", "error": "UserError('SlashError', {'reason': 'InvalidSlashArgument: Usage'})"},
            gm_fx,
            expected_key="InvalidSlashArgument",
        )
        self._assert_verified(
            {"service": "slash", "method": "SlashCmd", "args": "('/setattr \"my ship\" 48 100.0',)", "error": "UserError('SlashError', {'reason': \"InvalidSlashArgument: Invalid item_id 'my ship' for /setattr\"})"},
            gm_fx,
            expected_key="InvalidSlashArgument",
        )
        self._assert_verified(
            {"service": "slash", "method": "SlashCmd", "args": "('/getattr myship not_u16',)", "error": "UserError('SlashError', {'reason': 'InvalidSlashArgument: Usage'})"},
            qa_only_fx,
            expected_key="InvalidSlashArgument",
        )
        self._assert_verified(
            {"service": "slash", "method": "SlashCmd", "args": "('/spawn me 587 500',)", "error": "UserError('SlashError', {'reason': 'InvalidSlashArgument: Quantity for /spawn must be between 1 and 100'})"},
            gm_fx,
            expected_key="InvalidSlashArgument",
        )
        self._assert_verified(
            {"service": "slash", "method": "SlashCmd", "args": "('/spawn 0 500',)", "error": "UserError('SlashError', {'reason': 'InvalidSlashArgument: Quantity for /spawn must be between 1 and 100'})"},
            gm_fx,
            expected_key="InvalidSlashArgument",
        )
        # QA-only invoking ROLE_GM_MASK /giveisk MUST fail closed (requires InsufficientRole, never InvalidSlashArgument)
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "slash", "method": "SlashCmd", "args": "('/giveisk me nope',)", "error": "UserError('SlashError', {'reason': 'InvalidSlashArgument: bad'})"},
                "",
                ui_state=qa_only_fx,
            )
        )
        for valid_cmd in (
            "/giveisk me 1000",
            "/giveisk 0100",
            "/setskill 03402 05",
            "/kill me",
            "/kill myship",
            "/kill +042",
            "/heal myship",
            "/tr 30000142 myship",
            "/tr noblock 30000142 me",
            "/load myship 34 10",
            "/load 034 010",
            "/fit 0587",
            "/setattr myship 48 100.0",
            "/setattr \"me\" 48 100.0",
            "/setattr me 048 1.0",
            "/getattr shipname 48",
            "/getattr \"my ship\" 48",
            "/getattr me 048",
            "/spawn 0587",
            "/spawn 42 587",
            "/spawn 587 500",
            "/spawn 12345 587",
            "/spawn 90000002 0",
            "/spawn 90000001 0",
            "/whoami",
            "/soak logi 5",
        ):
            self.assertFalse(
                self.oracle.is_expected_user_error(
                    {"service": "slash", "method": "SlashCmd", "args": f"({valid_cmd!r},)", "error": "UserError('SlashError', {'reason': 'InvalidSlashArgument: Usage: must be a positive integer'})"},
                    "",
                    ui_state=gm_fx,
                ),
                f"Expected fail-closed for valid/unmodeled {valid_cmd}",
            )
        # BF-02: bare no-whitespace invocations return UnknownSlashCommand in Rust, NEVER InvalidSlashArgument
        for bare_cmd in (
            "/giveitem",
            "/createitem",
            "/spawn",
            "/unspawn",
            "/despawn",
            "/setattr",
            "/fit",
            "/kill",
            "/getattr",
        ):
            self.assertFalse(
                self.oracle.is_expected_user_error(
                    {"service": "slash", "method": "SlashCmd", "args": f"({bare_cmd!r},)", "error": "UserError('SlashError', {'reason': 'InvalidSlashArgument: Usage'})"},
                    "",
                    ui_state=gm_fx,
                ),
                f"Expected fail-closed for bare no-whitespace {bare_cmd}",
            )
        # BF-03 positive check: u32 overflow in 2-arg /spawn second token and i32 overflow in 2-arg /giveitem
        self._assert_verified(
            {"service": "slash", "method": "SlashCmd", "args": "('/spawn 42 4294967296',)", "error": "UserError('SlashError', {'reason': 'InvalidSlashArgument: Usage'})"},
            gm_fx,
            expected_key="InvalidSlashArgument",
        )
        self._assert_verified(
            {"service": "slash", "method": "SlashCmd", "args": "('/giveitem 42 3000000000',)", "error": "UserError('SlashError', {'reason': 'InvalidSlashArgument: Quantity for /giveitem must be positive'})"},
            gm_fx,
            expected_key="InvalidSlashArgument",
        )
        # BF-01: uppercase/mixed-case invocations of case-sensitive commands emit UnknownSlashCommand, NEVER InvalidSlashArgument
        for bad_case_cmd in (
            "/GIVEISK me nope",
            "/GETATTR myship bad",
            "/Spawn me bad",
            "/SetAttr me badattr 1.0",
        ):
            self.assertFalse(
                self.oracle.is_expected_user_error(
                    {"service": "slash", "method": "SlashCmd", "args": f"({bad_case_cmd!r},)", "error": "UserError('SlashError', {'reason': 'InvalidSlashArgument: Usage'})"},
                    "",
                    ui_state=gm_fx,
                ),
                f"Expected fail-closed for uppercase/mixed-case {bad_case_cmd}",
            )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "slash", "method": "run_gm_slash", "args": "('/giveisk me nope',)", "error": "UserError('SlashError', {'reason': 'InvalidSlashArgument: bad'})"},
                "",
                ui_state=gm_fx,
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "slash", "method": "SlashCmd", "args": "('/giveisk me nope',)", "error": "UserError('SlashError', {'reason': 'InvalidSlashArgument: bad'})"},
                "",
                ui_state=no_role_fx,
            )
        )

        # WindowBlockedFromOpening: exact blocked window works traceless; broad states require Window.Open frame; cooldown timer & wildcards FAIL CLOSED
        w_err = {"error": "UserError('WindowBlockedFromOpening', {'window_name': 'Inventory'})"}
        w_tb = '  File "packages/carbonui/control/window.py", line 410, in Open\n'
        self._assert_verified(w_err, {"ui": {"blocked_window_names": ["Inventory"]}}, expected_key="WindowBlockedFromOpening")
        ok_modal, det_modal = self.oracle.classify_expected_user_error({**w_err, "trace": w_tb}, "", ui_state={"modals": [{"window_id": "modal1"}]})
        self.assertTrue(ok_modal and det_modal.get("precondition") == "modal_blocks_window_opening")
        self.assertFalse(self.oracle.is_expected_user_error(w_err, "", ui_state={"modals": [{"window_id": "modal1"}]}))
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"error": "UserError('WindowBlockedFromOpening', {})"},
                "",
                ui_state={"ui": {"blocked_window_names": ["Inventory"]}},
            )
        )
        ok_cd, _ = self.oracle.classify_expected_user_error(
            {**w_err, "trace": w_tb},
            "",
            ui_state={"session": {"charid": 42, "mutating": 0}, "timers_state": {"session_change_timer_active": True}},
        )
        self.assertFalse(ok_cd)
        self.assertFalse(
            self.oracle.is_expected_user_error(
                w_err,
                "",
                ui_state={"is_loading": False, "current_view": "hangar", "modals": [], "session": {"charid": 42, "shipid": 2002}, "ui": {"blocked_window_names": []}},
            )
        )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"service": "invbroker", "method": "Add", **w_err},
                "",
                ui_state={"is_loading": True},
            )
        )
        # T3E-05: empty-traceback window_open_blocked=True and action.target-only blocked_window_names without Window.Open frame fail closed
        for bad_ui in (
            {"ui": {"window_open_blocked": True}},
            {"window_open_blocked": True},
        ):
            self.assertFalse(
                self.oracle.is_expected_user_error(
                    {"error": "UserError('WindowBlockedFromOpening', {})"},
                    "",
                    ui_state=bad_ui,
                )
            )
            self.assertFalse(
                self.oracle.is_expected_user_error(
                    {**w_err, "trace": w_tb},
                    "",
                    ui_state=bad_ui,
                )
            )
        self.assertFalse(
            self.oracle.is_expected_user_error(
                {"error": "UserError('WindowBlockedFromOpening', {})"},
                "",
                ui_state={"ui": {"blocked_window_names": ["Inventory"]}},
                action={"type": "click_widget", "target": "Inventory"},
            )
        )
        ok_act_w, det_act_w = self.oracle.classify_expected_user_error(
            {"error": "UserError('WindowBlockedFromOpening', {})", "trace": w_tb},
            "",
            ui_state={"ui": {"blocked_window_names": ["Inventory"]}},
            action={"type": "click_widget", "target": "Inventory"},
        )
        self.assertTrue(ok_act_w and det_act_w.get("precondition") == "window_in_blocked_registry")

        # All 10 new keys reject stale non-contemporaneous replay in analyze_flight_recorder_anomalies
        stale_anoms = self.oracle.analyze_flight_recorder_anomalies(
            [{"service": "slash", "method": "SlashCmd", "args": "('/',)", "seq": 100 + i, "ts": 10.0 + i, "status": "ERR", "error": "UserError('SlashError', {'reason': 'Commands: []'})"} for i in range(4)],
            ui_state=player_fx,
            contemporaneous_ui_state=False,
        )
        self.assertEqual(len(stale_anoms), 1)

    def test_track3e_hook_emits_zero_rpc_industry_contracts_agents_slash_fuel_and_ui_block_telemetry(self):
        hook = _load_py2_harness_module("evomu_playtester_hook.py", stub_helpers=True)
        get_inv_mock = mock.Mock(side_effect=AssertionError("GetInventoryFromId must never be called"))
        rpc_bomb = mock.Mock(side_effect=AssertionError("RemoteSvc must never be called during snapshot"))

        class _Obj(object):
            def __init__(self, **kw):
                for k, v in kw.items():
                    setattr(self, k, v)

        ship_id = 2002
        char_id = 42
        ship_obj = _Obj(
            itemID=ship_id,
            typeID=24550,
            locationID=30000142,
            flagID=0,
            categoryID=6,
            specialFuelBayCapacity=5000.0,
            canJump=1.0,
            jumpDriveConsumptionType=16274,
            jumpDriveConsumptionAmount=1000.0,
        )
        dd_mod = _Obj(
            itemID=9101,
            typeID=24550,
            locationID=ship_id,
            flagID=27,
            consumptionType=16274,
            consumptionQuantity=500,
        )
        cargo_item = _Obj(itemID=91001, typeID=34, locationID=60003760, flagID=4, categoryID=4, quantity=1, customName="courier_cargo:42:7701")
        wrap_item = _Obj(itemID=91000, typeID=60, locationID=60003760, flagID=4, categoryID=2, singleton=True, quantity=-1)
        sealed_item = _Obj(itemID=91002, typeID=587, locationID=91000, flagID=5, categoryID=6, singleton=True, quantity=-1)
        fuel_item = _Obj(itemID=91005, typeID=16274, locationID=ship_id, flagID=133, categoryID=4, quantity=200)

        class _ListedCont(object):
            def __init__(self, listed, items, cap_val=None, used_val=None):
                self.listed = listed
                self.cachedItems = {i.itemID: i for i in items}
                self._cap = cap_val
                self._used = used_val

            def GetCapacity(self, flag=None):
                if self._cap is not None and self._used is not None:
                    return _Obj(capacity=self._cap, used=self._used)
                raise KeyError(flag)

        fake_ship_cont = _ListedCont({133}, [fuel_item], 5000.0, 10.0)
        fake_mineral_cont = _ListedCont({134}, [_Obj(itemID=91006, typeID=34, locationID=ship_id, flagID=134, categoryID=4, quantity=10)])
        fake_hangar_cont = _ListedCont({4}, [cargo_item, wrap_item])
        fake_wrap_cont = _ListedCont(True, [sealed_item])
        fake_invs = {
            (ship_id, 5): _ListedCont({5}, [], 400.0, 0.0),
            (ship_id, 133): fake_ship_cont,
            (ship_id, 134): fake_mineral_cont,
            (60003760, 4): fake_hangar_cont,
            (60003760, 62): _ListedCont({62}, []),
            (10004, None): _ListedCont({4}, [cargo_item, wrap_item]),
            (91000, None): fake_wrap_cont,
        }
        fake_sm = _Obj(
            RemoteSvc=rpc_bomb,
            services={
                "godma": _Obj(stateManager=_Obj(invItems={ship_id: ship_obj, 9101: dd_mod}, GetType=lambda tid: _Obj(jumpDriveRange=5.0, jumpDriveConsumptionAmount=1000.0) if tid == 24550 else None)),
                "invCache": _Obj(inventories=fake_invs, GetInventoryFromId=get_inv_mock),
                "skills": _Obj(GetSkills=lambda: {"3387": _Obj(trainedSkillLevel=1, trainedSkillPoints=1000.0)}),
                "industrySvc": _Obj(jobs=[
                    _Obj(jobID=1, installerID=char_id, activityID=1, status="Active"),
                    _Obj(jobID=2, installerID=char_id, activityID=1, status="Ready"),
                    _Obj(jobID=3, installerID=char_id, activityID=4, status="Delivered"),
                    _Obj(jobID=4, activityID=1, status="Active"),
                ]),
                "contracts": _Obj(contractsByID={
                    5501: _Obj(contractID=5501, contractType="Courier", status="InProgress", endStationID=60008494, acceptorID=char_id, forCorp=False),
                }),
                "agents": _Obj(agentsByID={
                    3020034: _Obj(agentID=3020034, solarSystemID=30000142, stationID=60003754, agentTypeID=4, isLocator=True),
                    3020099: _Obj(agentID=3020099, solarSystemID=30000142, stationID=None, agentTypeID=2, isLocator=False),
                }),
                "journal": _Obj(missions={
                    7701: _Obj(missionID=7701, agentID=3020034, destStationID=60008494, missionType="Courier"),
                }),
                "slash": _Obj(remoteCommandList=["heal", "giveisk"]),
            },
        )
        fake_reg = _Obj(blockedWindowIDs=["Inventory"], GetWindows=lambda: [])
        fake_uc = _Obj(registry=fake_reg, layer=None, desktop=_Obj(width=1280, height=800))
        fake_sess = _Obj(userid=1, charid=char_id, corpid=1000009, solarsystemid=30000142, stationid=60003760, shipid=ship_id, mutating=0, role=0x6162004000000000)

        with mock.patch.object(hook.__builtin__, "session", fake_sess, create=True), \
             mock.patch.object(hook, "_has_live_world_session", return_value=True), \
             mock.patch.object(hook, "_get_uicore", return_value=fake_uc), \
             mock.patch.object(hook, "_ensure_windowed_mode"), \
             mock.patch.object(hook, "_install_flight_recorder_hooks"), \
             mock.patch.object(hook, "_install_warp_telemetry"):
            snap = hook._get_state_snapshot(fake_sm)

        get_inv_mock.assert_not_called()
        rpc_bomb.assert_not_called()
        self.assertEqual(snap["session"]["role"], 0x6162004000000000)
        self.assertEqual(snap["slash_state"]["commands_loaded"], True)
        self.assertEqual(snap["slash_state"]["remote_commands"], ["giveisk", "heal"])
        self.assertTrue(snap["industry_state"]["jobs_loaded"])
        self.assertEqual(snap["industry_state"]["manufacturing_used"], 2)
        self.assertEqual(snap["industry_state"]["manufacturing_max"], 2)
        self.assertEqual(snap["industry_state"]["research_used"], 0)
        self.assertEqual(snap["contracts_state"]["contracts_by_id"]["5501"]["end_station_id"], 60008494)
        self.assertEqual(snap["contracts_state"]["contracts_by_id"]["5501"]["acceptor_id"], char_id)
        self.assertIs(snap["contracts_state"]["contracts_by_id"]["5501"]["for_corp"], False)
        self.assertEqual(snap["agents_state"]["agents_by_id"]["3020034"]["station_id"], 60003754)
        self.assertEqual(snap["agents_state"]["agents_by_id"]["3020034"]["agent_type_id"], 4)
        self.assertIs(snap["agents_state"]["agents_by_id"]["3020034"]["is_locator"], True)
        self.assertIsNone(snap["agents_state"]["agents_by_id"]["3020099"]["station_id"])
        self.assertEqual(snap["agents_state"]["missions_by_id"]["7701"]["dest_station_id"], 60008494)
        self.assertEqual(snap["ship_state"]["special_fuel_bay_capacity_m3"], 5000.0)
        self.assertIs(snap["ship_state"]["can_jump"], True)
        self.assertEqual(snap["ship_state"]["jump_fuel_type_id"], 16274)
        self.assertEqual(snap["ship_state"]["jump_fuel_per_ly_base"], 1000.0)
        self.assertEqual(snap["ship_state"]["jump_drive_range_ly"], 5.0)
        self.assertEqual(snap["ship_state"]["modules"][0]["fuel_type_id"], 16274)
        self.assertEqual(snap["ship_state"]["modules"][0]["fuel_quantity"], 500)
        self.assertIs(snap["inventory_state"]["fuel_bay_seen"], True)
        self.assertEqual(snap["inventory_state"]["fuel_bay_item_quantities"], {"16274": 200})
        self.assertEqual(snap["inventory_state"]["special_bays"]["134"]["item_quantities"], {"34": 10})
        imeta = snap["inventory_state"]["item_metadata_by_id"]
        self.assertEqual(imeta["91001"]["custom_name"], "courier_cargo:42:7701")
        self.assertIs(imeta["91000"]["is_asset_safety_wrap"], True)
        self.assertIs(imeta["91002"]["in_asset_safety_wrap"], True)
        self.assertEqual(snap["ui"]["blocked_window_names"], ["Inventory"])

        # Empty unloaded skills dict {} must keep industry_max=None (never default to 1)
        unloaded_ind = hook._collect_cached_industry_state(fake_sm, fake_sess.__dict__, True, {"trained_skill_levels": {}})
        self.assertIsNone(unloaded_ind["manufacturing_max"])
        self.assertIsNone(unloaded_ind["research_max"])
        self.assertIsNone(unloaded_ind["reactions_max"])

        # Unhydrated attr 1549 on ship_item + missing static type omits special_fuel_bay_capacity_m3 (never defaults to 0.0!)
        unhydrated_ship = _Obj(itemID=ship_id, typeID=24550, locationID=30000142, flagID=0, categoryID=6)
        unhydrated_sm = _Obj(
            RemoteSvc=rpc_bomb,
            services={
                "godma": _Obj(stateManager=_Obj(invItems={ship_id: unhydrated_ship}, GetType=lambda tid: None)),
                "invCache": _Obj(inventories=fake_invs, GetInventoryFromId=get_inv_mock),
            },
        )
        with mock.patch.object(hook.__builtin__, "session", fake_sess, create=True), \
             mock.patch.object(hook, "_has_live_world_session", return_value=True), \
             mock.patch.object(hook, "_get_uicore", return_value=fake_uc), \
             mock.patch.object(hook, "_ensure_windowed_mode"), \
             mock.patch.object(hook, "_install_flight_recorder_hooks"), \
             mock.patch.object(hook, "_install_warp_telemetry"):
            unhydrated_snap = hook._get_state_snapshot(unhydrated_sm)
        self.assertNotIn("special_fuel_bay_capacity_m3", unhydrated_snap["ship_state"])

        # T3E-01: _collect_cached_agents_state must NOT coerce unparseable/zero/bool stationID to None or overwrite positive station_id on merge
        bad_agent_sm = _Obj(
            services={
                "agents": _Obj(
                    agentsByID={
                        3020501: _Obj(agentID=3020501, solarSystemID=30000142, stationID="unknown"),
                        3020502: _Obj(agentID=3020502, solarSystemID=30000142, stationID=0),
                        3020503: _Obj(agentID=3020503, solarSystemID=30000142, stationID=False),
                        3020504: _Obj(agentID=3020504, solarSystemID=30000142, stationID=60003754),
                        3020505: _Obj(agentID=3020505, solarSystemID=30000142, stationID=None),
                    }
                )
            }
        )
        partial_win_uc = _Obj(
            registry=_Obj(
                GetWindows=lambda: [
                    _Obj(destroyed=False, agentID=3020504, agent=_Obj(agentID=3020504, solarSystemID=30000142, stationID=None)),
                    _Obj(destroyed=False, agentID=3020505, agent=_Obj(agentID=3020505, solarSystemID=30000142, stationID="unknown")),
                ]
            )
        )
        with mock.patch.object(hook, "_get_uicore", return_value=partial_win_uc):
            collected_ag = hook._collect_cached_agents_state(bad_agent_sm, {"charid": 42, "solarsystemid2": 30000142}, True)
        ag_by_id = collected_ag["agents_by_id"]
        self.assertNotIn("station_id", ag_by_id["3020501"])
        self.assertNotIn("station_id", ag_by_id["3020502"])
        self.assertNotIn("station_id", ag_by_id["3020503"])
        self.assertEqual(ag_by_id["3020504"]["station_id"], 60003754)
        self.assertNotIn("station_id", ag_by_id["3020505"])
        # End-to-end into _verify_agent_not_colocated while docked: unparseable/zero/bool FAIL CLOSED while preserved positive Diff-station verifies
        docked_sess = {"charid": 42, "solarsystemid2": 30000142, "stationid": 60003760}
        for bad_aid in (3020501, 3020502, 3020503, 3020505):
            for act_k in (3, 14):
                self.assertFalse(
                    self.oracle.is_expected_user_error(
                        {"service": "agentMgr", "method": "DoAction", "args": f"({act_k}, {bad_aid})", "error": "UserError('AgentNotCoLocated', {})"},
                        "",
                        ui_state={"session": docked_sess, "agents_state": collected_ag},
                    )
                )
        self._assert_verified(
            {"service": "agentMgr", "method": "DoAction", "args": "(3, 3020504)", "error": "UserError('AgentNotCoLocated', {})"},
            {"session": docked_sess, "agents_state": collected_ag},
            expected_key="AgentNotCoLocated",
        )


if __name__ == "__main__":
    unittest.main()
