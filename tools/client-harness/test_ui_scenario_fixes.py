#!/usr/bin/env python3
"""Unit tests for the 4 scripted live-client UI scenario harness fixes.

Covers:
  1. launch_login: defer_char_select readiness on V24 CharacterSelection layout
     (ready / slotsByCharID / characterSlotList / cc.characterSelectionData),
     _inspect_charsel_state, and select_character without double confirmation.
  2. undock_navigate: wait_until polling on align_planet_1 and sibling Destiny
     maneuvers + hook align_to mode/speed settle.
  3. agent_missions_lp_store: idempotent ListGroup expansion (expand_only +
     expand_children) for collapsed Agent Missions and nested mission groups.
  4. window_sweep: OpenPlexVault opening embedded inside InventoryPrimary,
     fail-closed verification, and close_modal_or_window cleanup.
  5. Strict Python 2.7 syntax compatibility guard for modified in-client modules.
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
        helpers = _load_inclient_module("evomu_inclient_helpers.py", "_test_helpers_ui_fixes")
        hook = _load_inclient_module(
            "evomu_playtester_hook.py",
            "_test_hook_ui_fixes",
            extra_modules={"evomu_inclient_helpers": helpers},
        )
        _CACHED_IN_CLIENT = (helpers, hook)
    return _CACHED_IN_CLIENT


class _FakeSmallCharacterSlot:
    def __init__(self, char_id, name, on_click=None, on_dbl_click=None):
        self.charID = char_id
        self.characterDetails = types.SimpleNamespace(
            charID=char_id,
            charDetails=types.SimpleNamespace(characterID=char_id, characterName=name),
        )
        self.characterNameLabel = types.SimpleNamespace(text=name, display=True)
        self.display = True
        self.destroyed = False
        self.children = []
        self._on_click = on_click
        self._on_dbl_click = on_dbl_click
        self.click_count = 0
        self.dbl_click_count = 0

    def OnClick(self, *_args):
        self.click_count += 1
        if self._on_click is not None:
            self._on_click(self)

    def OnDblClick(self, *_args):
        self.dbl_click_count += 1
        if self._on_dbl_click is not None:
            self._on_dbl_click(self)


class _SmallEmptySlot:
    def __init__(self, text="Create New Character"):
        self.charID = None
        self.display = True
        self.destroyed = False
        self.children = [types.SimpleNamespace(text=text, display=True, children=[])]


class _FakeScroll:
    def __init__(self, nodes=None):
        self._nodes = list(nodes or [])
        self.content = types.SimpleNamespace(
            name="__content",
            display=True,
            destroyed=False,
            children=[],
        )
        self.prepared = []

    def GetNodes(self):
        return list(self._nodes)

    def sync_panels(self):
        self.content.children = [n.panel for n in self._nodes if getattr(n, "panel", None) is not None]

    def PrepareSubContent(self, node):
        self.prepared.append(node.label)
        idx = self._nodes.index(node)
        parent_sub = int(getattr(node, "sublevel", 0) or 0)
        end = idx + 1
        while end < len(self._nodes) and int(getattr(self._nodes[end], "sublevel", 0) or 0) > parent_sub:
            end += 1
        if node.open:
            sub_nodes = node.GetSubContent(node) if callable(getattr(node, "GetSubContent", None)) else []
            self._nodes[idx + 1 : end] = list(sub_nodes)
        else:
            del self._nodes[idx + 1 : end]
        self.sync_panels()


class _FakeListGroupNode:
    def __init__(self, node_id, label, scroll, sublevel=0, open_state=False, get_sub_content=None):
        self.id = node_id
        self.label = label
        self.scroll = scroll
        self.sublevel = sublevel
        self.open = open_state
        self.GetSubContent = get_sub_content
        self.panel = None


class ListGroup:
    """Fake EVE ListGroup widget matching SE_ListGroupCore.OnClick / Toggle semantics."""

    def __init__(self, node, name=None):
        self.name = name or f"ListGroup_{node.label}"
        self.sr = types.SimpleNamespace(
            node=node,
            label=types.SimpleNamespace(text=node.label, display=True, parent=self),
        )
        node.panel = self
        self.display = True
        self.destroyed = False
        self.children = []
        self.toggle_calls = 0
        self.click_calls = 0

    def HasEventHandler(self, evt):
        return evt in ("OnClick", "OnMouseDown")

    def OnMouseDown(self, *_args):
        pass

    def OnClick(self, *_args):
        self.click_calls += 1
        self.Toggle()

    def Toggle(self, *_args):
        self.toggle_calls += 1
        self.sr.node.open = not self.sr.node.open
        self.sr.node.scroll.PrepareSubContent(self.sr.node)


class PlaceEntry:
    """Fake LocationsWindow bookmark/coordinate scroll entry."""

    def __init__(self, label, scroll, sublevel=2):
        self.name = f"PlaceEntry_{label}"
        self.sr = types.SimpleNamespace(
            node=types.SimpleNamespace(label=label, scroll=scroll, sublevel=sublevel, panel=self),
            label=types.SimpleNamespace(text=label, display=True, parent=self),
        )
        self.display = True
        self.destroyed = False
        self.children = []

    def HasEventHandler(self, evt):
        return evt in ("OnClick", "GetMenu")

    def GetMenu(self):
        return [("Warp to Location", lambda: None)]

    def OnClick(self, *_args):
        pass


class PlexVault:
    def __init__(self):
        self.name = "PlexVault"
        self.display = True
        self.destroyed = False
        self.children = []
        self.invController = types.SimpleNamespace(GetInvID=lambda: ("PlexVault", None))


class StationItems:
    def __init__(self):
        self.name = "StationItems"
        self.display = True
        self.destroyed = False
        self.children = []
        self.invController = types.SimpleNamespace(GetInvID=lambda: ("StationItems", 60003760))


class InventoryPrimary:
    def __init__(self, window_id="InventoryStation", curr_inv_id=None, inv_cont=None):
        self.windowID = window_id
        self.name = window_id
        self.caption = "Inventory"
        self.currInvID = curr_inv_id
        self.invCont = inv_cont
        self.display = True
        self.destroyed = False
        self.children = [inv_cont] if inv_cont is not None else []
        self.closed_count = 0

    def CloseByUser(self):
        self.closed_count += 1
        self.destroyed = True
        self.display = False

    def Close(self):
        self.CloseByUser()


class TestLaunchLoginDeferCharSelectFix(unittest.TestCase):
    def test_wait_for_session_defer_char_select_v24_character_selection_ready(self):
        helpers, _ = _load_helpers_and_hook()
        slot1 = _FakeSmallCharacterSlot(90000001, "Demo Pilot")
        slot2 = _FakeSmallCharacterSlot(90000002, "Aura Two")
        # Real V24 CharacterSelection has NO .slots and NO .characterSelectionData on cs_layer.
        cs_layer = types.SimpleNamespace(
            isopen=True,
            display=True,
            ready=True,
            slotsByCharID={90000001: slot1, 90000002: slot2},
            characterSlotList=[slot1, slot2],
            slotsByIdx={0: slot1, 1: slot2, 2: _SmallEmptySlot()},
            chars=[
                types.SimpleNamespace(characterID=90000001, characterName="Demo Pilot"),
                types.SimpleNamespace(characterID=90000002, characterName="Aura Two"),
            ],
        )
        cc_data = types.SimpleNamespace(
            details={
                90000001: slot1.characterDetails,
                90000002: slot2.characterDetails,
            }
        )
        select_calls = []
        svcs = {
            "viewState": types.SimpleNamespace(
                GetCurrentViewInfo=lambda: types.SimpleNamespace(name="charsel"),
                isOpeningView=None,
            ),
            "cc": types.SimpleNamespace(characterSelectionData=cc_data),
            "sessionMgr": types.SimpleNamespace(
                PerformSessionChange=lambda *a: select_calls.append(a)
            ),
        }
        fake_sm = types.SimpleNamespace(services=svcs, GetService=lambda n: svcs.get(n))
        fake_uc = types.SimpleNamespace(layer=types.SimpleNamespace(charsel=cs_layer))
        fake_sess = types.SimpleNamespace(userid=1, charid=None, stationid=None, solarsystemid=None)

        with mock.patch.dict(builtins.__dict__, {"uicore": fake_uc, "session": fake_sess}), \
             mock.patch.object(helpers, "_sleep_ms"):
            cid = helpers._wait_for_session(
                fake_sm, "demo", "demo-secret", 90000001, timeout_sec=2.0, defer_char_select=True
            )
        self.assertEqual(cid, 0)
        self.assertEqual(select_calls, [])

    def test_wait_for_session_defer_char_select_waits_while_opening_or_ready_false(self):
        helpers, _ = _load_helpers_and_hook()
        slot1 = _FakeSmallCharacterSlot(90000001, "Demo Pilot")
        # Sequence: login -> charsel(isOpeningView) -> charsel(ready=False, even with cc data) -> ready=True
        phase = {"n": 0}
        cs_layer = types.SimpleNamespace(
            isopen=True,
            display=True,
            ready=False,
            slotsByCharID={},
            characterSlotList=[],
        )
        vs = types.SimpleNamespace(isOpeningView=None)

        def _cur_view():
            if phase["n"] == 0:
                return types.SimpleNamespace(name="login")
            return types.SimpleNamespace(name="charsel")

        vs.GetCurrentViewInfo = _cur_view
        cc_svc = types.SimpleNamespace(
            characterSelectionData=types.SimpleNamespace(details={90000001: slot1.characterDetails})
        )
        svcs = {"viewState": vs, "cc": cc_svc}
        fake_sm = types.SimpleNamespace(services=svcs, GetService=lambda n: svcs.get(n))
        fake_uc = types.SimpleNamespace(layer=types.SimpleNamespace(charsel=cs_layer))
        fake_sess = types.SimpleNamespace(userid=1, charid=None, stationid=None, solarsystemid=None)

        sleeps = []

        def _fake_sleep(ms):
            sleeps.append(ms)
            if ms == 250:
                phase["n"] += 1
                if phase["n"] == 1:
                    vs.isOpeningView = "charsel"
                elif phase["n"] == 2:
                    vs.isOpeningView = None
                    cs_layer.ready = False
                elif phase["n"] >= 3:
                    vs.isOpeningView = None
                    cs_layer.slotsByCharID = {90000001: slot1}
                    cs_layer.ready = True

        with mock.patch.dict(builtins.__dict__, {"uicore": fake_uc, "session": fake_sess}), \
             mock.patch.object(helpers, "_sleep_ms", side_effect=_fake_sleep):
            cid = helpers._wait_for_session(
                fake_sm, "demo", "demo-secret", 90000001, timeout_sec=5.0, defer_char_select=True
            )
        self.assertEqual(cid, 0)
        self.assertEqual(phase["n"], 3, f"Should wait through login/isOpeningView/ready=False, sleeps={sleeps}")
        self.assertEqual(sleeps[-1], 200)

    def test_wait_for_session_defer_char_select_layer_combinations_and_timeout(self):
        helpers, _ = _load_helpers_and_hook()
        slot1 = _FakeSmallCharacterSlot(90000001, "Demo Pilot")
        vs = types.SimpleNamespace(
            GetCurrentViewInfo=lambda: types.SimpleNamespace(name="charsel"),
            isOpeningView=None,
        )
        fake_sess = types.SimpleNamespace(userid=1, charid=None, stationid=None, solarsystemid=None)

        # 1. cs_layer is None -> ready
        self.assertTrue(helpers._is_charsel_layer_ready(None, None))
        # 2. Only cc.characterSelectionData cached (no ready attr on layer) -> ready
        sm_cc = types.SimpleNamespace(
            services={"viewState": vs, "cc": types.SimpleNamespace(characterSelectionData=object())},
            GetService=lambda n: vs if n == "viewState" else None,
        )
        self.assertTrue(helpers._is_charsel_layer_ready(sm_cc, types.SimpleNamespace()))
        # 3. Only slotsByCharID -> ready
        self.assertTrue(helpers._is_charsel_layer_ready(None, types.SimpleNamespace(slotsByCharID={90000001: slot1})))
        # 4. Only loaded characterSlotList -> ready
        self.assertTrue(helpers._is_charsel_layer_ready(None, types.SimpleNamespace(characterSlotList=[slot1])))
        # 5. Only empty slots in characterSlotList -> NOT ready
        self.assertFalse(helpers._is_charsel_layer_ready(None, types.SimpleNamespace(characterSlotList=[_SmallEmptySlot()])))
        # 6. Only chars -> ready
        self.assertTrue(helpers._is_charsel_layer_ready(None, types.SimpleNamespace(chars=[types.SimpleNamespace(characterID=90000001)])))
        # 7. ready=True even with 0 characters -> ready
        self.assertTrue(helpers._is_charsel_layer_ready(None, types.SimpleNamespace(ready=True, slotsByCharID={})))
        # 8. ready=False overrides everything -> NOT ready
        self.assertFalse(helpers._is_charsel_layer_ready(sm_cc, types.SimpleNamespace(ready=False, slotsByCharID={90000001: slot1})))

        # 9. Timeout when userid is None or layer never becomes ready
        fake_sm = types.SimpleNamespace(services={"viewState": vs}, GetService=lambda n: vs if n == "viewState" else None)
        fake_uc = types.SimpleNamespace(layer=types.SimpleNamespace(charsel=types.SimpleNamespace(ready=False)))
        clock = {"t": 100.0}

        def _step_time():
            clock["t"] += 0.6
            return clock["t"]

        with mock.patch.dict(builtins.__dict__, {"uicore": fake_uc, "session": fake_sess}), \
             mock.patch.object(helpers, "_sleep_ms"), \
             mock.patch.object(helpers.time, "time", side_effect=_step_time):
            with self.assertRaises(RuntimeError):
                helpers._wait_for_session(
                    fake_sm, "demo", "demo-secret", 90000001, timeout_sec=1.0, defer_char_select=True
                )

        # 10. userid=None must NOT return early
        clock["t"] = 100.0
        sess_no_uid = types.SimpleNamespace(userid=None, charid=None, stationid=None, solarsystemid=None)
        fake_uc_ready = types.SimpleNamespace(layer=types.SimpleNamespace(charsel=types.SimpleNamespace(ready=True)))
        with mock.patch.dict(builtins.__dict__, {"uicore": fake_uc_ready, "session": sess_no_uid}), \
             mock.patch.object(helpers, "_sleep_ms"), \
             mock.patch.object(helpers.time, "time", side_effect=_step_time):
            with self.assertRaises(RuntimeError):
                helpers._wait_for_session(
                    fake_sm, "demo", "demo-secret", 90000001, timeout_sec=1.0, defer_char_select=True
                )

    def test_wait_for_session_defer_char_select_false_unchanged(self):
        helpers, _ = _load_helpers_and_hook()
        fake_sess = types.SimpleNamespace(
            userid=1, charid=None, stationid=None, structureid=None, solarsystemid=None, mutating=0, changing=None
        )
        cur_view = {"name": "charsel"}
        selected = []

        def _select_char(cid, *_rest):
            selected.append(cid)
            fake_sess.charid = cid
            fake_sess.stationid = 60003760
            cur_view["name"] = "hangar"

        svcs = {
            "viewState": types.SimpleNamespace(
                GetCurrentViewInfo=lambda: types.SimpleNamespace(name=cur_view["name"]),
                isOpeningView=None,
            ),
            "sessionMgr": types.SimpleNamespace(
                PerformSessionChange=lambda _tag, fn, cid, *rest: fn(cid, *rest)
            ),
            "shipTree": types.SimpleNamespace(),
        }
        remote_svcs = {
            "charUnboundMgr": types.SimpleNamespace(
                GetCharactersToSelect=lambda: [types.SimpleNamespace(characterID=90000001)],
                SelectCharacterID=_select_char,
            )
        }
        fake_sm = types.SimpleNamespace(
            services=svcs,
            GetService=lambda n: svcs.get(n),
            RemoteSvc=lambda n: remote_svcs[n],
        )
        fake_uc = types.SimpleNamespace(layer=types.SimpleNamespace(charsel=types.SimpleNamespace(ready=True)))
        with mock.patch.dict(builtins.__dict__, {"uicore": fake_uc, "session": fake_sess}), \
             mock.patch.object(helpers, "_sleep_ms"), \
             mock.patch.object(helpers, "_ensure_view"):
            cid = helpers._wait_for_session(
                fake_sm, "demo", "demo-secret", 90000001, timeout_sec=5.0, defer_char_select=False
            )
        self.assertEqual(cid, 90000001)
        self.assertEqual(selected, [90000001])

    def test_inspect_charsel_state_v24_layout_and_skips_empty_slots(self):
        _, hook = _load_hook = _load_helpers_and_hook()
        slot1 = _FakeSmallCharacterSlot(90000001, "Demo Pilot")
        slot2 = _FakeSmallCharacterSlot(90000002, "Aura Two")
        empty = _SmallEmptySlot("Create New Character")
        cs_layer = types.SimpleNamespace(
            isopen=True,
            display=True,
            ready=True,
            slotsByCharID={90000001: slot1, 90000002: slot2},
            characterSlotList=[slot1, slot2],
            slotsByIdx={0: slot1, 1: slot2, 2: empty},
            chars=[
                types.SimpleNamespace(characterID=90000001, characterName="Demo Pilot"),
                types.SimpleNamespace(characterID=90000002, characterName="Aura Two"),
            ],
        )
        cc_data = types.SimpleNamespace(
            details={
                90000001: slot1.characterDetails,
                90000002: slot2.characterDetails,
            }
        )
        fake_sm = types.SimpleNamespace(
            services={
                "viewState": types.SimpleNamespace(
                    GetCurrentViewInfo=lambda: types.SimpleNamespace(name="charsel")
                ),
                "cc": types.SimpleNamespace(characterSelectionData=cc_data),
            }
        )
        fake_uc = types.SimpleNamespace(layer=types.SimpleNamespace(charsel=cs_layer))
        with mock.patch.object(hook, "_get_uicore", return_value=fake_uc):
            cs = hook._inspect_charsel_state(fake_sm)
        self.assertTrue(cs["active"])
        self.assertEqual(cs["names"], ["Demo Pilot", "Aura Two"])
        self.assertEqual([c["character_id"] for c in cs["characters"]], [90000001, 90000002])
        self.assertNotIn("Create New Character", cs["names"])

    def test_select_character_v24_enter_game_without_double_trigger(self):
        _, hook = _load_helpers_and_hook()
        sess = types.SimpleNamespace(
            userid=1, charid=None, stationid=None, structureid=None, solarsystemid=None, solarsystemid2=None, mutating=0, changing=None
        )
        slot1 = _FakeSmallCharacterSlot(90000001, "Demo Pilot")
        slot2 = _FakeSmallCharacterSlot(90000002, "Aura Two")
        entered_slots = []
        confirm_calls = []

        def _enter_game(sl):
            entered_slots.append(sl.charID)
            cs_layer.ready = False
            sess.charid = sl.charID
            sess.stationid = 60003760

        cs_layer = types.SimpleNamespace(
            isopen=True,
            display=True,
            ready=True,
            slotsByCharID={90000001: slot1, 90000002: slot2},
            characterSlotList=[slot1, slot2],
            EnterGameWithCharacter=_enter_game,
            Confirm=lambda: confirm_calls.append("Confirm"),
        )
        fake_sm = types.SimpleNamespace(
            services={"viewState": types.SimpleNamespace(GetCurrentViewInfo=lambda: types.SimpleNamespace(name="charsel"))},
            GetService=lambda _n: None,
        )
        fake_uc = types.SimpleNamespace(cmd=None, registry=None, desktop=None, layer=types.SimpleNamespace(charsel=cs_layer))
        snap = {"open_windows": [], "modals": [], "ui": {}, "space": {}, "skills_state": {}, "wallet_state": {}, "active_view": "hangar"}

        with mock.patch.dict(sys.modules, {"uthread": None}), \
             mock.patch.dict(builtins.__dict__, {"session": sess, "sm": fake_sm}), \
             mock.patch.object(hook, "_install_flight_recorder_hooks"), \
             mock.patch.object(hook, "_install_warp_telemetry"), \
             mock.patch.object(hook, "_get_uicore", return_value=fake_uc), \
             mock.patch.object(hook, "_get_state_snapshot", return_value=snap), \
             mock.patch.object(hook, "_settle_after_action", return_value=0), \
             mock.patch.object(hook.H, "_sleep_ms", create=True), \
             mock.patch.object(hook.H, "_sync_quasar_gateway", create=True), \
             mock.patch.object(hook.H, "_ensure_view", create=True):
            res = hook._execute_action(
                fake_sm,
                {"type": "select_character", "target": "90000002", "character_id": 90000002, "wait_ms": 0, "reuse_pre_state": False},
            )
        self.assertTrue(res.get("ok"), res)
        self.assertEqual(res.get("selected_character_id"), 90000002)
        self.assertEqual(entered_slots, [90000002])
        self.assertEqual(confirm_calls, [])
        self.assertEqual(slot2.dbl_click_count, 0)

    def test_launch_login_scenario_validates_with_charsel_wait_until(self):
        loaded = playtester.load_scenario_file(usc.SCENARIOS_DIR / "launch_login.json")
        self.assertEqual(len(loaded["steps"]), 3)
        self.assertTrue(loaded["starting_state"].get("defer_char_select"))
        step1 = loaded["steps"][0]
        self.assertEqual(step1["id"], "wait_for_charsel")
        self.assertIn("wait_until", step1)
        self.assertTrue(step1["wait_until"]["checks"].get("charsel_listed_all_characters"))

    def test_charsel_listed_all_characters_deduplicates_primary_name(self):
        # Case A: _provision_extra_characters already includes primary ("Demo Pilot") alongside extra ("Aura Two")
        post_two = {"charsel_state": {"active": True, "names": ["Demo Pilot", "Aura Two"], "slot_count": 2}, "session": {}}
        ok_incl, chk_incl, msg_incl = playtester.evaluate_scenario_checks(
            {"charsel_listed_all_characters": True},
            {},
            post_two,
            {"action_ok": True, "flight_recorder": {}},
            context={"primary_character_name": "Demo Pilot", "expected_characters": ["Demo Pilot", "Aura Two"]},
        )
        self.assertTrue(ok_incl, f"{chk_incl}: {msg_incl}")

        # Case B: case-insensitive deduplication when expected_characters has lowercase primary
        ok_ci, chk_ci, msg_ci = playtester.evaluate_scenario_checks(
            {"charsel_listed_all_characters": True},
            {},
            post_two,
            {"action_ok": True, "flight_recorder": {}},
            context={"primary_character_name": "Demo Pilot", "expected_characters": ["demo pilot", "Aura Two"]},
        )
        self.assertTrue(ok_ci, f"{chk_ci}: {msg_ci}")

        # Case C: expected_characters has only extra -> still requires primary + extra (2)
        ok_extra_only, chk_extra, msg_extra = playtester.evaluate_scenario_checks(
            {"charsel_listed_all_characters": True},
            {},
            post_two,
            {"action_ok": True, "flight_recorder": {}},
            context={"primary_character_name": "Demo Pilot", "expected_characters": ["Aura Two"]},
        )
        self.assertTrue(ok_extra_only, f"{chk_extra}: {msg_extra}")

        # Case D: missing extra character must still fail
        post_missing_extra = {"charsel_state": {"active": True, "names": ["Demo Pilot"], "slot_count": 1}, "session": {}}
        ok_miss_e, chk_miss_e, _ = playtester.evaluate_scenario_checks(
            {"charsel_listed_all_characters": True},
            {},
            post_missing_extra,
            {"action_ok": True, "flight_recorder": {}},
            context={"primary_character_name": "Demo Pilot", "expected_characters": ["Demo Pilot", "Aura Two"]},
        )
        self.assertFalse(ok_miss_e)
        self.assertEqual(chk_miss_e, "charsel_listed_all_characters")

        # Case E: missing primary character must still fail
        post_missing_primary = {"charsel_state": {"active": True, "names": ["Aura Two"], "slot_count": 1}, "session": {}}
        ok_miss_p, chk_miss_p, _ = playtester.evaluate_scenario_checks(
            {"charsel_listed_all_characters": True},
            {},
            post_missing_primary,
            {"action_ok": True, "flight_recorder": {}},
            context={"primary_character_name": "Demo Pilot", "expected_characters": ["Aura Two"]},
        )
        self.assertFalse(ok_miss_p)
        self.assertEqual(chk_miss_p, "charsel_listed_all_characters")

        # Case F: duplicate listed entries cannot spoof distinct count when primary_name is empty
        post_dup = {"charsel_state": {"active": True, "names": ["Aura Two", "Aura Two"], "slot_count": 2}, "session": {}}
        ok_dup, chk_dup, _ = playtester.evaluate_scenario_checks(
            {"charsel_listed_all_characters": True},
            {},
            post_dup,
            {"action_ok": True, "flight_recorder": {}},
            context={"primary_character_name": "", "expected_characters": ["Aura Two"]},
        )
        self.assertFalse(ok_dup)
        self.assertEqual(chk_dup, "charsel_listed_all_characters")


class TestUndockNavigateDestinyWaitFix(unittest.TestCase):
    def test_undock_navigate_movement_steps_have_wait_until_for_destiny_latency(self):
        loaded = playtester.load_scenario_file(usc.SCENARIOS_DIR / "undock_navigate.json")
        self.assertEqual(len(loaded["steps"]), 18)
        by_id = {st["id"]: st for st in loaded["steps"]}

        align = by_id["align_planet_1"]
        self.assertIn("wait_until", align)
        self.assertGreaterEqual(align["wait_until"]["timeout_ms"], 10000)
        self.assertLessEqual(align["wait_until"]["poll_interval_ms"], 600)
        self.assertEqual(align["wait_until"]["checks"]["ship_mode"], [0, 1])
        self.assertEqual(align["wait_until"]["checks"]["state_checks"], [{"field": "ship_speed", "min": 0.1}])

        for step_id, expected_mode in (
            ("approach_station", 1),
            ("orbit_station", 4),
            ("keep_at_range_station", 1),
            ("stop_ship", 2),
        ):
            st = by_id[step_id]
            self.assertIn("wait_until", st, f"{step_id} must poll via wait_until")
            self.assertGreaterEqual(st["wait_until"]["timeout_ms"], 10000)
            self.assertEqual(st["wait_until"]["checks"]["ship_mode"], expected_mode)

    def test_align_planet_1_wait_until_recovers_after_delayed_destiny_tick(self):
        loaded = playtester.load_scenario_file(usc.SCENARIOS_DIR / "undock_navigate.json")
        align_step = next(st for st in loaded["steps"] if st["id"] == "align_planet_1")

        runner = object.__new__(playtester.ScenarioRunner)
        runner.rpc = mock.Mock()
        runner.client_proc = None
        runner._default_target_char_id = lambda: 90000001  # type: ignore[method-assign]

        pre_state = {"space": {"ego": {"mode": 2, "speed_mps": 0.0}}}
        # Simulate 1.5s initial sample still stale (mode=2, speed=0), poll 1 still stale,
        # poll 2 (~2.6s) sees Destiny held-future align update applied.
        poll_states = [
            {"action_ok": True, "post_state": {"space": {"ego": {"mode": 2, "speed_mps": 0.0}}}, "flight_recorder": {}},
            {"action_ok": True, "post_state": {"space": {"ego": {"mode": 1, "speed_mps": 18.5}}}, "flight_recorder": {}},
        ]
        runner.rpc.call.side_effect = poll_states
        init_res = {"action_ok": True, "flight_recorder": {"macho_calls": [{"service": "beyonce", "method": "CmdAlignTo", "status": "OK"}]}}

        merged_res, final_state = runner._execute_wait_until(
            align_step,
            pre_state,
            {},
            initial_res=init_res,
            initial_state={"space": {"ego": {"mode": 2, "speed_mps": 0.0}}},
        )
        self.assertTrue(merged_res.get("action_ok"))
        self.assertEqual(final_state["space"]["ego"]["mode"], 1)
        self.assertGreaterEqual(final_state["space"]["ego"]["speed_mps"], 0.1)
        self.assertEqual(runner.rpc.call.call_count, 2)

    def test_hook_align_to_polls_for_destiny_mode_transition(self):
        _, hook = _load_helpers_and_hook()
        sess = types.SimpleNamespace(
            userid=1, charid=90000001, shipid=100000001, solarsystemid=30000142, stationid=None, structureid=None, mutating=0, changing=None
        )
        align_calls = []
        ball = types.SimpleNamespace(mode=2, vx=0.0, vy=0.0, vz=0.0)
        ticks = {"n": 0}

        def _sleep_sim(_ms):
            ticks["n"] += 1
            if ticks["n"] >= 3:
                ball.mode = 1
                ball.vx = 25.0

        bp = types.SimpleNamespace(GetBall=lambda _sid: ball, slimItems={})
        mich = types.SimpleNamespace(GetBallpark=lambda: bp)
        beyonce = types.SimpleNamespace(CmdAlignTo=lambda tid: align_calls.append(tid))
        svcs = {"michelle": mich}
        fake_sm = types.SimpleNamespace(services=svcs, GetService=lambda n: svcs.get(n))
        fake_uc = types.SimpleNamespace(cmd=None, registry=None, desktop=None, layer=None)
        snap = {"open_windows": [], "modals": [], "ui": {}, "space": {"ego": {"mode": 1, "speed_mps": 25.0}}, "skills_state": {}, "wallet_state": {}}

        with mock.patch.dict(sys.modules, {"uthread": None}), \
             mock.patch.dict(builtins.__dict__, {"session": sess, "sm": fake_sm}), \
             mock.patch.object(hook, "_install_flight_recorder_hooks"), \
             mock.patch.object(hook, "_install_warp_telemetry"), \
             mock.patch.object(hook, "_get_uicore", return_value=fake_uc), \
             mock.patch.object(hook, "_get_state_snapshot", return_value=snap), \
             mock.patch.object(hook, "_settle_after_action", return_value=0), \
             mock.patch.object(hook, "_wait_active_warp_before_command"), \
             mock.patch.object(hook.H, "_get_beyonce", return_value=beyonce, create=True), \
             mock.patch.object(hook.H, "_sleep_sim_ms", side_effect=_sleep_sim, create=True), \
             mock.patch.object(hook.H, "_sleep_ms", create=True):
            res = hook._execute_action(
                fake_sm,
                {"type": "align_to", "target": "40009077", "item_id": 40009077, "wait_ms": 0, "reuse_pre_state": False},
            )
        self.assertTrue(res.get("ok"), res)
        self.assertEqual(align_calls, [40009077])
        self.assertEqual(ball.mode, 1)
        self.assertEqual(ticks["n"], 3)

    def test_hook_align_to_exits_early_on_mode_0_dst_ball_goto(self):
        _, hook = _load_helpers_and_hook()
        sess = types.SimpleNamespace(
            userid=1, charid=90000001, shipid=100000001, solarsystemid=30000142, stationid=None, structureid=None, mutating=0, changing=None
        )
        align_calls = []
        ball = types.SimpleNamespace(mode=2, vx=0.0, vy=0.0, vz=0.0)
        ticks = {"n": 0}

        def _sleep_sim(_ms):
            ticks["n"] += 1
            if ticks["n"] == 2:
                # Real CmdAlignTo transitions ego ball to DST_BALL_GOTO (mode 0, falsy int)
                ball.mode = 0
                ball.vx = 30.0

        bp = types.SimpleNamespace(GetBall=lambda _sid: ball, slimItems={})
        mich = types.SimpleNamespace(GetBallpark=lambda: bp)
        beyonce = types.SimpleNamespace(CmdAlignTo=lambda tid: align_calls.append(tid))
        svcs = {"michelle": mich}
        fake_sm = types.SimpleNamespace(services=svcs, GetService=lambda n: svcs.get(n))
        fake_uc = types.SimpleNamespace(cmd=None, registry=None, desktop=None, layer=None)
        snap = {"open_windows": [], "modals": [], "ui": {}, "space": {"ego": {"mode": 0, "speed_mps": 30.0}}, "skills_state": {}, "wallet_state": {}}

        with mock.patch.dict(sys.modules, {"uthread": None}), \
             mock.patch.dict(builtins.__dict__, {"session": sess, "sm": fake_sm}), \
             mock.patch.object(hook, "_install_flight_recorder_hooks"), \
             mock.patch.object(hook, "_install_warp_telemetry"), \
             mock.patch.object(hook, "_get_uicore", return_value=fake_uc), \
             mock.patch.object(hook, "_get_state_snapshot", return_value=snap), \
             mock.patch.object(hook, "_settle_after_action", return_value=0), \
             mock.patch.object(hook, "_wait_active_warp_before_command"), \
             mock.patch.object(hook.H, "_get_beyonce", return_value=beyonce, create=True), \
             mock.patch.object(hook.H, "_sleep_sim_ms", side_effect=_sleep_sim, create=True), \
             mock.patch.object(hook.H, "_sleep_ms", create=True):
            res = hook._execute_action(
                fake_sm,
                {"type": "align_to", "target": "40009077", "item_id": 40009077, "wait_ms": 0, "reuse_pre_state": False},
            )
        self.assertTrue(res.get("ok"), res)
        self.assertEqual(align_calls, [40009077])
        self.assertEqual(ball.mode, 0)
        # Must exit immediately on tick 2 (mode == 0), NOT spin until the 2.2s deadline!
        self.assertEqual(ticks["n"], 2)


class TestAgentMissionsLocationsListGroupFix(unittest.TestCase):
    def _build_locations_scroll_fixture(self, outer_open=False, inner_open=False):
        scroll = _FakeScroll()
        coord_entry = PlaceEntry("Encounter Coordinate<t>Coordinate", scroll, sublevel=2)

        def _get_mission_sub(_node):
            return [coord_entry.sr.node]

        mission_node = _FakeListGroupNode(
            ("mission_1", "Reconnaissance Patrol"),
            "Reconnaissance Patrol",
            scroll,
            sublevel=1,
            open_state=inner_open,
            get_sub_content=_get_mission_sub,
        )
        mission_lg = ListGroup(mission_node)

        def _get_agent_missions_sub(_node):
            items = [mission_node]
            if mission_node.open:
                items.append(coord_entry.sr.node)
            return items

        personal_node = _FakeListGroupNode(
            ("folders", "personal"),
            "Personal Locations",
            scroll,
            sublevel=0,
            open_state=False,
            get_sub_content=lambda _n: [],
        )
        personal_lg = ListGroup(personal_node)

        agent_node = _FakeListGroupNode(
            ("missiongroups", "agentmissions"),
            "Agent Missions",
            scroll,
            sublevel=0,
            open_state=outer_open,
            get_sub_content=_get_agent_missions_sub,
        )
        agent_lg = ListGroup(agent_node)

        initial_nodes = [personal_node, agent_node]
        if outer_open:
            initial_nodes.append(mission_node)
            if inner_open:
                initial_nodes.append(coord_entry.sr.node)
        scroll._nodes = initial_nodes
        scroll.sync_panels()

        loc_wnd = types.SimpleNamespace(
            windowID="locations",
            name="locations",
            caption="Locations",
            display=True,
            destroyed=False,
            children=[scroll.content],
        )
        main_layer = types.SimpleNamespace(name="l_main", display=True, destroyed=False, children=[loc_wnd])
        uicore = types.SimpleNamespace(
            cmd=None,
            uilib=None,
            desktop=types.SimpleNamespace(width=1280, height=800),
            registry=types.SimpleNamespace(GetWindows=lambda: [loc_wnd], GetModalWindow=lambda: None),
            layer=types.SimpleNamespace(main=main_layer),
        )
        return uicore, scroll, personal_lg, agent_lg, mission_lg, coord_entry

    def test_expand_only_expands_collapsed_agent_missions_and_nested_mission_group(self):
        _, hook = _load_helpers_and_hook()
        uicore, scroll, personal_lg, agent_lg, mission_lg, coord_entry = self._build_locations_scroll_fixture(
            outer_open=False, inner_open=False
        )
        fake_sm = types.SimpleNamespace(services={})
        snap = {"open_windows": [{"window_id": "locations"}], "modals": [], "ui": {}, "space": {}, "skills_state": {}, "wallet_state": {}}

        with mock.patch.dict(sys.modules, {"uthread": None}), \
             mock.patch.object(hook, "_install_flight_recorder_hooks"), \
             mock.patch.object(hook, "_install_warp_telemetry"), \
             mock.patch.object(hook, "_get_uicore", return_value=uicore), \
             mock.patch.object(hook, "_get_state_snapshot", return_value=snap), \
             mock.patch.object(hook, "_settle_after_action", return_value=0), \
             mock.patch.object(hook.H, "_sleep_ms", create=True):
            # Before expansion, Encounter Coordinate is NOT visible in the scroll!
            self.assertIsNone(hook._find_widget("Encounter Coordinate", uicore.layer))

            res = hook._execute_action(
                fake_sm,
                {
                    "type": "click_widget",
                    "target": "Agent Missions",
                    "expand_only": True,
                    "expand_children": True,
                    "wait_ms": 0,
                    "reuse_pre_state": False,
                },
            )
            self.assertTrue(res.get("ok"), res)
            self.assertFalse(res.get("already_expanded"))
            self.assertEqual(res.get("expanded_groups"), ["Agent Missions", "Reconnaissance Patrol"])
            self.assertTrue(agent_lg.sr.node.open)
            self.assertTrue(mission_lg.sr.node.open)
            self.assertEqual(agent_lg.toggle_calls, 1)
            self.assertEqual(mission_lg.toggle_calls, 1)
            # Sibling folder must stay untouched
            self.assertFalse(personal_lg.sr.node.open)
            self.assertEqual(personal_lg.toggle_calls, 0)
            # Encounter Coordinate is now discoverable for right-click
            found_coord = hook._find_widget("Encounter Coordinate", uicore.layer)
            self.assertIs(found_coord, coord_entry)

    def test_expand_only_is_idempotent_when_already_expanded_or_partially_expanded(self):
        _, hook = _load_helpers_and_hook()
        fake_sm = types.SimpleNamespace(services={})
        snap = {"open_windows": [{"window_id": "locations"}], "modals": [], "ui": {}, "space": {}, "skills_state": {}, "wallet_state": {}}

        # Case 1: Both outer and inner already open -> must NOT collapse either!
        uicore, _, _, agent_lg, mission_lg, coord_entry = self._build_locations_scroll_fixture(
            outer_open=True, inner_open=True
        )
        with mock.patch.dict(sys.modules, {"uthread": None}), \
             mock.patch.object(hook, "_install_flight_recorder_hooks"), \
             mock.patch.object(hook, "_install_warp_telemetry"), \
             mock.patch.object(hook, "_get_uicore", return_value=uicore), \
             mock.patch.object(hook, "_get_state_snapshot", return_value=snap), \
             mock.patch.object(hook, "_settle_after_action", return_value=0), \
             mock.patch.object(hook.H, "_sleep_ms", create=True):
            res = hook._execute_action(
                fake_sm,
                {"type": "click_widget", "target": "Agent Missions", "expand_only": True, "expand_children": True, "wait_ms": 0, "reuse_pre_state": False},
            )
            self.assertTrue(res.get("ok"), res)
            self.assertTrue(res.get("already_expanded"))
            self.assertEqual(res.get("expanded_groups"), [])
            self.assertEqual(agent_lg.toggle_calls, 0)
            self.assertEqual(mission_lg.toggle_calls, 0)
            self.assertTrue(agent_lg.sr.node.open)
            self.assertTrue(mission_lg.sr.node.open)
            self.assertIs(hook._find_widget("Encounter Coordinate", uicore.layer), coord_entry)

        # Case 2: Outer open, inner collapsed -> leaves outer alone, expands inner only!
        uicore2, _, _, agent_lg2, mission_lg2, coord_entry2 = self._build_locations_scroll_fixture(
            outer_open=True, inner_open=False
        )
        with mock.patch.dict(sys.modules, {"uthread": None}), \
             mock.patch.object(hook, "_install_flight_recorder_hooks"), \
             mock.patch.object(hook, "_install_warp_telemetry"), \
             mock.patch.object(hook, "_get_uicore", return_value=uicore2), \
             mock.patch.object(hook, "_get_state_snapshot", return_value=snap), \
             mock.patch.object(hook, "_settle_after_action", return_value=0), \
             mock.patch.object(hook.H, "_sleep_ms", create=True):
            res2 = hook._execute_action(
                fake_sm,
                {"type": "click_widget", "target": "Agent Missions", "expand_only": True, "expand_children": True, "wait_ms": 0, "reuse_pre_state": False},
            )
            self.assertTrue(res2.get("ok"), res2)
            self.assertTrue(res2.get("already_expanded"))
            self.assertEqual(res2.get("expanded_groups"), ["Reconnaissance Patrol"])
            self.assertEqual(agent_lg2.toggle_calls, 0)
            self.assertEqual(mission_lg2.toggle_calls, 1)
            self.assertIs(hook._find_widget("Encounter Coordinate", uicore2.layer), coord_entry2)

    def test_expand_only_fails_closed_on_non_list_group(self):
        _, hook = _load_helpers_and_hook()
        plain_btn = types.SimpleNamespace(
            name="PlainButton",
            text="Agent Missions",
            display=True,
            destroyed=False,
            children=[],
            OnClick=lambda: None,
        )
        main_layer = types.SimpleNamespace(name="l_main", display=True, destroyed=False, children=[plain_btn])
        uicore = types.SimpleNamespace(
            cmd=None,
            uilib=None,
            registry=types.SimpleNamespace(GetWindows=lambda: [], GetModalWindow=lambda: None),
            layer=types.SimpleNamespace(main=main_layer),
        )
        fake_sm = types.SimpleNamespace(services={})
        snap = {"open_windows": [], "modals": [], "ui": {}, "space": {}, "skills_state": {}, "wallet_state": {}}
        with mock.patch.dict(sys.modules, {"uthread": None}), \
             mock.patch.object(hook, "_install_flight_recorder_hooks"), \
             mock.patch.object(hook, "_install_warp_telemetry"), \
             mock.patch.object(hook, "_get_uicore", return_value=uicore), \
             mock.patch.object(hook, "_get_state_snapshot", return_value=snap), \
             mock.patch.object(hook, "_settle_after_action", return_value=0), \
             mock.patch.object(hook.H, "_sleep_ms", create=True):
            res = hook._execute_action(
                fake_sm,
                {"type": "click_widget", "target": "Agent Missions", "expand_only": True, "wait_ms": 0, "reuse_pre_state": False},
            )
        self.assertFalse(res.get("ok"))
        self.assertIn("not an expandable ListGroup", str(res.get("error", "")))

    def test_expand_only_fails_closed_on_stuck_or_disabled_target_group(self):
        _, hook = _load_helpers_and_hook()
        fake_sm = types.SimpleNamespace(services={})
        snap = {"open_windows": [{"window_id": "locations"}], "modals": [], "ui": {}, "space": {}, "skills_state": {}, "wallet_state": {}}

        # Case A: Disabled target ListGroup -> fails closed without calling Toggle
        uicore_dis, _, _, agent_dis, _, _ = self._build_locations_scroll_fixture(outer_open=False, inner_open=False)
        agent_dis.enabled = False
        with mock.patch.dict(sys.modules, {"uthread": None}), \
             mock.patch.object(hook, "_install_flight_recorder_hooks"), \
             mock.patch.object(hook, "_install_warp_telemetry"), \
             mock.patch.object(hook, "_get_uicore", return_value=uicore_dis), \
             mock.patch.object(hook, "_get_state_snapshot", return_value=snap), \
             mock.patch.object(hook, "_settle_after_action", return_value=0), \
             mock.patch.object(hook.H, "_sleep_ms", create=True):
            res_dis = hook._execute_action(
                fake_sm,
                {"type": "click_widget", "target": "Agent Missions", "expand_only": True, "wait_ms": 0, "reuse_pre_state": False},
            )
        self.assertFalse(res_dis.get("ok"), res_dis)
        self.assertIn("disabled_widget", str(res_dis.get("error", "")))
        self.assertEqual(agent_dis.toggle_calls, 0)

        # Case B: Stuck target ListGroup (OnClick/Toggle never flips sr.node.open to True) -> fails closed
        uicore_stuck, _, _, agent_stuck, _, _ = self._build_locations_scroll_fixture(outer_open=False, inner_open=False)
        stuck_clicks = {"n": 0}

        def _stuck_noop(*_a):
            stuck_clicks["n"] += 1

        agent_stuck.OnClick = _stuck_noop
        agent_stuck.Toggle = _stuck_noop
        with mock.patch.dict(sys.modules, {"uthread": None}), \
             mock.patch.object(hook, "_install_flight_recorder_hooks"), \
             mock.patch.object(hook, "_install_warp_telemetry"), \
             mock.patch.object(hook, "_get_uicore", return_value=uicore_stuck), \
             mock.patch.object(hook, "_get_state_snapshot", return_value=snap), \
             mock.patch.object(hook, "_settle_after_action", return_value=0), \
             mock.patch.object(hook.H, "_sleep_ms", create=True):
            res_stuck = hook._execute_action(
                fake_sm,
                {"type": "click_widget", "target": "Agent Missions", "expand_only": True, "wait_ms": 0, "reuse_pre_state": False},
            )
        self.assertFalse(res_stuck.get("ok"), res_stuck)
        self.assertIn("remained collapsed", str(res_stuck.get("error", "")))
        self.assertEqual(res_stuck.get("expanded_groups"), [])
        self.assertGreaterEqual(stuck_clicks["n"], 1)

        # Case C: Non-clickable ListGroup returning "noop" with no Toggle -> fails closed
        noop_node = _FakeListGroupNode(("g", "noop"), "Agent Missions", _FakeScroll(), sublevel=0, open_state=False)
        noop_lg = type("ListGroup", (), {
            "name": "ListGroup_Noop",
            "sr": types.SimpleNamespace(node=noop_node, label=types.SimpleNamespace(text="Agent Missions", display=True)),
            "display": True,
            "destroyed": False,
            "children": [],
        })()
        noop_lg.sr.label.parent = noop_lg
        with mock.patch.object(hook, "_get_uicore", return_value=types.SimpleNamespace(registry=None, layer=None, uilib=None)), \
             mock.patch.object(hook.H, "_sleep_ms", create=True):
            res_noop = hook._expand_list_group_widget(noop_lg, noop_node, expand_children=False)
        self.assertFalse(res_noop.get("ok"), res_noop)
        self.assertIn("noop", str(res_noop.get("error", "")))

    def test_expand_children_tracks_stuck_child_once_and_expands_sibling(self):
        _, hook = _load_helpers_and_hook()
        scroll = _FakeScroll()
        coord_entry = PlaceEntry("Encounter Coordinate<t>Coordinate", scroll, sublevel=2)

        stuck_node = _FakeListGroupNode(
            ("mission_stuck", "Stuck Mission"),
            "Stuck Mission",
            scroll,
            sublevel=1,
            open_state=False,
            get_sub_content=lambda _n: [],
        )
        stuck_lg = ListGroup(stuck_node)
        stuck_attempts = {"click": 0, "toggle": 0}

        def _stuck_click(*_a):
            stuck_attempts["click"] += 1

        def _stuck_toggle(*_a):
            stuck_attempts["toggle"] += 1

        stuck_lg.OnClick = _stuck_click
        stuck_lg.Toggle = _stuck_toggle

        good_node = _FakeListGroupNode(
            ("mission_good", "Expandable Mission"),
            "Expandable Mission",
            scroll,
            sublevel=1,
            open_state=False,
            get_sub_content=lambda _n: [coord_entry.sr.node],
        )
        good_lg = ListGroup(good_node)

        agent_node = _FakeListGroupNode(
            ("missiongroups", "agentmissions"),
            "Agent Missions",
            scroll,
            sublevel=0,
            open_state=False,
            get_sub_content=lambda _n: [stuck_node, good_node],
        )
        agent_lg = ListGroup(agent_node)
        scroll._nodes = [agent_node]
        scroll.sync_panels()

        loc_wnd = types.SimpleNamespace(
            windowID="locations", name="locations", caption="Locations", display=True, destroyed=False, children=[scroll.content]
        )
        uicore = types.SimpleNamespace(
            cmd=None,
            uilib=None,
            desktop=types.SimpleNamespace(width=1280, height=800),
            registry=types.SimpleNamespace(GetWindows=lambda: [loc_wnd], GetModalWindow=lambda: None),
            layer=types.SimpleNamespace(main=types.SimpleNamespace(name="l_main", display=True, destroyed=False, children=[loc_wnd])),
        )
        fake_sm = types.SimpleNamespace(services={})
        snap = {"open_windows": [{"window_id": "locations"}], "modals": [], "ui": {}, "space": {}, "skills_state": {}, "wallet_state": {}}

        with mock.patch.dict(sys.modules, {"uthread": None}), \
             mock.patch.object(hook, "_install_flight_recorder_hooks"), \
             mock.patch.object(hook, "_install_warp_telemetry"), \
             mock.patch.object(hook, "_get_uicore", return_value=uicore), \
             mock.patch.object(hook, "_get_state_snapshot", return_value=snap), \
             mock.patch.object(hook, "_settle_after_action", return_value=0), \
             mock.patch.object(hook.H, "_sleep_ms", create=True):
            res = hook._execute_action(
                fake_sm,
                {"type": "click_widget", "target": "Agent Missions", "expand_only": True, "expand_children": True, "wait_ms": 0, "reuse_pre_state": False},
            )
            self.assertTrue(res.get("ok"), res)
            # Stuck child attempted only once (never re-clicked 8x), never falsely in expanded_groups,
            # recorded in failed_children, and sibling child IS expanded!
            self.assertEqual(stuck_attempts["click"], 1)
            self.assertNotIn("Stuck Mission", res.get("expanded_groups", []))
            self.assertEqual(res.get("failed_children"), ["Stuck Mission"])
            self.assertEqual(res.get("expanded_groups"), ["Agent Missions", "Expandable Mission"])
            self.assertTrue(good_node.open)
            self.assertIs(hook._find_widget("Encounter Coordinate", uicore.layer), coord_entry)

        # When ALL children are stuck (zero children open), expand_only fails closed!
        scroll2 = _FakeScroll()
        only_stuck_node = _FakeListGroupNode(
            ("mission_only_stuck", "Only Stuck Mission"),
            "Only Stuck Mission",
            scroll2,
            sublevel=1,
            open_state=False,
            get_sub_content=lambda _n: [],
        )
        only_stuck_lg = ListGroup(only_stuck_node)
        only_stuck_clicks = {"n": 0}
        only_stuck_lg.OnClick = lambda *_a: only_stuck_clicks.__setitem__("n", only_stuck_clicks["n"] + 1)
        only_stuck_lg.Toggle = lambda *_a: None
        agent2_node = _FakeListGroupNode(
            ("missiongroups", "agentmissions"),
            "Agent Missions",
            scroll2,
            sublevel=0,
            open_state=False,
            get_sub_content=lambda _n: [only_stuck_node],
        )
        agent2_lg = ListGroup(agent2_node)
        scroll2._nodes = [agent2_node]
        scroll2.sync_panels()
        with mock.patch.object(hook, "_get_uicore", return_value=types.SimpleNamespace(registry=None, layer=None, uilib=None)), \
             mock.patch.object(hook.H, "_sleep_ms", create=True):
            res_all_stuck = hook._expand_list_group_widget(agent2_lg, agent2_node, expand_children=True)
        self.assertFalse(res_all_stuck.get("ok"), res_all_stuck)
        self.assertEqual(only_stuck_clicks["n"], 1)
        self.assertEqual(res_all_stuck.get("failed_children"), ["Only Stuck Mission"])
        self.assertEqual(res_all_stuck.get("expanded_groups"), ["Agent Missions"])

    def test_agent_missions_scenario_validates_and_expands_locations(self):
        loaded = playtester.load_scenario_file(usc.SCENARIOS_DIR / "agent_missions_lp_store.json")
        self.assertEqual(len(loaded["steps"]), 61)
        ids = [st["id"] for st in loaded["steps"]]
        idx_open = ids.index("open_locations_in_space")
        self.assertEqual(ids[idx_open + 1], "expand_agent_missions_locations")
        self.assertEqual(ids[idx_open + 2], "right_click_encounter_coordinate")
        self.assertIn("wait_until", loaded["steps"][idx_open])
        exp_act = loaded["steps"][idx_open + 1]["action"]
        self.assertEqual(exp_act["type"], "click_widget")
        self.assertEqual(exp_act["target"], "Agent Missions")
        self.assertTrue(exp_act.get("expand_only"))
        self.assertTrue(exp_act.get("expand_children"))
        rc_step = loaded["steps"][idx_open + 2]
        self.assertEqual(rc_step["checks"].get("expect_context_menu_item"), "Warp to Location")


class TestWindowSweepPlexVaultFix(unittest.TestCase):
    def test_open_and_close_plexvault_embedded_in_inventory_primary(self):
        _, hook = _load_helpers_and_hook()
        windows = []

        def _open_plex_vault():
            pv = PlexVault()
            inv = InventoryPrimary(window_id="InventoryStation", curr_inv_id=("PlexVault", None), inv_cont=pv)
            windows.append(inv)

        cmd_svc = types.SimpleNamespace(OpenPlexVault=_open_plex_vault)
        uicore = types.SimpleNamespace(
            cmd=cmd_svc,
            registry=types.SimpleNamespace(
                GetWindows=lambda: [w for w in windows if not w.destroyed],
                GetModalWindow=lambda: None,
            ),
            layer=types.SimpleNamespace(main=types.SimpleNamespace(children=[])),
        )
        fake_sm = types.SimpleNamespace(services={})
        snap = {"open_windows": [], "modals": [], "ui": {}, "space": {}, "skills_state": {}, "wallet_state": {}}

        with mock.patch.dict(sys.modules, {"uthread": None}), \
             mock.patch.object(hook, "_install_flight_recorder_hooks"), \
             mock.patch.object(hook, "_install_warp_telemetry"), \
             mock.patch.object(hook, "_get_uicore", return_value=uicore), \
             mock.patch.object(hook, "_get_state_snapshot", return_value=snap), \
             mock.patch.object(hook, "_settle_after_action", return_value=0), \
             mock.patch.object(hook.H, "_sleep_ms", create=True):
            # 1) Open with click_top_tabs=False + require_window_open=True
            res_open = hook._execute_action(
                fake_sm,
                {"type": "open_window", "target": "plexvault", "click_top_tabs": False, "require_window_open": True, "wait_ms": 0, "reuse_pre_state": False},
            )
            self.assertTrue(res_open.get("ok"), res_open)
            self.assertIn("inventory_embedded", str(res_open.get("opened_via", "")))

            # 2) Even click_top_tabs=True succeeds against embedded InventoryPrimary (0 TabGroups -> ok)
            tab_res = hook._click_top_tabs_in_window("plexvault", require_match=True)
            self.assertTrue(tab_res.get("ok"), tab_res)
            self.assertEqual(tab_res.get("window"), "InventoryStation")

            # 3) close_modal_or_window("plexvault") closes InventoryStation cleanly
            res_close = hook._execute_action(
                fake_sm,
                {"type": "close_modal_or_window", "target": "plexvault", "wait_ms": 0, "reuse_pre_state": False},
            )
            self.assertTrue(res_close.get("ok"), res_close)
            self.assertIn("InventoryStation", res_close.get("closed", []))
            self.assertEqual([w for w in windows if not w.destroyed], [])

    def test_open_plexvault_in_place_switch_toggle_retry_and_fail_closed(self):
        _, hook = _load_helpers_and_hook()
        fake_sm = types.SimpleNamespace(services={})

        # Case A: InventoryPrimary already open on StationItems, OpenPlexVault switches in-place -> ok
        inv_a = InventoryPrimary(window_id="InventoryStation", curr_inv_id=("StationItems", 60003760), inv_cont=StationItems())
        wins_a = [inv_a]

        def _switch_to_plex():
            inv_a.currInvID = ("PlexVault", None)
            inv_a.invCont = PlexVault()
            inv_a.children = [inv_a.invCont]

        uc_a = types.SimpleNamespace(
            cmd=types.SimpleNamespace(OpenPlexVault=_switch_to_plex),
            registry=types.SimpleNamespace(GetWindows=lambda: [w for w in wins_a if not w.destroyed]),
            layer=None,
        )
        with mock.patch.object(hook, "_get_uicore", return_value=uc_a), \
             mock.patch.object(hook.H, "_sleep_ms", create=True):
            res_a = hook._open_client_window(fake_sm, "plexvault", require_open=True)
        self.assertTrue(res_a.get("ok"), res_a)
        self.assertIn("inventory_embedded", res_a.get("opened_via", ""))

        # Case B: InventoryPrimary already open on PlexVault, toggle=True closes then retry re-opens -> ok
        inv_b1 = InventoryPrimary(window_id="InventoryStation", curr_inv_id=("PlexVault", None), inv_cont=PlexVault())
        wins_b = [inv_b1]
        toggle_calls = {"n": 0}

        def _toggle_plex():
            toggle_calls["n"] += 1
            if toggle_calls["n"] == 1:
                inv_b1.CloseByUser()
            else:
                wins_b.append(InventoryPrimary(window_id="InventoryStation", curr_inv_id=("PlexVault", None), inv_cont=PlexVault()))

        uc_b = types.SimpleNamespace(
            cmd=types.SimpleNamespace(OpenPlexVault=_toggle_plex),
            registry=types.SimpleNamespace(GetWindows=lambda: [w for w in wins_b if not w.destroyed]),
            layer=None,
        )
        with mock.patch.object(hook, "_get_uicore", return_value=uc_b), \
             mock.patch.object(hook.H, "_sleep_ms", create=True):
            res_b = hook._open_client_window(fake_sm, "plexvault", require_open=True)
        self.assertTrue(res_b.get("ok"), res_b)
        self.assertEqual(toggle_calls["n"], 2)
        self.assertIn("retried after toggle-close", res_b.get("opened_via", ""))

        # Case C: Fail closed when Inventory is already open on StationItems and OpenPlexVault is a broken no-op!
        inv_c = InventoryPrimary(window_id="InventoryStation", curr_inv_id=("StationItems", 60003760), inv_cont=StationItems())
        uc_c = types.SimpleNamespace(
            cmd=types.SimpleNamespace(OpenPlexVault=lambda: None),
            registry=types.SimpleNamespace(GetWindows=lambda: [inv_c]),
            layer=None,
        )
        with mock.patch.object(hook, "_get_uicore", return_value=uc_c), \
             mock.patch.object(hook.H, "_sleep_ms", create=True):
            res_c = hook._open_client_window(fake_sm, "plexvault", require_open=True)
        self.assertFalse(res_c.get("ok"), res_c)
        self.assertIn("PLEX Vault", str(res_c.get("error", "")))

        # Case D: Fail closed when nothing opens at all!
        uc_d = types.SimpleNamespace(
            cmd=types.SimpleNamespace(OpenPlexVault=lambda: None),
            registry=types.SimpleNamespace(GetWindows=lambda: []),
            layer=None,
        )
        with mock.patch.object(hook, "_get_uicore", return_value=uc_d), \
             mock.patch.object(hook.H, "_sleep_ms", create=True):
            res_d = hook._open_client_window(fake_sm, "plexvault", require_open=True)
        self.assertFalse(res_d.get("ok"), res_d)

    def test_find_plex_vault_surface_fails_closed_on_sidebar_tokens_and_bare_inventory(self):
        _, hook = _load_helpers_and_hook()
        fake_sm = types.SimpleNamespace(services={})

        # Case A: Inventory open on StationItems with sidebar TreeViewEntry "PlexVault" and cargo "PlexItem"
        sidebar_plex = types.SimpleNamespace(name="PlexVault", display=True, destroyed=False, children=[])
        cargo_plex_item = types.SimpleNamespace(name="PlexItem", display=True, destroyed=False, children=[])
        st_items = StationItems()
        st_items.children = [cargo_plex_item]
        inv_sidebar = InventoryPrimary(
            window_id="InventoryStation",
            curr_inv_id=("StationItems", 60003760),
            inv_cont=st_items,
        )
        inv_sidebar.children = [sidebar_plex, st_items]
        uc_sidebar = types.SimpleNamespace(
            cmd=types.SimpleNamespace(OpenPlexVault=lambda: None),
            registry=types.SimpleNamespace(GetWindows=lambda: [inv_sidebar]),
            layer=None,
        )
        self.assertEqual(hook._find_plex_vault_surface(uc_sidebar), (None, None))
        with mock.patch.object(hook, "_get_uicore", return_value=uc_sidebar), \
             mock.patch.object(hook.H, "_sleep_ms", create=True):
            res_sb = hook._open_client_window(fake_sm, "plexvault", require_open=True)
        self.assertFalse(res_sb.get("ok"), res_sb)

        # Case B: currInvID=None, invCont=StationItems containing PlexItem, plus window sidebar PlexVault -> fail closed
        inv_no_id = InventoryPrimary(window_id="InventoryStation", curr_inv_id=None, inv_cont=st_items)
        inv_no_id.children = [sidebar_plex, st_items]
        uc_no_id = types.SimpleNamespace(
            registry=types.SimpleNamespace(GetWindows=lambda: [inv_no_id]),
            layer=None,
        )
        self.assertEqual(hook._find_plex_vault_surface(uc_no_id), (None, None))

        # Case C: Bare newly opened Inventory (currInvID=None, invCont=None, no PLEX descendants) even in opened_set -> fail closed!
        bare_wins = []

        def _open_bare_inventory():
            bare_wins.append(InventoryPrimary(window_id="InventoryStation", curr_inv_id=None, inv_cont=None))

        uc_bare = types.SimpleNamespace(
            cmd=types.SimpleNamespace(OpenPlexVault=_open_bare_inventory),
            registry=types.SimpleNamespace(GetWindows=lambda: list(bare_wins)),
            layer=None,
        )
        with mock.patch.object(hook, "_get_uicore", return_value=uc_bare), \
             mock.patch.object(hook.H, "_sleep_ms", create=True):
            res_bare = hook._open_client_window(fake_sm, "plexvault", require_open=True)
        self.assertFalse(res_bare.get("ok"), res_bare)
        self.assertEqual(
            hook._find_plex_vault_surface(uc_bare, opened_vis_ids=[id(bare_wins[0])]),
            (None, None),
        )

        # Case D: Async materialization where bare Inventory populates PlexVault on subsequent poll -> succeeds!
        async_wins = []
        poll_sleep_cnt = {"n": 0}

        def _open_async_inv():
            async_wins.append(InventoryPrimary(window_id="InventoryStation", curr_inv_id=None, inv_cont=None))

        def _fake_sleep(ms):
            if ms == 150:
                poll_sleep_cnt["n"] += 1
                if poll_sleep_cnt["n"] == 2 and async_wins:
                    async_wins[0].currInvID = ("PlexVault", None)
                    async_wins[0].invCont = PlexVault()

        uc_async = types.SimpleNamespace(
            cmd=types.SimpleNamespace(OpenPlexVault=_open_async_inv),
            registry=types.SimpleNamespace(GetWindows=lambda: list(async_wins)),
            layer=None,
        )
        with mock.patch.object(hook, "_get_uicore", return_value=uc_async), \
             mock.patch.object(hook.H, "_sleep_ms", side_effect=_fake_sleep, create=True):
            res_async = hook._open_client_window(fake_sm, "plexvault", require_open=True)
        self.assertTrue(res_async.get("ok"), res_async)
        self.assertIn("inventory_embedded", res_async.get("opened_via", ""))
        self.assertEqual(poll_sleep_cnt["n"], 2)

    def test_host_window_assertion_aliases_and_window_sweep_json(self):
        self.assertTrue(playtester._window_hay_matches_target("plexvault", "InventoryStation Inventory InventoryPrimary"))
        self.assertFalse(playtester._window_hay_matches_target("plexvault", "market Regional Market"))
        self.assertFalse(playtester._window_hay_matches_target("plexvault", "ChatWindowStack Inventory"))

        loaded = playtester.load_scenario_file(usc.SCENARIOS_DIR / "window_sweep.json")
        self.assertEqual(len(loaded["steps"]), 134)
        open_pv = next(st for st in loaded["steps"] if st["id"] == "open_plexvault")
        close_pv = next(st for st in loaded["steps"] if st["id"] == "close_plexvault")
        self.assertEqual(open_pv["action"]["target"], "plexvault")
        self.assertIs(open_pv["action"]["require_window_open"], True)
        self.assertIs(open_pv["action"]["click_top_tabs"], False)
        self.assertEqual(close_pv["action"]["target"], "plexvault")


class TestInClientPython27Compatibility(unittest.TestCase):
    def test_inclient_python_files_have_no_py3_only_syntax(self):
        for fname in ("evomu_inclient_helpers.py", "evomu_playtester_hook.py", "evomu_inclient_driver.py", "evomu_site.py"):
            src = (HARNESS_DIR / fname).read_text(encoding="utf-8")
            tree = ast.parse(src, filename=fname)
            bad = []
            for node in ast.walk(tree):
                if isinstance(node, ast.JoinedStr):
                    bad.append(f"{fname}:{node.lineno}: f-string")
                elif isinstance(node, ast.AnnAssign):
                    bad.append(f"{fname}:{node.lineno}: type annotation assignment")
                elif isinstance(node, ast.Nonlocal):
                    bad.append(f"{fname}:{node.lineno}: nonlocal")
                elif isinstance(node, (ast.AsyncFunctionDef, ast.AsyncFor, ast.AsyncWith, ast.Await)):
                    bad.append(f"{fname}:{node.lineno}: async/await")
                elif isinstance(node, ast.YieldFrom):
                    bad.append(f"{fname}:{node.lineno}: yield from")
                elif hasattr(ast, "NamedExpr") and isinstance(node, ast.NamedExpr):
                    bad.append(f"{fname}:{node.lineno}: walrus operator")
                elif isinstance(node, ast.FunctionDef):
                    if node.returns is not None:
                        bad.append(f"{fname}:{node.lineno}: return annotation on {node.name}")
                    if node.args.kwonlyargs:
                        bad.append(f"{fname}:{node.lineno}: keyword-only args on {node.name}")
                    for arg in list(node.args.args) + ([node.args.vararg] if node.args.vararg else []) + ([node.args.kwarg] if node.args.kwarg else []):
                        if arg is not None and arg.annotation is not None:
                            bad.append(f"{fname}:{node.lineno}: arg annotation on {node.name}.{arg.arg}")
            self.assertEqual(bad, [], f"Python 3-only syntax in {fname}: {bad[:10]}")


if __name__ == "__main__":
    unittest.main()
