#!/usr/bin/env python3
"""Unit tests for live-client UI scenario harness fixes.

Covers:
  1. Pre-charsel state snapshot guard: `_get_state_snapshot` skips `bm_svc.GetBookmarks()`
     and other character-scoped RPC/service getters when `session.charid` is unset/0,
     while collecting bookmarks normally once a character is selected; `warp_to_location`
     likewise refuses to call `GetBookmarks()` before character selection.
  2. Overview tab switching (`select_overview_tab` / `switch_overview_tab`): clicks real
     V24 `OverviewTab` widgets with ordered fallback (`General` -> `WarpTo` -> `All`),
     fails closed when docked / missing Overview / unmatched tab, and `undock_navigate.json`
     switches away from filtered tabs (such as `Mining`) before stargate waits.
  3. Ship-capability-aware specialized holds (`open_mininghold` / `open_mineralhold`):
     invokes the real EVE command on a Rifter (587) and permits zero-window no-op ONLY
     when `allow_missing_ship_hold=True` AND dogma confirms capacity <= 0; strictly
     requires a visible window on a Venture (32880) for `mininghold` or Kryos (654) for
     `mineralhold`; fails closed when dogma is unavailable, when opt-in is False, or on
     command exception.
  4. `playtester.evaluate_scenario_checks` error ordering: surfaces underlying
     `action_ok=False` / widget-not-found errors ahead of downstream post-action
     check failures such as `expect_context_menu_item` (`context_menu=[]`), while
     preserving `wait_until_timeout` and `no_error_reply=False` semantics.
  5. Strict Stackless Python 2.7 AST syntax guard on modified in-client modules.
"""

from __future__ import annotations

import ast
import builtins
import importlib.util
import json
from pathlib import Path
import sys
import types
import unittest
from unittest import mock

HARNESS_DIR = Path(__file__).resolve().parent
if str(HARNESS_DIR) not in sys.path:
    sys.path.insert(0, str(HARNESS_DIR))

import playtester  # noqa: E402
import ui_scenario_scorecard as usc  # noqa: E402


_CACHED_IN_CLIENT = None


def _load_inclient_module(filename: str, mod_name: str, extra_modules=None):
    """Load a Stackless Py2.7 in-client module under host Python 3.9+ with stubs."""
    path = HARNESS_DIR / filename
    injected = {"__builtin__": builtins}
    if extra_modules:
        injected.update(extra_modules)

    prev_modules = {}
    for k, v in injected.items():
        prev_modules[k] = sys.modules.get(k)
        sys.modules[k] = v
    try:
        spec = importlib.util.spec_from_file_location(mod_name, str(path))
        assert spec is not None and spec.loader is not None
        mod = importlib.util.module_from_spec(spec)
        mod.__dict__.setdefault("unicode", type("_Py2UnicodeStub", (), {}))
        mod.__dict__.setdefault("basestring", str)
        spec.loader.exec_module(mod)
        return mod
    finally:
        for k, old in prev_modules.items():
            if old is None:
                sys.modules.pop(k, None)
            else:
                sys.modules[k] = old


def _load_helpers_and_hook():
    global _CACHED_IN_CLIENT
    if _CACHED_IN_CLIENT is None:
        helpers = _load_inclient_module("evomu_inclient_helpers.py", "_test_helpers_live_reg")
        hook = _load_inclient_module(
            "evomu_playtester_hook.py",
            "_test_hook_live_reg",
            extra_modules={"evomu_inclient_helpers": helpers},
        )
        _CACHED_IN_CLIENT = (helpers, hook)
    return _CACHED_IN_CLIENT


class OverviewTab:
    """Fake V24 OverviewTab widget matching live clickable_widgets layout."""

    def __init__(self, name: str, label: str, on_select=None, *, state=0, disabled=False, is_disabled=False, track_selected=False, initial_selected=False, flip_selected_on_click=True):
        self.name = name
        self.label = label
        self.display = True
        self.destroyed = False
        self.enabled = True
        self.state = state
        self.disabled = disabled
        self.isDisabled = is_disabled
        self.children = []
        self._on_select = on_select
        self.click_count = 0
        self._track_selected = track_selected
        self._flip_selected_on_click = flip_selected_on_click
        if track_selected:
            self.isSelected = bool(initial_selected)

    def IsSelected(self):
        if self._track_selected:
            return bool(self.isSelected)
        return True

    def HasEventHandler(self, evt: str) -> bool:
        return evt in ("OnClick", "OnMouseDown")

    def OnClick(self, *_args):
        self.click_count += 1
        if self._track_selected and self._flip_selected_on_click:
            self.isSelected = True
        if self._on_select is not None:
            self._on_select(self)


class OverviewTabContainer:
    def __init__(self, children, name="OverviewTabContainer", state=3):
        self.name = name
        self.display = True
        self.destroyed = False
        self.state = state
        self.children = list(children)


class OverviewTabBar:
    def __init__(self, children, name="OverviewTabBar", state=3):
        self.name = name
        self.display = True
        self.destroyed = False
        self.state = state
        self.children = list(children)


class OverviewTabLabel:
    def __init__(self, text="General", name="OverviewTabLabel"):
        self.name = name
        self.text = text
        self.display = True
        self.destroyed = False
        self.children = []


class OverviewTabGroup:
    def __init__(self, tabs):
        self.name = "OverviewTabGroup"
        self.display = True
        self.destroyed = False
        self.state = 3
        self.children = list(tabs)


class OverviewWindow:
    def __init__(self, tabs, caption="Overview (Mining: Mining)", window_id="overview", children_override=None):
        self.windowID = window_id
        self.name = window_id
        self.caption = caption
        self.display = True
        self.destroyed = False
        self.state = 3
        self.children = list(children_override) if children_override is not None else [OverviewTabGroup(tabs)]


class InventoryPrimary:
    def __init__(self, window_id="InventoryStation", caption="Inventory"):
        self.windowID = window_id
        self.name = window_id
        self.caption = caption
        self.display = True
        self.destroyed = False
        self.children = []


class TestPreCharSelectStateCollectorGuard(unittest.TestCase):
    """Fix 1: launch_login pre-charsel state snapshots must not call GetBookmarks or char RPCs."""

    def test_get_state_snapshot_skips_bookmarks_and_char_rpcs_when_charid_none_or_zero(self):
        _, hook = _load_helpers_and_hook()
        calls = []

        def _make_spy(name, ret):
            def _fn(*_a, **_kw):
                calls.append(name)
                return ret
            return _fn

        bm_svc = types.SimpleNamespace(
            bookmarkMap=None,
            GetBookmarks=_make_spy("bookmarkSvc.GetBookmarks", {1: types.SimpleNamespace(memo="Safe")}),
        )
        sq_svc = types.SimpleNamespace(GetQueue=_make_spy("skillqueue.GetQueue", []))
        sk_svc = types.SimpleNamespace(GetSkills=_make_spy("skills.GetSkills", {}))
        w_svc = types.SimpleNamespace(GetWealth=_make_spy("wallet.GetWealth", 1000.0))
        ap_svc = types.SimpleNamespace(GetState=_make_spy("autoPilot.GetState", False))
        starmap_svc = types.SimpleNamespace(
            GetWaypoints=_make_spy("starmap.GetWaypoints", []),
            GetDestinationPath=_make_spy("starmap.GetDestinationPath", []),
        )
        cw_svc = types.SimpleNamespace(
            HaveWeaponsTimer=_make_spy("crimewatchSvc.HaveWeaponsTimer", False),
            GetWeaponsTimers=_make_spy("crimewatchSvc.GetWeaponsTimers", (0, None)),
            IsCriminal=_make_spy("crimewatchSvc.IsCriminal", False),
        )
        tgt_svc = types.SimpleNamespace(GetTargets=_make_spy("target.GetTargets", []))
        vs_svc = types.SimpleNamespace(
            GetCurrentViewInfo=lambda: types.SimpleNamespace(name="charsel"),
        )
        svcs = {
            "bookmarkSvc": bm_svc,
            "skillqueue": sq_svc,
            "skills": sk_svc,
            "wallet": w_svc,
            "autoPilot": ap_svc,
            "starmap": starmap_svc,
            "crimewatchSvc": cw_svc,
            "target": tgt_svc,
            "viewState": vs_svc,
        }
        fake_sm = types.SimpleNamespace(services=svcs, GetService=lambda n: svcs.get(n))

        for bad_charid in (None, 0):
            calls.clear()
            sess = types.SimpleNamespace(userid=1, charid=bad_charid, stationid=None, solarsystemid=None)
            with mock.patch.dict(builtins.__dict__, {"session": sess, "sm": fake_sm}, clear=False), \
                 mock.patch.object(hook, "__builtin__", types.SimpleNamespace(session=sess, sm=fake_sm)), \
                 mock.patch.object(hook, "_get_uicore", return_value=None):
                snap = hook._get_state_snapshot(fake_sm)
            self.assertEqual(
                calls,
                [],
                f"Expected zero char-scoped RPC/service calls for charid={bad_charid!r}, got {calls}",
            )
            self.assertEqual(snap["bookmarks_state"], {"count": None, "names": [], "items": []})
            self.assertEqual(snap["active_view"], "charsel")
            self.assertEqual(snap["locked_targets"], [])
            self.assertIsNone(snap["wallet_state"]["isk_balance"])

    def test_get_state_snapshot_collects_bookmarks_when_charid_selected(self):
        _, hook = _load_helpers_and_hook()
        bm_calls = []

        def _get_bms():
            bm_calls.append(True)
            return {
                77701: types.SimpleNamespace(bookmarkID=77701, memo="Scenario Planet Spot"),
                77702: types.SimpleNamespace(bookmarkID=77702, memo="Home Station"),
            }

        bm_svc = types.SimpleNamespace(bookmarkMap=None, GetBookmarks=_get_bms)
        vs_svc = types.SimpleNamespace(GetCurrentViewInfo=lambda: types.SimpleNamespace(name="hangar"))
        svcs = {"bookmarkSvc": bm_svc, "viewState": vs_svc}
        fake_sm = types.SimpleNamespace(services=svcs, GetService=lambda n: svcs.get(n))
        sess = types.SimpleNamespace(userid=1, charid=90000001, stationid=60003760, solarsystemid2=30000142)

        with mock.patch.dict(builtins.__dict__, {"session": sess, "sm": fake_sm}, clear=False), \
             mock.patch.object(hook, "__builtin__", types.SimpleNamespace(session=sess, sm=fake_sm)), \
             mock.patch.object(hook, "_get_uicore", return_value=None):
            snap = hook._get_state_snapshot(fake_sm)

        self.assertEqual(len(bm_calls), 1)
        self.assertEqual(snap["bookmarks_state"]["count"], 2)
        self.assertIn("Scenario Planet Spot", snap["bookmarks_state"]["names"])
        self.assertIn("Home Station", snap["bookmarks_state"]["names"])

    def test_warp_to_location_skips_get_bookmarks_when_charid_unset(self):
        _, hook = _load_helpers_and_hook()
        bm_calls = []
        bm_svc = types.SimpleNamespace(
            bookmarkMap=None,
            GetBookmarks=lambda: bm_calls.append(True) or {},
        )
        fake_sm = types.SimpleNamespace(services={"bookmarkSvc": bm_svc}, GetService=lambda n: {"bookmarkSvc": bm_svc}.get(n))
        sess = types.SimpleNamespace(userid=1, charid=None, stationid=None, solarsystemid=None)
        snap = {"open_windows": [], "modals": [], "ui": {}, "space": {}, "skills_state": {}, "wallet_state": {}, "active_view": "charsel"}

        # Case 1: Charsel session (charid=None, no world session) -> blocked before touching bookmarkSvc
        with mock.patch.dict(sys.modules, {"uthread": None}), \
             mock.patch.dict(builtins.__dict__, {"session": sess, "sm": fake_sm}, clear=False), \
             mock.patch.object(hook, "__builtin__", types.SimpleNamespace(session=sess, sm=fake_sm)), \
             mock.patch.object(hook.H, "_sleep_ms", create=True), \
             mock.patch.object(hook, "_install_flight_recorder_hooks"), \
             mock.patch.object(hook, "_install_warp_telemetry"), \
             mock.patch.object(hook, "_get_uicore", return_value=None), \
             mock.patch.object(hook, "_wait_session_settled"), \
             mock.patch.object(hook, "_get_state_snapshot", return_value=snap), \
             mock.patch.object(hook, "_settle_after_action", return_value=0):
            res = hook._execute_action(fake_sm, {"type": "warp_to_location", "target": "Scenario Planet Spot"})

        self.assertFalse(res.get("ok"))
        self.assertEqual(bm_calls, [])

        # Case 2: Even if _world_action_block_error is clear, direct warp_to_location guard skips GetBookmarks()
        with mock.patch.dict(sys.modules, {"uthread": None}), \
             mock.patch.dict(builtins.__dict__, {"session": sess, "sm": fake_sm}, clear=False), \
             mock.patch.object(hook, "__builtin__", types.SimpleNamespace(session=sess, sm=fake_sm)), \
             mock.patch.object(hook.H, "_sleep_ms", create=True), \
             mock.patch.object(hook, "_world_action_block_error", return_value=""), \
             mock.patch.object(hook, "_install_flight_recorder_hooks"), \
             mock.patch.object(hook, "_install_warp_telemetry"), \
             mock.patch.object(hook, "_get_uicore", return_value=None), \
             mock.patch.object(hook, "_wait_session_settled"), \
             mock.patch.object(hook, "_get_state_snapshot", return_value=snap), \
             mock.patch.object(hook, "_settle_after_action", return_value=0):
            res2 = hook._execute_action(fake_sm, {"type": "warp_to_location", "target": "Scenario Planet Spot"})

        self.assertFalse(res2.get("ok"))
        self.assertEqual(bm_calls, [])
        self.assertIn("session.charid", str(res2.get("error") or ""))

    def test_save_location_fails_closed_without_charid_and_skips_bookmark_svc(self):
        _, hook = _load_helpers_and_hook()
        svc_lookups = []
        bm_calls = []
        bm_svc = types.SimpleNamespace(
            bookmarkMap=None,
            GetBookmarks=lambda: bm_calls.append("GetBookmarks") or {},
            BookmarkLocation=lambda *a: bm_calls.append(("BookmarkLocation", a)),
        )

        def _get_svc(name):
            svc_lookups.append(name)
            return {"bookmarkSvc": bm_svc}.get(name)

        fake_sm = types.SimpleNamespace(services={"bookmarkSvc": bm_svc}, GetService=_get_svc)
        sess_charsel = types.SimpleNamespace(userid=1, charid=None, stationid=None, solarsystemid=None)
        snap = {"open_windows": [], "modals": [], "ui": {}, "space": {}, "skills_state": {}, "wallet_state": {}, "active_view": "charsel"}

        # Case 1: Normal charsel block
        with mock.patch.dict(sys.modules, {"uthread": None}), \
             mock.patch.dict(builtins.__dict__, {"session": sess_charsel, "sm": fake_sm}, clear=False), \
             mock.patch.object(hook, "__builtin__", types.SimpleNamespace(session=sess_charsel, sm=fake_sm)), \
             mock.patch.object(hook.H, "_sleep_ms", create=True), \
             mock.patch.object(hook, "_install_flight_recorder_hooks"), \
             mock.patch.object(hook, "_install_warp_telemetry"), \
             mock.patch.object(hook, "_get_uicore", return_value=None), \
             mock.patch.object(hook, "_wait_session_settled"), \
             mock.patch.object(hook, "_get_state_snapshot", return_value=snap), \
             mock.patch.object(hook, "_settle_after_action", return_value=0):
            res1 = hook._execute_action(fake_sm, {"type": "save_location", "target": "Spot"})
        self.assertFalse(res1.get("ok"))
        self.assertEqual(bm_calls, [])
        self.assertEqual(svc_lookups, [])

        # Case 2: Direct save_location guard with _world_action_block_error cleared
        with mock.patch.dict(sys.modules, {"uthread": None}), \
             mock.patch.dict(builtins.__dict__, {"session": sess_charsel, "sm": fake_sm}, clear=False), \
             mock.patch.object(hook, "__builtin__", types.SimpleNamespace(session=sess_charsel, sm=fake_sm)), \
             mock.patch.object(hook.H, "_sleep_ms", create=True), \
             mock.patch.object(hook, "_world_action_block_error", return_value=""), \
             mock.patch.object(hook, "_install_flight_recorder_hooks"), \
             mock.patch.object(hook, "_install_warp_telemetry"), \
             mock.patch.object(hook, "_get_uicore", return_value=None), \
             mock.patch.object(hook, "_wait_session_settled"), \
             mock.patch.object(hook, "_get_state_snapshot", return_value=snap), \
             mock.patch.object(hook, "_settle_after_action", return_value=0):
            res2 = hook._execute_action(fake_sm, {"type": "save_location", "target": "Spot"})
        self.assertFalse(res2.get("ok"))
        self.assertIn("session.charid", str(res2.get("error") or ""))
        self.assertEqual(bm_calls, [])
        self.assertEqual(svc_lookups, [])


class TestOverviewTabSwitchingAndUndockNavigate(unittest.TestCase):
    """Fix 2: Overview tab switching away from Mining + undock_navigate.json schema validation."""

    def _run_overview_action(self, hook, action, tabs, sess, caption="Overview (Mining: Mining)"):
        ov_ref = [None]

        def _on_tab_click(tab):
            if ov_ref[0] is not None:
                ov_ref[0].caption = f"Overview ({tab.label}: {tab.label})"

        tab_objs = [OverviewTab(name, lbl, on_select=_on_tab_click) for name, lbl in tabs]
        ov_win = OverviewWindow(tab_objs, caption=caption)
        ov_ref[0] = ov_win
        reg = types.SimpleNamespace(GetWindows=lambda: [ov_win] if tabs is not None else [])
        fake_uc = types.SimpleNamespace(registry=reg, layer=types.SimpleNamespace(main=types.SimpleNamespace(children=[])), uilib=None)
        fake_sm = types.SimpleNamespace(services={}, GetService=lambda _n: None)
        snap = {"open_windows": [], "modals": [], "ui": {}, "space": {"in_space": True}, "skills_state": {}, "wallet_state": {}, "active_view": "inflight"}

        with mock.patch.dict(sys.modules, {"uthread": None}), \
             mock.patch.dict(builtins.__dict__, {"session": sess, "sm": fake_sm}, clear=False), \
             mock.patch.object(hook, "__builtin__", types.SimpleNamespace(session=sess, sm=fake_sm)), \
             mock.patch.object(hook.H, "_sleep_ms", create=True), \
             mock.patch.object(hook, "_install_flight_recorder_hooks"), \
             mock.patch.object(hook, "_install_warp_telemetry"), \
             mock.patch.object(hook, "_get_uicore", return_value=fake_uc), \
             mock.patch.object(hook, "_wait_session_settled"), \
             mock.patch.object(hook, "_get_state_snapshot", return_value=snap), \
             mock.patch.object(hook, "_settle_after_action", return_value=0):
            res = hook._execute_action(fake_sm, action)
        return res, ov_win, tab_objs

    def test_select_overview_tab_switches_mining_to_general_and_supports_fallbacks(self):
        _, hook = _load_helpers_and_hook()
        in_space = types.SimpleNamespace(userid=1, charid=90000001, solarsystemid=30000142, stationid=None, structureid=None)
        default_tabs = [
            ("OverviewTab_DefaultPreset_639452", "General"),
            ("OverviewTab_DefaultPreset_639437", "Targets"),
            ("OverviewTab_DefaultPreset_639442", "Mining"),
            ("OverviewTab_DefaultPreset_639448", "WarpTo"),
            ("OverviewTab_DefaultPreset_639443", "All"),
        ]

        # Primary match: switches from Mining to General
        res, ov_win, tab_objs = self._run_overview_action(
            hook,
            {"type": "select_overview_tab", "target": "General", "fallback_targets": ["WarpTo", "All"]},
            default_tabs,
            in_space,
        )
        self.assertTrue(res.get("ok"), res)
        self.assertEqual(res.get("selected_overview_tab"), "General")
        self.assertEqual(ov_win.caption, "Overview (General: General)")
        self.assertEqual(tab_objs[0].click_count, 1)
        self.assertEqual(tab_objs[2].click_count, 0)

        # Fallback 1: when General is missing, switches to WarpTo via alias switch_overview_tab
        no_general_tabs = [t for t in default_tabs if t[1] != "General"]
        res_fb1, ov_fb1, _ = self._run_overview_action(
            hook,
            {"type": "switch_overview_tab", "target": "General", "fallback_targets": ["WarpTo", "All"]},
            no_general_tabs,
            in_space,
        )
        self.assertTrue(res_fb1.get("ok"), res_fb1)
        self.assertEqual(res_fb1.get("selected_overview_tab"), "WarpTo")
        self.assertEqual(ov_fb1.caption, "Overview (WarpTo: WarpTo)")

        # Fallback 2: when General & WarpTo are missing, falls back to All
        only_mining_all = [t for t in default_tabs if t[1] in ("Mining", "All")]
        res_fb2, ov_fb2, _ = self._run_overview_action(
            hook,
            {"type": "select_overview_tab", "target": "General", "fallback_targets": ["WarpTo", "All"]},
            only_mining_all,
            in_space,
        )
        self.assertTrue(res_fb2.get("ok"), res_fb2)
        self.assertEqual(res_fb2.get("selected_overview_tab"), "All")
        self.assertEqual(ov_fb2.caption, "Overview (All: All)")

        # Fail-closed: unmatched explicit tab without fallback does not click unrelated tabs
        res_miss, ov_miss, miss_tabs = self._run_overview_action(
            hook,
            {"type": "select_overview_tab", "target": "CustomCombat"},
            default_tabs,
            in_space,
        )
        self.assertFalse(res_miss.get("ok"))
        self.assertIn("no matching Overview tab found", str(res_miss.get("error") or ""))
        self.assertEqual(ov_miss.caption, "Overview (Mining: Mining)")
        self.assertEqual(sum(t.click_count for t in miss_tabs), 0)

        # Fail-closed: docked session rejects select_overview_tab
        docked = types.SimpleNamespace(userid=1, charid=90000001, solarsystemid=30000142, stationid=60003760, structureid=None)
        res_dk, _, _ = self._run_overview_action(
            hook,
            {"type": "select_overview_tab", "target": "General"},
            default_tabs,
            docked,
        )
        self.assertFalse(res_dk.get("ok"))
        self.assertIn("undocked in space", str(res_dk.get("error") or ""))

    def test_undock_navigate_switches_overview_before_gate_wait_and_all_scenarios_validate(self):
        loaded = playtester.load_scenario_file(usc.SCENARIOS_DIR / "undock_navigate.json")
        step_ids = [s["id"] for s in loaded["steps"]]
        self.assertIn("switch_overview_navigation", step_ids)
        idx_undock = step_ids.index("undock")
        idx_switch = step_ids.index("switch_overview_navigation")
        idx_select = step_ids.index("select_overview_station")
        idx_gate1 = step_ids.index("wait_gate_1_sobaseki")
        self.assertGreater(idx_switch, idx_undock)
        self.assertLess(idx_switch, idx_select)
        self.assertLess(idx_switch, idx_gate1)

        sw_step = loaded["steps"][idx_switch]
        self.assertEqual(sw_step["action"]["type"], "select_overview_tab")
        self.assertEqual(sw_step["action"]["target"], "General")
        self.assertEqual(sw_step["action"]["fallback_targets"], ["WarpTo", "All"])
        self.assertTrue(sw_step["checks"].get("celestials_in_overview"))
        self.assertTrue(sw_step["checks"].get("no_client_exception"))
        self.assertTrue(sw_step["checks"].get("no_error_reply"))

        # All 6 canonical scenarios pass catalog + load_scenario_file validation
        cat_res = usc.validate_catalog_files(loader=playtester.load_scenario_file)
        self.assertTrue(cat_res["ok"], cat_res["errors"])
        self.assertEqual(cat_res["scenario_count"], 6)
        self.assertEqual(cat_res["total_steps"], 359)

    def test_select_overview_tab_rejects_non_click_outcomes_and_retries_tooltip_once(self):
        _, hook = _load_helpers_and_hook()
        gen_tab = OverviewTab("OverviewTab_DefaultPreset_639452", "General", track_selected=True, initial_selected=True)
        ov_win = OverviewWindow([gen_tab], caption="Overview (Mining: Mining)")
        fake_uc = types.SimpleNamespace(
            registry=types.SimpleNamespace(GetWindows=lambda: [ov_win]),
            layer=types.SimpleNamespace(main=types.SimpleNamespace(children=[])),
            uilib=None,
        )

        # Every non-activating click result must fail closed
        for bad_click in (
            "noop",
            "disabled_widget(OverviewTab_DefaultPreset_639452)",
            "disabled_selected_item_button(OverviewTab_DefaultPreset_639452)",
            "RaiseWindow(overview)",
        ):
            with mock.patch.object(hook, "_invoke_widget_click", return_value=bad_click) as clk_m, \
                 mock.patch.object(hook.H, "_sleep_ms", create=True):
                res = hook._select_overview_tab(fake_uc, "General")
            self.assertFalse(res.get("ok"), f"Expected fail-closed for {bad_click!r}, got {res!r}")
            self.assertIn("OverviewTab click rejected", str(res.get("error") or ""))
            self.assertEqual(clk_m.call_count, 1)

        # CloseTooltipPanel(...) retries once; if retry STILL closes tooltip, fail closed
        with mock.patch.object(
            hook,
            "_invoke_widget_click",
            side_effect=[
                "CloseTooltipPanel(OverviewTab_DefaultPreset_639452)",
                "CloseTooltipPanel(OverviewTab_DefaultPreset_639452)",
            ],
        ) as clk_tt_fail, mock.patch.object(hook.H, "_sleep_ms", create=True):
            res_tt_fail = hook._select_overview_tab(fake_uc, "General")
        self.assertFalse(res_tt_fail.get("ok"), res_tt_fail)
        self.assertEqual(clk_tt_fail.call_count, 2)
        self.assertIn("CloseTooltipPanel(", str(res_tt_fail.get("error") or ""))

        # CloseTooltipPanel(...) retries once and succeeds when retry activates the tab
        with mock.patch.object(
            hook,
            "_invoke_widget_click",
            side_effect=[
                "CloseTooltipPanel(OverviewTab_DefaultPreset_639452)",
                "OnClick(OverviewTab_DefaultPreset_639452)",
            ],
        ) as clk_tt_ok, mock.patch.object(hook.H, "_sleep_ms", create=True):
            res_tt_ok = hook._select_overview_tab(fake_uc, "General")
        self.assertTrue(res_tt_ok.get("ok"), res_tt_ok)
        self.assertEqual(clk_tt_ok.call_count, 2)
        self.assertEqual(res_tt_ok.get("selected_overview_tab"), "General")

    def test_collect_overview_tab_widgets_descends_wrappers_and_skips_non_pickable(self):
        _, hook = _load_helpers_and_hook()
        disabled_general = OverviewTab("OverviewTab_DefaultPreset_639452", "General", state=1)
        is_disabled_targets = OverviewTab("OverviewTab_DefaultPreset_639437", "Targets", is_disabled=True)
        disabled_flag_mining = OverviewTab("OverviewTab_DefaultPreset_639442", "Mining", disabled=True)
        pickable_warpto = OverviewTab("OverviewTab_DefaultPreset_639448", "WarpTo", state=0)
        pickable_all = OverviewTab("OverviewTab_DefaultPreset_639443", "All", state=0)
        decoy_label = OverviewTabLabel("General", name="OverviewTabLabel")

        nested_tree = [
            OverviewTabContainer(
                [
                    OverviewTabBar(
                        [
                            decoy_label,
                            disabled_general,
                            is_disabled_targets,
                            disabled_flag_mining,
                            pickable_warpto,
                            pickable_all,
                        ],
                        name="OverviewTabBar",
                        state=3,
                    )
                ],
                name="OverviewTabContainer",
                state=3,
            )
        ]
        ov_win = OverviewWindow([], caption="Overview (Mining: Mining)", children_override=nested_tree)
        collected = hook._collect_overview_tab_widgets(ov_win)
        self.assertEqual(collected, [pickable_warpto, pickable_all])

        # With General disabled (non-pickable), ordered fallback selects pickable WarpTo
        fake_uc = types.SimpleNamespace(
            registry=types.SimpleNamespace(GetWindows=lambda: [ov_win]),
            layer=types.SimpleNamespace(main=types.SimpleNamespace(children=[])),
            uilib=None,
        )
        with mock.patch.object(hook.H, "_sleep_ms", create=True):
            res = hook._select_overview_tab(fake_uc, "General", fallback_targets=["WarpTo", "All"])
        self.assertTrue(res.get("ok"), res)
        self.assertEqual(res.get("selected_overview_tab"), "WarpTo")
        self.assertEqual(pickable_warpto.click_count, 1)
        self.assertEqual(disabled_general.click_count, 0)

    def test_select_overview_tab_verifies_post_click_selection_state_and_non_ascii_labels(self):
        _, hook = _load_helpers_and_hook()

        # Tab exposes isSelected/IsSelected and remains False after click -> MUST fail closed
        stuck_tab = OverviewTab(
            "OverviewTab_DefaultPreset_639452",
            "General",
            track_selected=True,
            initial_selected=False,
            flip_selected_on_click=False,
        )
        ov_stuck = OverviewWindow([stuck_tab], caption="Overview (Mining: Mining)")
        uc_stuck = types.SimpleNamespace(
            registry=types.SimpleNamespace(GetWindows=lambda: [ov_stuck]),
            layer=types.SimpleNamespace(main=types.SimpleNamespace(children=[])),
            uilib=None,
        )
        with mock.patch.object(hook.H, "_sleep_ms", create=True):
            res_stuck = hook._select_overview_tab(uc_stuck, "General")
        self.assertFalse(res_stuck.get("ok"), res_stuck)
        self.assertEqual(stuck_tab.click_count, 1)
        self.assertIn("did not become selected", str(res_stuck.get("error") or ""))

        # Tab exposes isSelected/IsSelected and flips to True on click + non-ASCII windowID and label
        unicode_tab = OverviewTab(
            "OverviewTab_Custom_Fr",
            "G\u00e9n\u00e9ral",
            track_selected=True,
            initial_selected=False,
            flip_selected_on_click=True,
        )
        ov_uni = OverviewWindow(
            [unicode_tab],
            caption="Overview (G\u00e9n\u00e9ral)",
            window_id="overview_\u00fcbersicht",
        )
        uc_uni = types.SimpleNamespace(
            registry=types.SimpleNamespace(GetWindows=lambda: [ov_uni]),
            layer=types.SimpleNamespace(main=types.SimpleNamespace(children=[])),
            uilib=None,
        )
        with mock.patch.object(hook.H, "_sleep_ms", create=True):
            res_uni = hook._select_overview_tab(uc_uni, "g\u00e9n\u00e9ral")
        self.assertTrue(res_uni.get("ok"), res_uni)
        self.assertTrue(unicode_tab.IsSelected())
        self.assertEqual(res_uni.get("selected_overview_tab"), "G\u00e9n\u00e9ral")

        # Tab exposing only bool attribute `isSelected=False` (no IsSelected method) also fails closed
        class _AttrOnlyTab:
            name = "OverviewTab_DefaultPreset_639452"
            label = "General"
            display = True
            destroyed = False
            enabled = True
            state = 0
            children = []
            isSelected = False

            def HasEventHandler(self, evt):
                return evt == "OnClick"

            def OnClick(self, *_a):
                pass

        ov_attr = OverviewWindow([_AttrOnlyTab()], caption="Overview (Mining: Mining)")
        uc_attr = types.SimpleNamespace(
            registry=types.SimpleNamespace(GetWindows=lambda: [ov_attr]),
            layer=types.SimpleNamespace(main=types.SimpleNamespace(children=[])),
            uilib=None,
        )
        with mock.patch.object(hook.H, "_sleep_ms", create=True):
            res_attr = hook._select_overview_tab(uc_attr, "General")
        self.assertFalse(res_attr.get("ok"), res_attr)
        self.assertIn("did not become selected", str(res_attr.get("error") or ""))


class TestShipHoldCapabilityAndWindowSweep(unittest.TestCase):
    """Fix 3A: ship-capability-aware open_mininghold and open_mineralhold with fail-closed checks."""

    def _run_open_hold(
        self,
        hook,
        target: str,
        *,
        ship_type_id,
        hold_attrs=None,
        opens_window: bool = False,
        raise_on_cmd=None,
        allow_missing_ship_hold: bool = True,
        include_dogma: bool = True,
    ):
        windows = []
        cmd_calls = []

        def _make_cmd(cmd_name):
            def _fn():
                cmd_calls.append(cmd_name)
                if raise_on_cmd is not None:
                    raise raise_on_cmd
                if opens_window:
                    windows.append(InventoryPrimary("InventoryStation", "Inventory"))
            return _fn

        cmd_svc = types.SimpleNamespace(
            OpenGeneralMiningHoldOfActiveShip=_make_cmd("OpenGeneralMiningHoldOfActiveShip"),
            OpenMineralHoldOfActiveShip=_make_cmd("OpenMineralHoldOfActiveShip"),
        )
        reg = types.SimpleNamespace(GetWindows=lambda: list(windows))
        fake_uc = types.SimpleNamespace(cmd=cmd_svc, registry=reg, layer=None, desktop=None)

        ship_id = 100000001
        svcs = {}
        if include_dogma and ship_type_id is not None:
            attrs = dict(hold_attrs or {})
            ship_item = types.SimpleNamespace(itemID=ship_id, typeID=ship_type_id)
            state_mgr = types.SimpleNamespace(
                invItems={ship_id: ship_item},
                GetType=lambda tid: types.SimpleNamespace(typeID=tid),
            )
            d_loc = types.SimpleNamespace(
                GetAccurateAttributeValue=lambda iid, aid: attrs.get(aid, 0.0) if iid == ship_id else None,
            )
            svcs["godma"] = types.SimpleNamespace(stateManager=state_mgr)
            svcs["clientDogmaIM"] = types.SimpleNamespace(GetDogmaLocation=lambda: d_loc)

        fake_sm = types.SimpleNamespace(services=svcs, GetService=lambda n: svcs.get(n))
        sess = types.SimpleNamespace(
            userid=1,
            charid=90000001,
            stationid=60003760,
            solarsystemid2=30000142,
            shipid=ship_id if ship_type_id is not None else None,
        )
        snap = {"open_windows": [], "modals": [], "ui": {}, "space": {}, "skills_state": {}, "wallet_state": {}, "active_view": "hangar"}
        action = {
            "type": "open_window",
            "target": target,
            "require_window_open": True,
            "click_top_tabs": True,
            "wait_ms": 0,
        }
        if allow_missing_ship_hold:
            action["allow_missing_ship_hold"] = True

        with mock.patch.dict(sys.modules, {"uthread": None}), \
             mock.patch.dict(builtins.__dict__, {"session": sess, "sm": fake_sm}, clear=False), \
             mock.patch.object(hook, "__builtin__", types.SimpleNamespace(session=sess, sm=fake_sm)), \
             mock.patch.object(hook.H, "_sleep_ms", create=True), \
             mock.patch.object(hook, "_install_flight_recorder_hooks"), \
             mock.patch.object(hook, "_install_warp_telemetry"), \
             mock.patch.object(hook, "_get_uicore", return_value=fake_uc), \
             mock.patch.object(hook, "_wait_session_settled"), \
             mock.patch.object(hook, "_get_state_snapshot", return_value=snap), \
             mock.patch.object(hook, "_settle_after_action", return_value=0):
            res = hook._execute_action(fake_sm, action)
        return res, cmd_calls

    def test_rifter_587_mininghold_and_mineralhold_noop_only_with_opt_in(self):
        _, hook = _load_helpers_and_hook()

        # Rifter (587) with allow_missing_ship_hold=True: invokes real cmd, passes cleanly as no-op
        res_m, calls_m = self._run_open_hold(
            hook, "mininghold", ship_type_id=587, hold_attrs={1556: 0.0, 1558: 0.0}, opens_window=False, allow_missing_ship_hold=True
        )
        self.assertTrue(res_m.get("ok"), res_m)
        self.assertEqual(calls_m, ["OpenGeneralMiningHoldOfActiveShip"])
        self.assertTrue(res_m.get("ship_lacks_hold"))
        self.assertEqual(res_m.get("ship_type_id"), 587)
        self.assertEqual(res_m.get("opened_window_count"), 0)

        res_min, calls_min = self._run_open_hold(
            hook, "mineralhold", ship_type_id=587, hold_attrs={1556: 0.0, 1558: 0.0}, opens_window=False, allow_missing_ship_hold=True
        )
        self.assertTrue(res_min.get("ok"), res_min)
        self.assertEqual(calls_min, ["OpenMineralHoldOfActiveShip"])
        self.assertTrue(res_min.get("ship_lacks_hold"))
        self.assertEqual(res_min.get("ship_type_id"), 587)

        # Without allow_missing_ship_hold=True (default): FAILS CLOSED with actionable ship error
        res_def, calls_def = self._run_open_hold(
            hook, "mininghold", ship_type_id=587, hold_attrs={1556: 0.0}, opens_window=False, allow_missing_ship_hold=False
        )
        self.assertFalse(res_def.get("ok"))
        self.assertEqual(calls_def, ["OpenGeneralMiningHoldOfActiveShip"])
        self.assertIn("active ship type 587 has no General Mining Hold", str(res_def.get("error") or ""))

    def test_venture_32880_and_kryos_654_strictly_require_visible_window(self):
        _, hook = _load_helpers_and_hook()

        # Venture (32880) HAS General Mining Hold (5000 m3): failing to open MUST FAIL CLOSED even with opt-in!
        res_v_fail, _ = self._run_open_hold(
            hook, "mininghold", ship_type_id=32880, hold_attrs={1556: 5000.0, 1558: 0.0}, opens_window=False, allow_missing_ship_hold=True
        )
        self.assertFalse(res_v_fail.get("ok"))
        self.assertIn("active ship type 32880 has General Mining Hold", str(res_v_fail.get("error") or ""))

        # Venture (32880) opening visible InventoryPrimary succeeds normally
        res_v_ok, _ = self._run_open_hold(
            hook, "mininghold", ship_type_id=32880, hold_attrs={1556: 5000.0, 1558: 0.0}, opens_window=True, allow_missing_ship_hold=True
        )
        self.assertTrue(res_v_ok.get("ok"), res_v_ok)
        self.assertFalse(res_v_ok.get("ship_lacks_hold", False))
        self.assertEqual(res_v_ok.get("opened_window_count"), 1)

        # Kryos (654) HAS Mineral Hold (50000 m3): failing to open MUST FAIL CLOSED even with opt-in!
        res_k_fail, _ = self._run_open_hold(
            hook, "mineralhold", ship_type_id=654, hold_attrs={1556: 0.0, 1558: 50000.0}, opens_window=False, allow_missing_ship_hold=True
        )
        self.assertFalse(res_k_fail.get("ok"))
        self.assertIn("active ship type 654 has Mineral Hold", str(res_k_fail.get("error") or ""))

        # Kryos (654) opening visible InventoryPrimary succeeds normally
        res_k_ok, _ = self._run_open_hold(
            hook, "mineralhold", ship_type_id=654, hold_attrs={1556: 0.0, 1558: 50000.0}, opens_window=True, allow_missing_ship_hold=True
        )
        self.assertTrue(res_k_ok.get("ok"), res_k_ok)
        self.assertFalse(res_k_ok.get("ship_lacks_hold", False))

    def test_open_mininghold_fails_closed_when_dogma_missing_or_command_raises(self):
        _, hook = _load_helpers_and_hook()

        # Dogma unavailable (cannot prove ship lacks hold): MUST FAIL CLOSED even with opt-in
        res_no_dogma, _ = self._run_open_hold(
            hook, "mininghold", ship_type_id=587, opens_window=False, allow_missing_ship_hold=True, include_dogma=False
        )
        self.assertFalse(res_no_dogma.get("ok"))
        self.assertIn("produced no visible window", str(res_no_dogma.get("error") or ""))

        # Command raises an exception on Rifter (587): MUST FAIL CLOSED
        res_exc, _ = self._run_open_hold(
            hook,
            "mininghold",
            ship_type_id=587,
            hold_attrs={1556: 0.0},
            opens_window=False,
            raise_on_cmd=RuntimeError("UnexpectedHoldCrash"),
            allow_missing_ship_hold=True,
        )
        self.assertFalse(res_exc.get("ok"))
        self.assertIn("UnexpectedHoldCrash", str(res_exc.get("error") or ""))

    def test_window_sweep_scenario_configures_mininghold_and_mineralhold_honestly(self):
        loaded = playtester.load_scenario_file(usc.SCENARIOS_DIR / "window_sweep.json")
        by_id = {s["id"]: s for s in loaded["steps"]}
        for step_id, target in (("open_mininghold", "mininghold"), ("open_mineralhold", "mineralhold")):
            self.assertIn(step_id, by_id)
            st = by_id[step_id]
            self.assertEqual(st["action"]["target"], target)
            self.assertTrue(st["action"].get("require_window_open"))
            self.assertTrue(st["action"].get("allow_missing_ship_hold"))
            self.assertTrue(st["checks"].get("no_error_reply"))
            self.assertTrue(st["checks"].get("no_client_exception"))
            self.assertTrue(st["checks"].get("no_server_unimplemented_rpc"))


class TestPlaytesterErrorOrdering(unittest.TestCase):
    """Fix 3B: surface underlying action/widget-not-found error ahead of context_menu=[]."""

    def test_widget_not_found_surfaces_ahead_of_expect_context_menu_item_empty(self):
        checks = {
            "expect_context_menu_item": "Warp to Location",
            "no_client_exception": True,
            "no_error_reply": True,
        }
        exec_res = {
            "action_ok": False,
            "action_error": "widget 'Encounter Coordinate' not found in visible uicore layers",
            "flight_recorder": {},
        }
        post_state = {"context_menu": [], "ui": {"context_menu": []}}

        ok, failed_key, reason = playtester.evaluate_scenario_checks(checks, {}, post_state, exec_res)
        self.assertFalse(ok)
        self.assertEqual(failed_key, "no_error_reply")
        self.assertTrue(
            reason.startswith("action_ok is False: widget 'Encounter Coordinate' not found in visible uicore layers"),
            reason,
        )
        idx_widget = reason.index("widget 'Encounter Coordinate' not found")
        idx_ctx = reason.index("context_menu=[]")
        self.assertLess(idx_widget, idx_ctx)

    def test_expect_context_menu_item_still_reported_when_action_ok_true(self):
        checks = {
            "expect_context_menu_item": "Warp to Location",
            "no_client_exception": True,
            "no_error_reply": True,
        }
        exec_res = {"action_ok": True, "flight_recorder": {}}
        post_state = {"context_menu": [], "ui": {"context_menu": []}}

        ok, failed_key, reason = playtester.evaluate_scenario_checks(checks, {}, post_state, exec_res)
        self.assertFalse(ok)
        self.assertEqual(failed_key, "expect_context_menu_item")
        self.assertIn("context_menu=[]", reason)

    def test_wait_until_timeout_and_negative_no_error_reply_false_preserved(self):
        # wait_until_timed_out takes precedence over both action_ok=False and downstream assertions
        ok_to, fk_to, msg_to = playtester.evaluate_scenario_checks(
            {"expect_session_field": "solarsystemid2==30001363", "no_error_reply": True},
            {},
            {"session": {"solarsystemid2": 30000142}},
            {
                "action_ok": False,
                "wait_until_timed_out": True,
                "action_error": "wait_until_timeout (120000ms, expect_session_field): timed out",
                "flight_recorder": {},
            },
        )
        self.assertFalse(ok_to)
        self.assertEqual(fk_to, "wait_until_timeout")
        self.assertIn("wait_until_timeout", msg_to)

        # Negative test with no_error_reply=False still evaluates post-action assertions
        ok_neg, fk_neg, msg_neg = playtester.evaluate_scenario_checks(
            {"expect_context_menu_item": "Warp to Location", "no_error_reply": False},
            {},
            {"context_menu": []},
            {"action_ok": False, "action_error": "expected reject", "flight_recorder": {}},
        )
        self.assertFalse(ok_neg)
        self.assertEqual(fk_neg, "expect_context_menu_item")
        self.assertIn("context_menu=[]", msg_neg)


class TestInClientPy27SyntaxCompatibility(unittest.TestCase):
    """Guard modified Stackless Python 2.7 in-client modules against Py3-only AST constructs."""

    def test_evomu_playtester_hook_is_py27_syntax_clean(self):
        path = HARNESS_DIR / "evomu_playtester_hook.py"
        src = path.read_text(encoding="utf-8")
        tree = ast.parse(src, filename=str(path))
        forbidden = []
        for node in ast.walk(tree):
            if isinstance(node, ast.JoinedStr):
                forbidden.append(f"f-string at line {node.lineno}")
            elif isinstance(node, ast.Nonlocal):
                forbidden.append(f"nonlocal at line {node.lineno}")
            elif isinstance(node, ast.AnnAssign):
                forbidden.append(f"type annotation at line {node.lineno}")
            elif isinstance(node, (ast.AsyncFunctionDef, ast.AsyncFor, ast.AsyncWith, ast.Await)):
                forbidden.append(f"async/await at line {node.lineno}")
            elif isinstance(node, ast.YieldFrom):
                forbidden.append(f"yield from at line {node.lineno}")
            elif isinstance(node, ast.FunctionDef):
                if node.returns is not None:
                    forbidden.append(f"return annotation at line {node.lineno}")
                for arg in list(node.args.args) + list(node.args.kwonlyargs):
                    if arg.annotation is not None:
                        forbidden.append(f"arg annotation at line {node.lineno}")
                if node.args.kwonlyargs:
                    forbidden.append(f"kwonly args at line {node.lineno}")
            elif hasattr(ast, "NamedExpr") and isinstance(node, ast.NamedExpr):
                forbidden.append(f"walrus operator at line {node.lineno}")
            elif isinstance(node, ast.Assign):
                for tgt in node.targets:
                    if any(isinstance(sub, ast.Starred) for sub in ast.walk(tgt)):
                        forbidden.append(f"starred unpack assignment at line {node.lineno}")
        self.assertEqual(forbidden, [], f"Py3-only syntax in {path.name}: {forbidden[:10]}")

        # Ensure Overview tab helpers never invoke raw str(...) (Py2.7 UnicodeEncodeError hazard)
        raw_str_calls = []
        for node in tree.body:
            if isinstance(node, ast.FunctionDef) and node.name in (
                "_normalize_overview_tab_tok",
                "_is_overview_tab_non_leaf_node",
                "_overview_tab_click_rejection",
                "_collect_overview_tab_widgets",
                "_select_overview_tab",
            ):
                for sub in ast.walk(node):
                    if (
                        isinstance(sub, ast.Call)
                        and isinstance(sub.func, ast.Name)
                        and sub.func.id == "str"
                    ):
                        raw_str_calls.append(f"{node.name}:{sub.lineno}")
        self.assertEqual(raw_str_calls, [], f"Raw str() calls in Overview tab helpers: {raw_str_calls}")


if __name__ == "__main__":
    unittest.main()
