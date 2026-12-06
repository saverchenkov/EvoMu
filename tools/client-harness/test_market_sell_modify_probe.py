#!/usr/bin/env python3
"""
Unit, hook-telemetry, and mutation tests for the #1205 real-client market
sell, modify, cooldown, cancel, multibuy, fee/escrow, wallet, and history
scenario probe (`scenarios/probes/market_sell_modify.json`).

Zero Cargo builds and zero live EVE client/server processes required.
Strict Python 3.9.6+ compatible.
"""

from __future__ import annotations

import ast
import builtins
import importlib.util
import json
import sys
import tempfile
import types
import unittest
from pathlib import Path
from unittest import mock

HARNESS_DIR = Path(__file__).resolve().parent
if str(HARNESS_DIR) not in sys.path:
    sys.path.insert(0, str(HARNESS_DIR))

import playtester  # noqa: E402
import ui_scenario_scorecard as usc  # noqa: E402


PROBE_SCENARIO_PATH = HARNESS_DIR / "scenarios" / "probes" / "market_sell_modify.json"


def _load_probe_steps():
    raw = json.loads(PROBE_SCENARIO_PATH.read_text(encoding="utf-8"))
    return raw, {step["id"]: step for step in raw.get("steps", [])}


def _exec_res(
    *,
    action_ok=True,
    action_error="",
    calls=None,
    scatters=None,
    macho_exceptions=None,
    quasar_errors=None,
    log_exceptions=None,
    modals_opened=None,
):
    return {
        "action_ok": action_ok,
        "action_error": action_error,
        "flight_recorder": {
            "macho_calls": list(calls or []),
            "scatters_observed": list(scatters or []),
            "macho_exceptions": list(macho_exceptions or []),
            "quasar_errors": list(quasar_errors or []),
            "log_exceptions": list(log_exceptions or []),
            "modals_opened": list(modals_opened or []),
        },
    }


def _load_helpers_with_py2_stubs():
    helpers_path = HARNESS_DIR / "evomu_inclient_helpers.py"
    with mock.patch.dict(sys.modules, {"__builtin__": builtins}):
        spec = importlib.util.spec_from_file_location("_evomu_inclient_helpers_1205", str(helpers_path))
        mod = importlib.util.module_from_spec(spec)
        assert spec is not None and spec.loader is not None
        spec.loader.exec_module(mod)
        return mod


def _load_hook_with_py2_stubs():
    hook_path = HARNESS_DIR / "evomu_playtester_hook.py"
    orig_builtin = sys.modules.get("__builtin__")
    orig_helpers = sys.modules.get("evomu_inclient_helpers")
    helpers_mod = _load_helpers_with_py2_stubs()
    sys.modules["__builtin__"] = builtins
    fake_helpers = types.ModuleType("evomu_inclient_helpers")
    fake_helpers._advance_clock = lambda *_a, **_kw: False
    fake_helpers._sleep_ms = lambda _ms=0: None
    fake_helpers._clear_session_timer = lambda *_a, **_kw: False
    fake_helpers._wait_session_timer_clear = lambda max_wait_sec=12.0: None
    fake_helpers._try_slash = lambda *_a, **_kw: None
    fake_helpers._configure_host_gm_bridge = lambda *_a, **_kw: None
    fake_helpers.snapshot_sim_time_cursor = lambda: 0
    fake_helpers.collect_sim_time_telemetry = lambda _since=0: {
        "sim_time_injected_sec": 0.0,
        "sim_time_injection_count": 0,
        "sim_time_injections": [],
        "sim_seq_after": 0,
    }
    fake_helpers._CLUSTER_SHUTDOWN_MODAL_MARKERS = helpers_mod._CLUSTER_SHUTDOWN_MODAL_MARKERS
    fake_helpers._is_widget_visible = helpers_mod._is_widget_visible
    fake_helpers._is_modal_dialog_root = helpers_mod._is_modal_dialog_root
    fake_helpers._iter_visible_modal_roots = helpers_mod._iter_visible_modal_roots
    fake_helpers._collect_widget_text_fragments = helpers_mod._collect_widget_text_fragments
    sys.modules["evomu_inclient_helpers"] = fake_helpers
    try:
        spec = importlib.util.spec_from_file_location("_evomu_playtester_hook_1205", str(hook_path))
        mod = importlib.util.module_from_spec(spec)
        assert spec is not None and spec.loader is not None
        mod.__dict__.setdefault("unicode", type("_Py2UnicodeStub", (), {}))
        mod.__dict__.setdefault("basestring", str)
        spec.loader.exec_module(mod)
        return mod
    finally:
        if orig_builtin is not None:
            sys.modules["__builtin__"] = orig_builtin
        else:
            sys.modules.pop("__builtin__", None)
        if orig_helpers is not None:
            sys.modules["evomu_inclient_helpers"] = orig_helpers
        else:
            sys.modules.pop("evomu_inclient_helpers", None)


def _extract_hook_supported_actions(hook_path: Path):
    tree = ast.parse(hook_path.read_text(encoding="utf-8"), filename=str(hook_path))
    actions = set()
    for node in ast.walk(tree):
        if isinstance(node, ast.Compare) and isinstance(node.left, ast.Name):
            if node.left.id in ("atype", "raw_atype"):
                for comp in node.comparators:
                    if isinstance(comp, ast.Constant) and isinstance(comp.value, str):
                        actions.add(comp.value)
                    elif isinstance(comp, (ast.Tuple, ast.List, ast.Set)):
                        for elt in comp.elts:
                            if isinstance(elt, ast.Constant) and isinstance(elt.value, str):
                                actions.add(elt.value)
    return actions


class _UIStub:
    """Minimal EVE widget stub compatible with hook scene-graph inspectors."""

    def __init__(self, cls_name="Container", **kwargs):
        self.__class__ = type(cls_name, (type(self),), {})
        self.destroyed = False
        self.display = True
        self.state = 1
        self.children = []
        for k, v in kwargs.items():
            setattr(self, k, v)


class _LabelStub(_UIStub):
    def __init__(self, text="", name="Label", **kwargs):
        super().__init__("EveLabelMedium", name=name, text=text, **kwargs)


class _EditStub(_UIStub):
    def __init__(self, value, name="edit", cls_name="SingleLineEditMarketPrice"):
        super().__init__(cls_name, name=name)
        self._val = value

    def GetValue(self):
        return self._val


class _ScrollStub(_UIStub):
    def __init__(self, name, nodes):
        super().__init__("Scroll", name=name)
        self._nodes = list(nodes)

    def GetNodes(self):
        return list(self._nodes)


def _make_uicore_with_windows(windows):
    reg = types.SimpleNamespace(GetWindows=lambda: list(windows))
    layer = types.SimpleNamespace(
        modal=types.SimpleNamespace(children=[]),
        abovemain=types.SimpleNamespace(children=[]),
        main=types.SimpleNamespace(children=list(windows)),
    )
    return types.SimpleNamespace(registry=reg, layer=layer)


class TestMarketProbeSchemaAndCatalogIsolation(unittest.TestCase):
    def test_probe_validates_cleanly_and_preserves_six_scenario_scorecard(self):
        self.assertTrue(PROBE_SCENARIO_PATH.is_file(), f"Missing {PROBE_SCENARIO_PATH}")
        loaded = playtester.load_scenario_file(PROBE_SCENARIO_PATH)
        self.assertEqual(loaded["id"], "market_sell_modify_probe")
        self.assertEqual(len(loaded["steps"]), 43)

        step_ids = [s["id"] for s in loaded["steps"]]
        self.assertEqual(len(step_ids), len(set(step_ids)), "Duplicate step IDs")

        # Declared GM setup steps (200 mineral, 1 repackaged module, wallet ISK) + cooldown time_control
        declared = loaded["declared_setup_steps"]
        setup_cmds = [d["detail"] for d in declared if d["kind"] == "setup"]
        tc_steps = [d for d in declared if d["kind"] == "time_control"]
        self.assertIn("/giveitem 90000001 40 200", setup_cmds)
        self.assertIn("/giveitem 90000001 3829 1", setup_cmds)
        self.assertIn("/giveisk 90000001 10000000", setup_cmds)
        self.assertEqual(len(tc_steps), 1)
        self.assertEqual(tc_steps[0]["action_type"], "advance_server_time")

        # Canonical 6-scenario / 359-step scorecard stays untouched and green
        cat_res = usc.validate_catalog_files(loader=playtester.load_scenario_file)
        self.assertTrue(cat_res["ok"], cat_res["errors"])
        self.assertEqual(cat_res["scenario_count"], 6)
        self.assertEqual(cat_res["total_steps"], 359)

    def test_every_probe_action_window_rpc_and_notification_is_supported(self):
        loaded = playtester.load_scenario_file(PROBE_SCENARIO_PATH)
        hook_actions = _extract_hook_supported_actions(HARNESS_DIR / "evomu_playtester_hook.py")
        cmd_map, _ = playtester.load_hook_open_window_tables()
        cmd_methods = set(cmd_map.values())

        expected_rpcs = {
            "marketProxy.PlaceMultiSellOrder",
            "marketProxy.GetCharOrders",
            "marketProxy.ModifyCharOrder",
            "marketProxy.CancelCharOrder",
            "marketProxy.BuyMultipleItems",
            "marketProxy.CharGetTransactions",
            "marketProxy.GetOldPriceHistory",
            "marketProxy.GetNewPriceHistory",
            "account.GetTransactions",
        }
        seen_rpcs = set()
        seen_notifs = set()

        for step in loaded["steps"]:
            act = step["action"]
            raw_t = str(act.get("type") or "").strip()
            canon_t = playtester._canonicalize_action_type(raw_t, bool(act.get("target")))
            self.assertIn(canon_t, playtester._SCENARIO_ALLOWED_ACTIONS)
            self.assertIn(canon_t, hook_actions)
            if canon_t == "open_window":
                raw_w = str(act.get("target") or "").strip()
                norm_w = playtester._normalize_window_target_key(raw_w)
                self.assertTrue(norm_w in cmd_map or raw_w in cmd_methods, f"Unknown window target {raw_w!r}")

            chk = step.get("checks") or {}
            for k in chk.keys():
                self.assertIn(k, playtester._SCENARIO_ALLOWED_CHECK_KEYS)
            for item in (chk.get("rpc_sent") or []):
                if isinstance(item, dict):
                    seen_rpcs.add(item["name"])
                elif isinstance(item, str):
                    seen_rpcs.add(item)
            exp_err = chk.get("expect_error_reply")
            if isinstance(exp_err, dict) and exp_err.get("rpc"):
                seen_rpcs.add(exp_err["rpc"])
            for n in (chk.get("notification_received") or []):
                seen_notifs.add(n)

        self.assertTrue(expected_rpcs.issubset(seen_rpcs), f"Missing RPC assertions: {expected_rpcs - seen_rpcs}")
        self.assertTrue(
            {"OnOwnOrdersChanged", "OnAccountChange", "OnItemChange"}.issubset(seen_notifs),
            f"Missing notification assertions: {seen_notifs}",
        )

        # P1-OWN-1: My Orders sell-order right-click selectors must be window-qualified (`marketOrders/...`)
        # so they never collide with RegionalMarket's `sellParent/sellscroll` Buyers table.
        by_id = {s["id"]: s for s in loaded["steps"]}
        for step_id in (
            "rclick_sell_order_for_modify",
            "rclick_sell_order_for_cooldown_modify",
            "rclick_sell_order_for_cancel",
        ):
            tgt = str(by_id[step_id]["action"].get("target") or "")
            self.assertTrue(
                tgt.startswith("marketOrders/"),
                f"Step {step_id!r} must qualify My Orders selector with 'marketOrders/', got {tgt!r}",
            )

        # P1-OWN-2: Step 3b cooldown modal tokens must not include overly broad generic 'modify'
        cd_step = by_id["confirm_modify_order_expect_cooldown_refusal"]
        self.assertEqual(cd_step["action"].get("settle_mode"), "fixed")
        cd_modal_toks = [t.lower() for t in cd_step["checks"]["expect_error_reply"]["modal_contains"]]
        self.assertNotIn("modify", cd_modal_toks)
        self.assertIn("ordermodificationcooldown", cd_modal_toks)

    def test_validator_rejects_undeclared_gm_bad_capture_bad_delta_terms_and_bad_error_spec(self):
        # Undeclared GM slash command outside setup
        with self.assertRaises(playtester.ScenarioValidationError):
            playtester.validate_scenario({
                "id": "bad_gm",
                "steps": [{"id": "s1", "action": {"type": "slash_command", "command": "/giveitem 90000001 40 200"}}],
            })
        # Undeclared time control outside time_control/setup
        with self.assertRaises(playtester.ScenarioValidationError):
            playtester.validate_scenario({
                "id": "bad_tc",
                "steps": [{"id": "s1", "action": {"type": "advance_server_time", "seconds": 305}}],
            })
        # Empty set_clipboard text
        with self.assertRaises(playtester.ScenarioValidationError):
            playtester.validate_scenario({
                "id": "bad_clip",
                "steps": [{"id": "s1", "action": {"type": "set_clipboard", "text": "   "}}],
            })
        # Bad capture dict (empty)
        with self.assertRaises(playtester.ScenarioValidationError):
            playtester.validate_scenario({
                "id": "bad_cap",
                "steps": [{"id": "s1", "action": {"type": "wait", "wait_ms": 10}, "capture": {}}],
            })
        # Bad delta_terms sign
        with self.assertRaises(playtester.ScenarioValidationError):
            playtester.validate_scenario({
                "id": "bad_dt",
                "steps": [{
                    "id": "s1",
                    "action": {"type": "wait", "wait_ms": 10},
                    "checks": {"state_checks": [{"field": "wallet_isk", "delta_terms": [{"var": "fee", "sign": 2}]}]},
                }],
            })
        # Empty expect_error_reply
        with self.assertRaises(playtester.ScenarioValidationError):
            playtester.validate_scenario({
                "id": "bad_eer",
                "steps": [{
                    "id": "s1",
                    "action": {"type": "wait", "wait_ms": 10},
                    "checks": {"expect_error_reply": {"require_modal": True}},
                }],
            })
        # P1-OWN-4: Invalid tolerance and non-finite numeric bounds must be rejected at validation time
        for bad_rule in (
            {"field": "wallet_isk", "equals": 100.0, "tolerance": -0.01},
            {"field": "wallet_isk", "equals": 100.0, "tolerance": float("nan")},
            {"field": "wallet_isk", "equals": 100.0, "tolerance": float("inf")},
            {"field": "wallet_isk", "equals": 100.0, "tolerance": True},
            {"field": "wallet_isk", "equals": 100.0, "tolerance": "0.01"},
            {"field": "wallet_isk", "equals": float("nan")},
            {"field": "wallet_isk", "min": float("nan")},
            {"field": "wallet_isk", "max": float("inf")},
            {"field": "wallet_isk", "delta": float("nan")},
            {"field": "wallet_isk", "increased": float("nan")},
            {"field": "wallet_isk", "decreased": float("inf")},
        ):
            with self.assertRaises(playtester.ScenarioValidationError, msg=f"Should reject {bad_rule!r}"):
                playtester.validate_scenario({
                    "id": "bad_num_rule",
                    "steps": [{
                        "id": "s1",
                        "action": {"type": "wait", "wait_ms": 10},
                        "checks": {"state_checks": [bad_rule]},
                    }],
                })


class TestHookMarketHangarAndWalletUIInspectors(unittest.TestCase):
    def setUp(self):
        self.hook = _load_hook_with_py2_stubs()

    def test_parse_eve_isk_and_qty_parsers(self):
        self.assertEqual(self.hook._parse_eve_isk_text("15,300.00 ISK"), 15300.0)
        self.assertEqual(self.hook._parse_eve_isk_text("-4,590.50 ISK"), -4590.5)
        self.assertEqual(self.hook._parse_eve_isk_text("<color=0xffff0000>16,282.00 ISK</color>"), 16282.0)
        self.assertEqual(self.hook._parse_eve_isk_text("1,250,000.00 ISK (One million two hundred...)"), 1250000.0)
        self.assertEqual(self.hook._parse_eve_isk_text("770\u00a0000.00 ISK"), 770000.0)
        self.assertIsNone(self.hook._parse_eve_isk_text("-"))
        self.assertIsNone(self.hook._parse_eve_isk_text(""))
        self.assertIsNone(self.hook._parse_eve_isk_text(True))
        self.assertIsNone(self.hook._parse_eve_isk_text(float("nan")))

        self.assertEqual(self.hook._parse_eve_qty_text("200"), 200)
        self.assertEqual(self.hook._parse_eve_qty_text("1,000"), 1000)
        self.assertEqual(self.hook._parse_eve_qty_text(100), 100)
        self.assertIsNone(self.hook._parse_eve_qty_text("-5"))
        self.assertIsNone(self.hook._parse_eve_qty_text("N/A"))
        self.assertIsNone(self.hook._parse_eve_qty_text(False))

    def test_hangar_ui_view_reads_rendered_label_and_surfaces_stale_client_view(self):
        # Rendered hangar InvItem shows stale "200" in quantity_label even if underlying rec updated to 100.
        stale_rec = types.SimpleNamespace(itemID=5001, typeID=40, stacksize=100, quantity=100, categoryID=4, groupID=18)
        stale_entry = _UIStub(
            "InvItem",
            name="ItemEntry_40",
            rec=stale_rec,
            quantity_label=_LabelStub("200", name="quantity_label"),
        )
        mod_rec = types.SimpleNamespace(itemID=5002, typeID=3829, stacksize=1, quantity=1, categoryID=7, groupID=38)
        mod_entry = _UIStub("InvItem", name="ItemEntry_3829", rec=mod_rec)
        # Ship hangar window must be ignored
        ship_entry = _UIStub(
            "InvItem",
            name="ItemEntry_603",
            rec=types.SimpleNamespace(itemID=5003, typeID=603, stacksize=1, quantity=-1, categoryID=6, groupID=25),
        )
        ship_win = _UIStub("Inventory", windowID="StationShips", name="StationShips", children=[ship_entry])
        hangar_win = _UIStub("Inventory", windowID="StationItems", name="StationItems", children=[stale_entry, mod_entry])
        uic = _make_uicore_with_windows([ship_win, hangar_win])

        snap = self.hook._inspect_hangar_ui_view(uic)
        self.assertTrue(snap["hangar_view_open"])
        self.assertEqual(snap["hangar_view_window_id"], "StationItems")
        # Crucial #1205 acceptance invariant: rendered UI label "200" takes precedence over rec.stacksize=100!
        self.assertEqual(snap["hangar_view_quantities"]["40"], 200)
        self.assertEqual(snap["hangar_view_quantities"]["3829"], 1)
        self.assertNotIn("603", snap["hangar_view_quantities"])

        # Once the hangar UI label actually updates to "100", inspector reports 100.
        stale_entry.quantity_label.text = "100"
        snap_updated = self.hook._inspect_hangar_ui_view(uic)
        self.assertEqual(snap_updated["hangar_view_quantities"]["40"], 100)

    def test_hangar_ui_view_hidden_qtypar_ancestor_and_list_details_columns(self):
        # P1-OWN-3a: Hidden `qtypar` parent (`display=False`) must suppress visible child `quantity_label`
        # retaining stale text "200" when stack dropped to 1 (`rec.stacksize=1`).
        hidden_qtypar = _UIStub("Container", name="qtypar", display=False)
        stale_child_lbl = _LabelStub("200", name="quantity_label", display=True, parent=hidden_qtypar)
        hidden_qtypar.children = [stale_child_lbl]
        rec_one = types.SimpleNamespace(itemID=5101, typeID=40, stacksize=1, quantity=1, categoryID=4, groupID=18)
        icon_entry_hidden_badge = _UIStub(
            "InvItem",
            name="ItemEntry_40",
            rec=rec_one,
            qtypar=hidden_qtypar,
            quantity_label=stale_child_lbl,
            children=[hidden_qtypar],
        )
        hidden_qtypar.parent = icon_entry_hidden_badge
        self.assertEqual(self.hook._extract_rendered_invitem_qty(icon_entry_hidden_badge), 1)

        # When `qtypar` IS visible, the stale rendered badge text "200" MUST still be surfaced over rec.stacksize=100.
        vis_qtypar = _UIStub("Container", name="qtypar", display=True)
        vis_child_lbl = _LabelStub("200", name="quantity_label", display=True, parent=vis_qtypar)
        vis_qtypar.children = [vis_child_lbl]
        rec_100 = types.SimpleNamespace(itemID=5102, typeID=40, stacksize=100, quantity=100, categoryID=4, groupID=18)
        icon_entry_vis_badge = _UIStub(
            "InvItem",
            name="ItemEntry_40",
            rec=rec_100,
            qtypar=vis_qtypar,
            quantity_label=vis_child_lbl,
            children=[vis_qtypar],
        )
        vis_qtypar.parent = icon_entry_vis_badge
        self.assertEqual(self.hook._extract_rendered_invitem_qty(icon_entry_vis_badge), 200)

        # P1-OWN-3b: Details view `columnLabels` must surface stale rendered column text ("200") over rec.stacksize=100.
        col_name = _LabelStub("Megacyte", name="nameLabel")
        col_qty = _LabelStub("200", name="qtyLabel")
        col_grp = _LabelStub("Mineral", name="groupLabel")
        details_entry = _UIStub(
            "InvItem",
            name="ItemEntry_40",
            rec=rec_100,
            columnLabels=[col_name, col_qty, col_grp],
        )
        for cl in (col_name, col_qty, col_grp):
            cl.parent = details_entry
        self.assertEqual(self.hook._extract_rendered_invitem_qty(details_entry), 200)
        col_qty.text = "100"
        self.assertEqual(self.hook._extract_rendered_invitem_qty(details_entry), 100)

        # Hidden ancestor on columnLabels[1] must be skipped cleanly.
        hidden_col_holder = _UIStub("Container", name="colHolder", display=False, parent=details_entry)
        col_qty.parent = hidden_col_holder
        col_qty.text = "999"
        self.assertEqual(self.hook._extract_rendered_invitem_qty(details_entry), 100)

        # P1-OWN-3c: List/Details view `<t>` tab-separated `sr.label` must surface stale rendered quantity over rec.stacksize=100.
        list_lbl = _LabelStub("Megacyte<t>200<t>Mineral<t>1.00 m3", name="entryLabel")
        list_entry = _UIStub(
            "InvItem",
            name="ItemEntry_40",
            rec=rec_100,
            sr=types.SimpleNamespace(label=list_lbl),
        )
        list_lbl.parent = list_entry
        self.assertEqual(self.hook._extract_rendered_invitem_qty(list_entry), 200)
        list_lbl.text = "Megacyte<t>100<t>Mineral<t>1.00 m3"
        self.assertEqual(self.hook._extract_rendered_invitem_qty(list_entry), 100)

        # Plain icon-view label without `<t>` must not be misparsed and falls through to rec.stacksize.
        plain_lbl = _LabelStub("Megacyte", name="itemNameLabel")
        plain_entry = _UIStub(
            "InvItem",
            name="ItemEntry_40",
            rec=rec_one,
            sr=types.SimpleNamespace(label=plain_lbl),
        )
        plain_lbl.parent = plain_entry
        self.assertEqual(self.hook._extract_rendered_invitem_qty(plain_entry), 1)

    def test_find_widget_disambiguates_marketorders_from_deeper_regional_market_buyers_scroll(self):
        # P1-OWN-1: Both RegionalMarket (with a DEEPER `sellParent/sellscroll/.../entry_0` Buyers scroll)
        # and MarketOrdersWnd (with a SHALLOWER `sellParent/sellscroll/.../entry_0` Sell Orders scroll)
        # are visibly open simultaneously.
        def _chain(names, leaf_cls="MarketOrder", leaf_tag="leaf"):
            leaf = _UIStub(leaf_cls, name=names[-1], state=3, OnClick=lambda *_a: None, Click=lambda *_a: None, tag=leaf_tag)
            cur = leaf
            for nm in reversed(names[:-1]):
                parent = _UIStub("Container", name=nm, state=4, children=[cur])
                cur.parent = parent
                cur = parent
            return cur, leaf

        # RegionalMarket Buyers scroll sits DEEPER (depth +1 more container) and appears FIRST in layer.main.
        rm_inner, rm_buyers_entry = _chain(
            ["main", "marketbase", "detail", "ordersCont", "sellParent", "sellscroll", "maincontainer", "__clipper", "__content", "entry_0"],
            leaf_cls="MarketOrder",
            leaf_tag="regional_market_buyers_entry_0",
        )
        rm_win = _UIStub("RegionalMarket", windowID="market", name="market", state=4, children=[rm_inner])
        rm_inner.parent = rm_win

        # MarketOrdersWnd Sell Orders scroll sits SHALLOWER with realistic intermediate containers and
        # `windowID="marketOrders"` (even when `name` is class-like `"MarketOrdersWnd"`).
        mo_inner, mo_sell_entry = _chain(
            ["main", "__maincontent", "personalOrders", "sellParent", "sellscroll", "maincontainer", "__clipper", "__content", "entry_0"],
            leaf_cls="OrderEntry",
            leaf_tag="market_orders_sell_entry_0",
        )
        mo_win = _UIStub("MarketOrdersWnd", windowID="marketOrders", name="MarketOrdersWnd", state=4, children=[mo_inner])
        mo_inner.parent = mo_win

        uic = _make_uicore_with_windows([rm_win, mo_win])
        uic.layer.main.name = "l_main"
        uic.layer.main.display = True
        uic.layer.main.state = 4
        uic.layer.modal.name = "l_modal"
        uic.layer.modal.display = True
        uic.layer.modal.state = 4
        uic.layer.abovemain.name = "l_abovemain"
        uic.layer.abovemain.display = True
        uic.layer.abovemain.state = 4

        unqualified_target = "sellParent/sellscroll/maincontainer/__clipper/__content/entry_0"
        qualified_target = "marketOrders/sellParent/sellscroll/maincontainer/__clipper/__content/entry_0"
        with mock.patch.object(self.hook, "_get_uicore", return_value=uic):
            # Reproduce the collision: unqualified selector picks RegionalMarket's deeper Buyers scroll.
            self.assertIs(self.hook._find_widget(unqualified_target, None), rm_buyers_entry)

            # Qualified `marketOrders/...` selector unambiguously selects MarketOrdersWnd's sell entry.
            matched = self.hook._find_widget(qualified_target, None)
            self.assertIs(
                matched,
                mo_sell_entry,
                f"Expected MarketOrdersWnd sell entry, got {getattr(matched, 'tag', matched)!r}",
            )

            # Fail closed: if MarketOrdersWnd is hidden/closed while RegionalMarket stays open,
            # the qualified target MUST return None rather than clicking RegionalMarket's Buyers scroll.
            mo_win.display = False
            matched_closed = self.hook._find_widget(qualified_target, None)
            self.assertIsNone(matched_closed)

    def test_market_ui_inspector_extracts_sell_modify_multibuy_orders_and_history(self):
        # 1. SellItems window
        sell_entry = _UIStub(
            "SellItemContainer",
            typeID=40,
            bestBid=types.SimpleNamespace(price=7700.0),
            GetQty=lambda: 100,
            GetPrice=lambda: 8500.0,
            GetTotalSum=lambda: 850000.0,
        )
        sell_win = _UIStub(
            "SellItems",
            windowID="SellItems",
            name="SellItems",
            durationCombo=_EditStub(90, name="durationCombo", cls_name="Combo"),
            brokersFeeAmt=_LabelStub("-15,300.00 ISK"),
            salesTaxAmt=_LabelStub("-33,660.00 ISK"),
            totalAmt=_LabelStub("801,040.00 ISK"),
            itemList=[sell_entry],
        )

        # 2. Modify Order window (`marketmodifyaction`)
        mod_ord = types.SimpleNamespace(orderID=88001, typeID=40, price=8500.0, volRemaining=100, bid=False)
        mod_sr = types.SimpleNamespace(
            fee=_LabelStub("4,590.00 ISK"),
            sccSurcharge=_LabelStub("0.00 ISK"),
            totalModifyOrder=_LabelStub("4,590.00 ISK"),
            price=_EditStub(8200.0, name="price"),
        )
        mod_win = _UIStub(
            "MarketActionWindow",
            windowID="marketmodifyaction",
            name="marketmodifyaction",
            currentOrder=mod_ord,
            sr=mod_sr,
        )

        # 3. MultiBuy window
        mb_e1 = _UIStub("BuyItemContainer", typeID=38, GetTotalQty=lambda: 10, GetPrice=lambda: 542.7, GetTotalSum=lambda: 5427.0)
        mb_e2 = _UIStub("BuyItemContainer", typeID=39, GetTotalQty=lambda: 5, GetPrice=lambda: 2171.0, GetTotalSum=lambda: 10855.0)
        mb_win = _UIStub(
            "MultiBuy",
            windowID="MultiBuy",
            name="MultiBuy",
            itemList=[mb_e1, mb_e2],
            totalAmt=_LabelStub("16,282.00 ISK"),
        )

        # 4. MarketOrdersWnd ("My Orders")
        ord_node = types.SimpleNamespace(
            order=types.SimpleNamespace(
                orderID=88001,
                typeID=40,
                price=8500.0,
                volRemaining=100,
                volEntered=100,
                stationID=60003760,
                escrow=0.0,
                bid=False,
            )
        )
        orders_win = _UIStub(
            "MarketOrdersWnd",
            windowID="marketOrders",
            name="marketOrders",
            children=[_ScrollStub("sellscroll", [ord_node]), _ScrollStub("buyscroll", [])],
        )

        # 5. RegionalMarket with visible PriceHistory + MarketGraph
        graph = _UIStub("MarketGraph", name="MarketGraph", data=[{"date": 1, "avg": 8192.0}, {"date": 2, "avg": 7700.0}])
        ph_panel = _UIStub("PriceHistory", name="PriceHistory", currentGraph=graph, children=[graph])
        mkt_win = _UIStub(
            "RegionalMarket",
            windowID="market",
            name="market",
            detailTypeID=40,
            children=[ph_panel],
        )

        uic = _make_uicore_with_windows([sell_win, mod_win, mb_win, orders_win, mkt_win])
        mstate = self.hook._inspect_market_ui_state(uic, None)

        self.assertTrue(mstate["sell_dialog"]["open"])
        self.assertEqual(mstate["sell_dialog"]["duration"], 90)
        self.assertEqual(mstate["sell_dialog"]["broker_fee_isk"], 15300.0)
        self.assertEqual(mstate["sell_dialog"]["sales_tax_isk"], 33660.0)
        self.assertEqual(mstate["sell_dialog"]["gross_isk"], 850000.0)
        self.assertEqual(mstate["sell_dialog"]["total_quantity"], 100)
        self.assertEqual(mstate["sell_dialog"]["first_price"], 8500.0)

        self.assertTrue(mstate["modify_dialog"]["open"])
        self.assertEqual(mstate["modify_dialog"]["order_id"], 88001)
        self.assertEqual(mstate["modify_dialog"]["old_price"], 8500.0)
        self.assertEqual(mstate["modify_dialog"]["new_price"], 8200.0)
        self.assertEqual(mstate["modify_dialog"]["relist_fee_isk"], 4590.0)

        self.assertTrue(mstate["multibuy_dialog"]["open"])
        self.assertEqual(mstate["multibuy_dialog"]["item_count"], 2)
        self.assertEqual(mstate["multibuy_dialog"]["type_ids"], [38, 39])
        self.assertEqual(mstate["multibuy_dialog"]["total_isk"], 16282.0)

        self.assertTrue(mstate["my_orders_ui"]["open"])
        self.assertEqual(mstate["my_orders_ui"]["sell_count"], 1)
        self.assertEqual(mstate["my_orders_ui"]["sell_by_type"]["40"]["price"], 8500.0)
        self.assertEqual(mstate["my_orders_ui"]["sell_by_type"]["40"]["vol_remaining"], 100)

        self.assertTrue(mstate["price_history_ui"]["open"])
        self.assertTrue(mstate["price_history_ui"]["has_graph"])
        self.assertEqual(mstate["price_history_ui"]["type_id"], 40)
        self.assertEqual(mstate["price_history_ui"]["data_point_count"], 2)

    def test_wallet_ui_inspector_reads_market_transactions_and_tax_broker_journal_rows(self):
        tx_rows = [
            types.SimpleNamespace(
                name="marketTransaction_9001",
                rec=types.SimpleNamespace(transactionID=9001, typeID=40, quantity=100, price=7700.0),
                data=types.SimpleNamespace(isBuyTransaction=False),
            ),
            types.SimpleNamespace(
                name="marketTransaction_9002",
                rec=types.SimpleNamespace(transactionID=9002, typeID=38, quantity=10, price=542.7),
                data=types.SimpleNamespace(isBuyTransaction=True),
            ),
        ]
        jrn_rows = [
            types.SimpleNamespace(
                name="transaction_1",
                rec=types.SimpleNamespace(entryTypeID=46),
                data=types.SimpleNamespace(entryTypeID=46, typeString="Brokers Fee", descriptionString="Market order broker fee"),
                label="Brokers Fee",
            ),
            types.SimpleNamespace(
                name="transaction_2",
                rec=types.SimpleNamespace(entryTypeID=54),
                data=types.SimpleNamespace(entryTypeID=54, typeString="Transaction Tax", descriptionString="Market sales tax"),
                label="Transaction Tax",
            ),
        ]
        mkt_panel = _UIStub("PersonalMarketTransactionsPanel", children=[_ScrollStub("mktTxScroll", tx_rows)])
        jrn_panel = _UIStub("PersonalTransactionsPanel", children=[_ScrollStub("jrnScroll", jrn_rows)])
        wallet_win = _UIStub("WalletWindow", windowID="walletWindow", name="walletWindow", children=[mkt_panel, jrn_panel])
        uic = _make_uicore_with_windows([wallet_win])

        wstate = self.hook._inspect_wallet_ui_state(uic)
        self.assertTrue(wstate["ui_open"])
        self.assertEqual(wstate["ui_market_transactions_count"], 2)
        self.assertEqual(wstate["ui_market_transaction_type_ids"], [38, 40])
        self.assertEqual(wstate["ui_journal_count"], 2)
        self.assertTrue(wstate["ui_journal_has_sales_tax"])
        self.assertTrue(wstate["ui_journal_has_broker_fee"])

        # Negative: journal without sales tax or broker fee rows reports False
        plain_jrn = [
            types.SimpleNamespace(
                name="transaction_9",
                rec=types.SimpleNamespace(entryTypeID=10),
                data=types.SimpleNamespace(entryTypeID=10, typeString="Player Donation", descriptionString="Gift"),
                label="Player Donation",
            )
        ]
        wallet_plain = _UIStub(
            "WalletWindow",
            windowID="walletWindow",
            name="walletWindow",
            children=[_UIStub("PersonalTransactionsPanel", children=[_ScrollStub("jrnScroll", plain_jrn)])],
        )
        wplain = self.hook._inspect_wallet_ui_state(_make_uicore_with_windows([wallet_plain]))
        self.assertFalse(wplain["ui_journal_has_sales_tax"])
        self.assertFalse(wplain["ui_journal_has_broker_fee"])

    def test_sell_dialog_immediate_mode_reports_zero_broker_fee_and_sales_tax(self):
        sell_entry = _UIStub(
            "SellItemContainer",
            typeID=40,
            bestBid=types.SimpleNamespace(price=7700.0),
            GetQty=lambda: 100,
            GetPrice=lambda: 7700.0,
            GetTotalSum=lambda: 770000.0,
        )
        sell_win = _UIStub(
            "SellItems",
            windowID="SellItems",
            name="SellItems",
            durationCombo=_EditStub(0, name="durationCombo", cls_name="Combo"),
            brokersFeeAmt=_LabelStub("-"),
            salesTaxAmt=_LabelStub("-30,492.00 ISK"),
            totalAmt=_LabelStub("739,508.00 ISK"),
            itemList=[sell_entry],
        )
        mstate = self.hook._inspect_market_ui_state(_make_uicore_with_windows([sell_win]), None)
        sd = mstate["sell_dialog"]
        self.assertTrue(sd["open"])
        self.assertEqual(sd["duration"], 0)
        self.assertEqual(sd["broker_fee_isk"], 0.0)
        self.assertEqual(sd["sales_tax_isk"], 30492.0)
        self.assertEqual(sd["gross_isk"], 770000.0)
        self.assertEqual(sd["total_isk"], 739508.0)

    def test_set_clipboard_action_sets_blue_pyos_clipboard_and_fails_closed(self):
        written = []
        fake_blue = types.ModuleType("blue")
        fake_blue.pyos = types.SimpleNamespace(SetClipboardData=lambda s: written.append(s))
        fake_uic = _make_uicore_with_windows([])
        fake_sm = types.SimpleNamespace(services={})

        with mock.patch.dict(sys.modules, {"blue": fake_blue}), \
             mock.patch.object(self.hook, "_get_uicore", return_value=fake_uic), \
             mock.patch.object(self.hook, "_get_state_snapshot", return_value={"session": {}}), \
             mock.patch.object(self.hook, "_settle_after_action", return_value=10):
            ok_res = self.hook._execute_action(
                fake_sm, {"type": "set_clipboard", "text": "Nocxium 10\nZydrine 5", "wait_ms": 0}
            )
            self.assertTrue(ok_res.get("action_ok"), ok_res)
            self.assertEqual(written, ["Nocxium 10\nZydrine 5"])
            self.assertEqual(ok_res.get("clipboard_chars"), len("Nocxium 10\nZydrine 5"))

            bad_empty = self.hook._execute_action(
                fake_sm, {"type": "set_clipboard", "text": "   ", "wait_ms": 0}
            )
            self.assertFalse(bad_empty.get("action_ok"))
            self.assertIn("non-empty", str(bad_empty.get("action_error") or ""))

        fake_blue_missing = types.ModuleType("blue")
        fake_blue_missing.pyos = types.SimpleNamespace()
        with mock.patch.dict(sys.modules, {"blue": fake_blue_missing}), \
             mock.patch.object(self.hook, "_get_uicore", return_value=fake_uic), \
             mock.patch.object(self.hook, "_get_state_snapshot", return_value={"session": {}}), \
             mock.patch.object(self.hook, "_settle_after_action", return_value=10):
            bad_missing = self.hook._execute_action(
                fake_sm, {"type": "set_clipboard", "text": "Nocxium 10", "wait_ms": 0}
            )
            self.assertFalse(bad_missing.get("action_ok"))
            self.assertIn("SetClipboardData", str(bad_missing.get("action_error") or ""))


class TestMarketProbeStepMutationsAndAccounting(unittest.TestCase):
    def setUp(self):
        self.raw_scen, self.by_id = _load_probe_steps()

    def test_step1_acceptance_fails_if_hangar_view_not_updated_even_when_server_and_wallet_ok(self):
        chk = self.by_id["confirm_sell_order_90d"]["checks"]
        captured = {
            "probe_start_wallet": 110000000.0,
            "start_mineral_hangar_qty": 200,
            "step1_broker_fee": 15300.0,
        }
        pre = {
            "wallet_state": {"isk_balance": 110000000.0},
            "inventory_state": {"hangar_view_open": True, "hangar_view_quantities": {"40": 200}, "hangar_item_quantities": {"40": 200}},
            "open_windows": [{"window_id": "StationItems"}, {"window_id": "SellItems"}],
        }
        post_ok = {
            "wallet_state": {"isk_balance": 109984700.0},
            "inventory_state": {"hangar_view_open": True, "hangar_view_quantities": {"40": 100}, "hangar_item_quantities": {"40": 100}},
            "open_windows": [{"window_id": "StationItems"}],
        }
        fr_ok = _exec_res(
            calls=[{"service": "marketProxy", "method": "PlaceMultiSellOrder", "status": "OK"}],
            scatters=["OnOwnOrdersChanged", "OnAccountChange", "OnItemChange"],
        )
        ok, fk, msg = playtester.evaluate_scenario_checks(chk, pre, post_ok, fr_ok, context={"captured_vars": captured})
        self.assertTrue(ok, (fk, msg))

        # #1205 Acceptance test mutation: order created, wallet debited, invCache updated to 100,
        # BUT the open hangar UI view STILL renders 200 -> MUST FAIL!
        post_stale_hangar_view = {
            "wallet_state": {"isk_balance": 109984700.0},
            "inventory_state": {
                "hangar_view_open": True,
                "hangar_view_quantities": {"40": 200},
                "hangar_item_quantities": {"40": 100},
            },
            "open_windows": [{"window_id": "StationItems"}],
        }
        ok_s, fk_s, _ = playtester.evaluate_scenario_checks(
            chk, pre, post_stale_hangar_view, fr_ok, context={"captured_vars": captured}
        )
        self.assertFalse(ok_s)
        self.assertEqual(fk_s, "state_checks.inventory_state.hangar_view_quantities.40")

        # Mutation: hangar window was closed (not kept open across step 1)
        post_closed_hangar = {
            "wallet_state": {"isk_balance": 109984700.0},
            "inventory_state": {"hangar_view_open": False, "hangar_view_quantities": {}},
            "open_windows": [],
        }
        ok_ch, fk_ch, _ = playtester.evaluate_scenario_checks(
            chk, pre, post_closed_hangar, fr_ok, context={"captured_vars": captured}
        )
        self.assertFalse(ok_ch)
        self.assertEqual(fk_ch, "state_checks.inventory_state.hangar_view_open")

        # Mutation: wallet debit differs from dialog broker fee by 2 cents
        post_bad_fee = dict(post_ok, wallet_state={"isk_balance": 109984699.98})
        ok_bf, fk_bf, _ = playtester.evaluate_scenario_checks(
            chk, pre, post_bad_fee, fr_ok, context={"captured_vars": captured}
        )
        self.assertFalse(ok_bf)
        self.assertEqual(fk_bf, "state_checks.wallet_isk")

        # Mutation: missing OnOwnOrdersChanged notification
        fr_no_notif = _exec_res(
            calls=[{"service": "marketProxy", "method": "PlaceMultiSellOrder", "status": "OK"}],
            scatters=["OnAccountChange", "OnItemChange"],
        )
        ok_nn, fk_nn, _ = playtester.evaluate_scenario_checks(
            chk, pre, post_ok, fr_no_notif, context={"captured_vars": captured}
        )
        self.assertFalse(ok_nn)
        self.assertEqual(fk_nn, "notification_received")

    def test_step3_modify_and_cooldown_refusal_positive_and_negative_mutations(self):
        # Step 3a: valid modify after advancing clock past 300s cooldown
        chk_mod = self.by_id["confirm_modify_order_lower_price"]["checks"]
        captured = {"step3_relist_fee": 4590.0}
        pre_mod = {
            "wallet_state": {"isk_balance": 109984700.0},
            "market_state": {"my_orders_ui": {"sell_by_type": {"40": {"price": 8500.0, "vol_remaining": 100}}}},
            "open_windows": [{"window_id": "marketOrders"}, {"window_id": "marketmodifyaction"}],
        }
        post_mod_ok = {
            "wallet_state": {"isk_balance": 109980110.0},
            "market_state": {"my_orders_ui": {"sell_by_type": {"40": {"price": 8200.0, "vol_remaining": 100}}}},
            "open_windows": [{"window_id": "marketOrders"}],
        }
        fr_mod_ok = _exec_res(
            calls=[{"service": "marketProxy", "method": "ModifyCharOrder", "status": "OK"}],
            scatters=["OnOwnOrdersChanged", "OnAccountChange"],
        )
        ok_m, fk_m, msg_m = playtester.evaluate_scenario_checks(
            chk_mod, pre_mod, post_mod_ok, fr_mod_ok, context={"captured_vars": captured}
        )
        self.assertTrue(ok_m, (fk_m, msg_m))

        # Mutation 3a: relist fee mismatch
        post_mod_bad_fee = dict(post_mod_ok, wallet_state={"isk_balance": 109980115.0})
        ok_mf, fk_mf, _ = playtester.evaluate_scenario_checks(
            chk_mod, pre_mod, post_mod_bad_fee, fr_mod_ok, context={"captured_vars": captured}
        )
        self.assertFalse(ok_mf)
        self.assertEqual(fk_mf, "state_checks.wallet_isk")

        # Step 3b: modifying again inside cooldown must be refused with client cooldown message
        chk_cd = self.by_id["confirm_modify_order_expect_cooldown_refusal"]["checks"]
        pre_cd = {
            "wallet_state": {"isk_balance": 109980110.0},
            "market_state": {"my_orders_ui": {"sell_by_type": {"40": {"price": 8200.0, "vol_remaining": 100}}}},
        }
        post_cd_ok = {
            "wallet_state": {"isk_balance": 109980110.0},
            "market_state": {"my_orders_ui": {"sell_by_type": {"40": {"price": 8200.0, "vol_remaining": 100}}}},
            "modals": [{
                "window_id": "modal",
                "msg_key": "OrderModificationCooldown",
                "message_text": "Orders cannot be modified within 5 minutes of creation or last modification.",
            }],
        }
        fr_cd_ok = _exec_res(
            calls=[{
                "service": "marketProxy",
                "method": "ModifyCharOrder",
                "status": "ERR",
                "error": "UserError('OrderModificationCooldown', {})",
            }],
            macho_exceptions=[{
                "service": "marketProxy",
                "method": "ModifyCharOrder",
                "status": "ERR",
                "error": "UserError('OrderModificationCooldown', {})",
            }],
        )
        ok_cd, fk_cd, msg_cd = playtester.evaluate_scenario_checks(chk_cd, pre_cd, post_cd_ok, fr_cd_ok)
        self.assertTrue(ok_cd, (fk_cd, msg_cd))

        # Mutation 3b-1: modify unexpectedly succeeded inside cooldown -> MUST FAIL
        fr_cd_unexpected_ok = _exec_res(
            calls=[{"service": "marketProxy", "method": "ModifyCharOrder", "status": "OK"}],
        )
        ok_c1, fk_c1, _ = playtester.evaluate_scenario_checks(chk_cd, pre_cd, post_cd_ok, fr_cd_unexpected_ok)
        self.assertFalse(ok_c1)
        self.assertEqual(fk_c1, "expect_error_reply")

        # Mutation 3b-2: server refused, but client showed NO cooldown modal -> MUST FAIL
        post_cd_no_modal = dict(post_cd_ok, modals=[])
        ok_c2, fk_c2, _ = playtester.evaluate_scenario_checks(chk_cd, pre_cd, post_cd_no_modal, fr_cd_ok)
        self.assertFalse(ok_c2)
        self.assertEqual(fk_c2, "expect_error_reply")

        # Mutation 3b-3: cooldown refusal PLUS unrelated RPC error -> MUST FAIL no_error_reply
        fr_cd_plus_other_err = _exec_res(
            calls=[
                {
                    "service": "marketProxy",
                    "method": "ModifyCharOrder",
                    "status": "ERR",
                    "error": "UserError('OrderModificationCooldown', {})",
                },
                {
                    "service": "account",
                    "method": "GetCashBalance",
                    "status": "ERR",
                    "error": "ServerException('UnexpectedFailure')",
                },
            ],
        )
        ok_c3, fk_c3, _ = playtester.evaluate_scenario_checks(chk_cd, pre_cd, post_cd_ok, fr_cd_plus_other_err)
        self.assertFalse(ok_c3)
        self.assertEqual(fk_c3, "no_error_reply")

        # Mutation 3b-4: cooldown refusal PLUS client Python exception -> MUST FAIL no_client_exception
        fr_cd_plus_exc = _exec_res(
            calls=fr_cd_ok["flight_recorder"]["macho_calls"],
            log_exceptions=[{"headline": "KeyError: 'cooldown'", "trace": "Traceback...\nKeyError: 'cooldown'"}],
        )
        ok_c4, fk_c4, _ = playtester.evaluate_scenario_checks(chk_cd, pre_cd, post_cd_ok, fr_cd_plus_exc)
        self.assertFalse(ok_c4)
        self.assertEqual(fk_c4, "no_client_exception")

        # Mutation 3b-5: cooldown refusal still debited wallet -> MUST FAIL state_checks.wallet_isk
        post_cd_debited = dict(post_cd_ok, wallet_state={"isk_balance": 109980010.0})
        ok_c5, fk_c5, _ = playtester.evaluate_scenario_checks(chk_cd, pre_cd, post_cd_debited, fr_cd_ok)
        self.assertFalse(ok_c5)
        self.assertEqual(fk_c5, "state_checks.wallet_isk")

    def test_step4_step5_step6_step7_and_whole_probe_totals_balance_mutations(self):
        # Step 4: Immediate sell crossing seeded buy order (100 * 7700 - 30492 = +739508)
        chk4 = self.by_id["confirm_immediate_sell_remaining_100"]["checks"]
        cap4 = {"step4_sale_gross": 770000.0, "step4_sales_tax": 30492.0}
        pre4 = {"wallet_state": {"isk_balance": 109980110.0}}
        # Include type 140 to prove numeric not_contains:40 does NOT substring-match 140!
        post4_ok = {
            "wallet_state": {"isk_balance": 110719618.0},
            "inventory_state": {"hangar_view_open": True, "hangar_view_type_ids": [34, 140, 3829]},
            "open_windows": [{"window_id": "StationItems"}],
        }
        fr4_ok = _exec_res(
            calls=[{"service": "marketProxy", "method": "PlaceMultiSellOrder", "status": "OK"}],
            scatters=["OnAccountChange", "OnItemChange"],
        )
        ok4, fk4, msg4 = playtester.evaluate_scenario_checks(chk4, pre4, post4_ok, fr4_ok, context={"captured_vars": cap4})
        self.assertTrue(ok4, (fk4, msg4))

        # Mutation 4a: wallet did not subtract sales tax
        ok4_tax, fk4_tax, _ = playtester.evaluate_scenario_checks(
            chk4, pre4, dict(post4_ok, wallet_state={"isk_balance": 110750110.0}), fr4_ok, context={"captured_vars": cap4}
        )
        self.assertFalse(ok4_tax)
        self.assertEqual(fk4_tax, "state_checks.wallet_isk")

        # Mutation 4b: type 40 still present in hangar view
        ok4_h, fk4_h, _ = playtester.evaluate_scenario_checks(
            chk4,
            pre4,
            dict(post4_ok, inventory_state={"hangar_view_open": True, "hangar_view_type_ids": [34, 40, 3829]}),
            fr4_ok,
            context={"captured_vars": cap4},
        )
        self.assertFalse(ok4_h)
        self.assertEqual(fk4_h, "state_checks.inventory_state.hangar_view_type_ids")

        # Step 5: Cancel first order returns 100 units to hangar view and clears My Orders
        chk5 = self.by_id["confirm_cancel_order"]["checks"]
        pre5 = {"wallet_state": {"isk_balance": 110719618.0}}
        post5_ok = {
            "wallet_state": {"isk_balance": 110719618.0},
            "market_state": {"my_orders_ui": {"sell_count": 0, "sell_type_ids": []}},
            "inventory_state": {"hangar_view_open": True, "hangar_view_quantities": {"40": 100, "3829": 1}},
            "modals": [],
        }
        fr5_ok = _exec_res(
            calls=[{"service": "marketProxy", "method": "CancelCharOrder", "status": "OK"}],
            scatters=["OnOwnOrdersChanged", "OnItemChange"],
        )
        ok5, fk5, msg5 = playtester.evaluate_scenario_checks(chk5, pre5, post5_ok, fr5_ok)
        self.assertTrue(ok5, (fk5, msg5))

        # Mutation 5: order still listed in My Orders
        post5_still = dict(post5_ok, market_state={"my_orders_ui": {"sell_count": 1, "sell_type_ids": [40]}})
        ok5_b, fk5_b, _ = playtester.evaluate_scenario_checks(chk5, pre5, post5_still, fr5_ok)
        self.assertFalse(ok5_b)
        self.assertEqual(fk5_b, "state_checks.market_state.my_orders_ui.sell_count")

        # Step 6: Multibuy two items (Nocxium 10 + Zydrine 5 = 16282.00 ISK)
        chk6 = self.by_id["confirm_multibuy_purchase"]["checks"]
        cap6 = {"step6_multibuy_total": 16282.0}
        pre6 = {"wallet_state": {"isk_balance": 110719618.0}}
        post6_ok = {
            "wallet_state": {"isk_balance": 110703336.0},
            "inventory_state": {
                "hangar_view_open": True,
                "hangar_view_quantities": {"40": 100, "38": 10, "39": 5, "3829": 1},
            },
        }
        fr6_ok = _exec_res(
            calls=[{"service": "marketProxy", "method": "BuyMultipleItems", "status": "OK"}],
            scatters=["OnAccountChange", "OnItemChange"],
        )
        ok6, fk6, msg6 = playtester.evaluate_scenario_checks(chk6, pre6, post6_ok, fr6_ok, context={"captured_vars": cap6})
        self.assertTrue(ok6, (fk6, msg6))

        # Mutation 6a: second item (39) missing from hangar
        post6_miss = dict(
            post6_ok,
            inventory_state={"hangar_view_open": True, "hangar_view_quantities": {"40": 100, "38": 10, "3829": 1}},
        )
        ok6_m, fk6_m, _ = playtester.evaluate_scenario_checks(chk6, pre6, post6_miss, fr6_ok, context={"captured_vars": cap6})
        self.assertFalse(ok6_m)
        self.assertEqual(fk6_m, "state_checks.inventory_state.hangar_view_quantities.39")

        # Step 7: Wallet journal missing sales tax fails closed
        chk7_j = self.by_id["open_wallet_journal_tab"]["checks"]
        post7_no_tax = {
            "open_windows": [{"window_id": "walletWindow", "populated_count": 3, "has_loading": False, "has_error": False}],
            "wallet_state": {"ui_journal_count": 3, "ui_journal_has_sales_tax": False, "ui_journal_has_broker_fee": True},
        }
        fr7_j = _exec_res(calls=[{"service": "account", "method": "GetTransactions", "status": "OK"}])
        ok7_j, fk7_j, _ = playtester.evaluate_scenario_checks(chk7_j, {}, post7_no_tax, fr7_j)
        self.assertFalse(ok7_j)
        self.assertEqual(fk7_j, "state_checks.wallet_state.ui_journal_has_sales_tax")

        # Step 8: Whole-probe totals balance to the cent!
        chk8 = self.by_id["verify_probe_wallet_totals_balance"]["checks"]
        cap_all = {
            "probe_start_wallet": 110000000.0,
            "step1_broker_fee": 15300.0,
            "step3_relist_fee": 4590.0,
            "step4_sale_gross": 770000.0,
            "step4_sales_tax": 30492.0,
            "step6_multibuy_total": 16282.0,
        }
        # 110000000 + 770000 - 16282 - 15300 - 4590 - 30492 = 110703336.00
        post8_ok = {
            "wallet_state": {"isk_balance": 110703336.0},
            "inventory_state": {
                "hangar_view_open": True,
                "hangar_view_quantities": {"40": 100, "38": 10, "39": 5, "3829": 1},
            },
            "modals": [],
        }
        ok8, fk8, msg8 = playtester.evaluate_scenario_checks(chk8, {}, post8_ok, _exec_res(), context={"captured_vars": cap_all})
        self.assertTrue(ok8, (fk8, msg8))

        # Mutation 8a: total balance off by 2 cents -> MUST FAIL
        post8_drift = dict(post8_ok, wallet_state={"isk_balance": 110703335.98})
        ok8_d, fk8_d, _ = playtester.evaluate_scenario_checks(chk8, {}, post8_drift, _exec_res(), context={"captured_vars": cap_all})
        self.assertFalse(ok8_d)
        self.assertEqual(fk8_d, "state_checks.wallet_isk")

        # Mutation 8b: missing captured variable -> MUST FAIL CLOSED
        cap_missing = dict(cap_all)
        cap_missing.pop("step3_relist_fee")
        ok8_m, fk8_m, _ = playtester.evaluate_scenario_checks(chk8, {}, post8_ok, _exec_res(), context={"captured_vars": cap_missing})
        self.assertFalse(ok8_m)
        self.assertEqual(fk8_m, "state_checks.wallet_isk")

    def test_expect_error_reply_modal_scope_params_and_action_ok_false(self):
        # P1-OWN-2: Verify `_find_matching_error_modal` ignores stale session-wide `recent_modal_messages`,
        # matches `params` in step-scoped `flight_recorder.modals_opened` (real `CustomInfo` shape),
        # rejects generic unrelated "modify" modals, and handles `action_ok=False` fail-closed.
        chk_cd = self.by_id["confirm_modify_order_expect_cooldown_refusal"]["checks"]
        pre_cd = {
            "wallet_state": {"isk_balance": 109980110.0},
            "market_state": {"my_orders_ui": {"sell_by_type": {"40": {"price": 8200.0, "vol_remaining": 100}}}},
        }
        err_call = {
            "service": "marketProxy",
            "method": "ModifyCharOrder",
            "status": "ERR",
            "error": "UserError('OrderModificationCooldown', {})",
        }

        # Negative 1: Stale `recent_modal_messages` (top-level and nested under `ui`) MUST NOT satisfy require_modal.
        post_stale_only = {
            "wallet_state": {"isk_balance": 109980110.0},
            "market_state": {"my_orders_ui": {"sell_by_type": {"40": {"price": 8200.0, "vol_remaining": 100}}}},
            "modals": [],
            "recent_modal_messages": [
                {"ts": 1.0, "msg_key": "OrderModificationCooldown", "params": "{'info': 'cooldown 5 minutes'}"}
            ],
            "ui": {
                "modals": [],
                "recent_modal_messages": [
                    {"ts": 1.0, "msg_key": "OrderModificationCooldown", "params": "{'info': 'cooldown 5 minutes'}"}
                ],
            },
        }
        fr_no_step_modal = _exec_res(calls=[err_call], macho_exceptions=[err_call], modals_opened=[])
        ok_stale, fk_stale, _ = playtester.evaluate_scenario_checks(chk_cd, pre_cd, post_stale_only, fr_no_step_modal)
        self.assertFalse(ok_stale, "Stale recent_modal_messages must NOT satisfy expect_error_reply require_modal")
        self.assertEqual(fk_stale, "expect_error_reply")

        # Negative 2: Unrelated modal containing only the generic word "modify" MUST NOT satisfy Step 3b.
        post_unrelated_modify = {
            "wallet_state": {"isk_balance": 109980110.0},
            "market_state": {"my_orders_ui": {"sell_by_type": {"40": {"price": 8200.0, "vol_remaining": 100}}}},
            "modals": [{"window_id": "modal", "msg_key": "CustomInfo", "message_text": "Unable to modify fitting now."}],
        }
        ok_unrel, fk_unrel, _ = playtester.evaluate_scenario_checks(chk_cd, pre_cd, post_unrelated_modify, fr_no_step_modal)
        self.assertFalse(ok_unrel, "Generic unrelated 'modify' modal must NOT satisfy Step 3b")
        self.assertEqual(fk_unrel, "expect_error_reply")

        # Positive 1: Real `_wrap_message_owner` record in step-scoped `modals_opened` with `msg_key="CustomInfo"`
        # and cooldown payload inside `params` MUST PASS!
        post_empty_modals = {
            "wallet_state": {"isk_balance": 109980110.0},
            "market_state": {"my_orders_ui": {"sell_by_type": {"40": {"price": 8200.0, "vol_remaining": 100}}}},
            "modals": [],
        }
        fr_custom_info_params = _exec_res(
            calls=[err_call],
            macho_exceptions=[err_call],
            modals_opened=[{
                "ts": 42.1,
                "msg_key": "CustomInfo",
                "params": "{'info': 'OrderModificationCooldown: Orders cannot be modified within 5 minutes'}",
            }],
        )
        ok_params, fk_params, msg_params = playtester.evaluate_scenario_checks(
            chk_cd, pre_cd, post_empty_modals, fr_custom_info_params
        )
        self.assertTrue(ok_params, (fk_params, msg_params))

        # Positive 2: `action_ok=False` caused by the expected cooldown error passes when error & modal match.
        fr_act_false_ok = _exec_res(
            action_ok=False,
            action_error="UserError('OrderModificationCooldown', {'info': '5 minutes'})",
            calls=[err_call],
            macho_exceptions=[err_call],
            modals_opened=fr_custom_info_params["flight_recorder"]["modals_opened"],
        )
        ok_af, fk_af, msg_af = playtester.evaluate_scenario_checks(chk_cd, pre_cd, post_empty_modals, fr_act_false_ok)
        self.assertTrue(ok_af, (fk_af, msg_af))

        # Negative 3: `action_ok=False` caused by widget-not-found MUST FAIL CLOSED even with expect_error_reply.
        fr_act_false_missing = _exec_res(
            action_ok=False,
            action_error="Widget 'OK' not found",
            calls=[err_call],
            modals_opened=fr_custom_info_params["flight_recorder"]["modals_opened"],
        )
        ok_af_bad, fk_af_bad, _ = playtester.evaluate_scenario_checks(chk_cd, pre_cd, post_empty_modals, fr_act_false_missing)
        self.assertFalse(ok_af_bad)
        self.assertEqual(fk_af_bad, "no_error_reply")

        # Positive 3 & Negative 4: rpc-only `expect_error_reply` (without `error_contains`) with `action_ok=False`.
        rpc_only_chk = {"expect_error_reply": {"rpc": "marketProxy.ModifyCharOrder"}, "no_error_reply": True}
        fr_rpc_only_ok = _exec_res(
            action_ok=False,
            action_error="RPC marketProxy.ModifyCharOrder returned UserError",
            calls=[err_call],
        )
        ok_ro, fk_ro, msg_ro = playtester.evaluate_scenario_checks(rpc_only_chk, pre_cd, post_empty_modals, fr_rpc_only_ok)
        self.assertTrue(ok_ro, (fk_ro, msg_ro))

        fr_rpc_only_widget_missing = _exec_res(
            action_ok=False,
            action_error="Widget 'OK' not found",
            calls=[err_call],
        )
        ok_ro_bad, fk_ro_bad, _ = playtester.evaluate_scenario_checks(
            rpc_only_chk, pre_cd, post_empty_modals, fr_rpc_only_widget_missing
        )
        self.assertFalse(ok_ro_bad)
        self.assertEqual(fk_ro_bad, "no_error_reply")

    def test_value_rule_rejects_nan_inf_and_invalid_tolerance_fail_closed(self):
        # P1-OWN-4: Every numeric operator in `_evaluate_value_rule` must fail closed on NaN, +/-inf,
        # and negative/non-finite/non-numeric tolerance.
        nan = float("nan")
        inf = float("inf")
        ninf = float("-inf")
        bad_cases = [
            ("equals_nan_post", 0.0, nan, {"equals": 100.0}, None),
            ("equals_inf_post", 0.0, inf, {"equals": 100.0}, None),
            ("equals_nan_exp", 0.0, 100.0, {"equals": nan}, None),
            ("equals_neg_tol", 0.0, 100.0, {"equals": 100.0, "tolerance": -0.01}, None),
            ("equals_nan_tol", 0.0, 100.0, {"equals": 100.0, "tolerance": nan}, None),
            ("equals_str_tol", 0.0, 100.0, {"equals": 100.0, "tolerance": "0.01"}, None),
            ("equals_bool_tol", 0.0, 100.0, {"equals": 100.0, "tolerance": True}, None),
            ("equals_var_nan_post", 0.0, nan, {"equals_var": "v"}, {"v": 100.0}),
            ("equals_var_inf_post", 0.0, ninf, {"equals_var": "v"}, {"v": 100.0}),
            ("equals_var_nan_var", 0.0, 100.0, {"equals_var": "v"}, {"v": nan}),
            ("equals_var_inf_var", 0.0, 100.0, {"equals_var": "v"}, {"v": inf}),
            ("equals_var_neg_tol", 0.0, 100.0, {"equals_var": "v", "tolerance": -1.0}, {"v": 100.0}),
            ("equals_var_nan_tol", 0.0, 100.0, {"equals_var": "v", "tolerance": nan}, {"v": 100.0}),
            ("equals_var_str_tol", 0.0, 100.0, {"equals_var": "v", "tolerance": "bad"}, {"v": 100.0}),
            ("min_nan_post", 0.0, nan, {"min": 10.0}, None),
            ("min_inf_post", 0.0, inf, {"min": 10.0}, None),
            ("min_nan_bound", 0.0, 10.0, {"min": nan}, None),
            ("max_nan_post", 0.0, nan, {"max": 10.0}, None),
            ("max_ninf_post", 0.0, ninf, {"max": 10.0}, None),
            ("max_nan_bound", 0.0, 10.0, {"max": nan}, None),
            ("increased_bool_nan", 10.0, nan, {"increased": True}, None),
            ("increased_num_nan", 10.0, nan, {"increased": 5.0}, None),
            ("increased_num_inf", 10.0, inf, {"increased": 5.0}, None),
            ("decreased_bool_nan", 10.0, nan, {"decreased": True}, None),
            ("decreased_num_nan", 10.0, nan, {"decreased": 5.0}, None),
            ("decreased_pre_nan", nan, 5.0, {"decreased": 5.0}, None),
            ("delta_nan_post", 10.0, nan, {"delta": 0.0}, None),
            ("delta_neg_tol", 10.0, 10.0, {"delta": 0.0, "tolerance": -0.01}, None),
            ("delta_terms_nan_post", 10.0, nan, {"delta_terms": [{"var": "fee", "sign": -1}]}, {"fee": 5.0}),
            ("delta_terms_nan_var", 10.0, 5.0, {"delta_terms": [{"var": "fee", "sign": -1}]}, {"fee": nan}),
            ("delta_terms_neg_tol", 10.0, 5.0, {"delta_terms": [{"var": "fee", "sign": -1}], "tolerance": -0.01}, {"fee": 5.0}),
            ("delta_terms_nan_tol", 10.0, 5.0, {"delta_terms": [{"var": "fee", "sign": -1}], "tolerance": nan}, {"fee": 5.0}),
            ("delta_terms_str_tol", 10.0, 5.0, {"delta_terms": [{"var": "fee", "sign": -1}], "tolerance": "0.01"}, {"fee": 5.0}),
        ]
        for case_name, pre_v, post_v, rule, cap in bad_cases:
            err = playtester._evaluate_value_rule(case_name, pre_v, post_v, rule, captured_vars=cap)
            self.assertIsNotNone(err, f"Case {case_name!r} MUST fail closed, but returned None")

        # Valid finite sanity checks still pass cleanly (including tolerance=0.0).
        self.assertIsNone(playtester._evaluate_value_rule("ok_eq", 0.0, 100.0, {"equals": 100.0, "tolerance": 0.0}))
        self.assertIsNone(
            playtester._evaluate_value_rule("ok_eqv", 0.0, 100.005, {"equals_var": "v", "tolerance": 0.01}, {"v": 100.0})
        )
        self.assertIsNone(
            playtester._evaluate_value_rule(
                "ok_dt", 100.0, 95.0, {"delta_terms": [{"var": "fee", "sign": -1}], "tolerance": 0.01}, {"fee": 5.0}
            )
        )


class _MockMarketProbeBridge:
    """Stateful deterministic in-client RPC mock replaying all 43 steps of #1205."""

    def __init__(self, *, stale_hangar_after_sell: bool = False):
        self.stale_hangar_after_sell = stale_hangar_after_sell
        self.wallet = 100000000.0
        self.hangar_view_open = False
        self.hangar_qty = {}
        self.open_windows = []
        self.modals = []
        self.context_menu = []
        self.sell_dialog = {"open": False}
        self.modify_dialog = {"open": False}
        self.multibuy_dialog = {"open": False}
        self.orders_open = False
        self.sell_order = None
        self.cooldown_elapsed = False
        self.clipboard = ""
        self.price_history_ui = {"open": False, "type_id": None, "has_graph": False, "data_point_count": 0}
        self.wallet_ui = {
            "ui_open": False,
            "ui_market_transactions_count": 0,
            "ui_market_transaction_type_ids": [],
            "ui_market_transactions": [],
            "ui_journal_count": 0,
            "ui_journal_entry_types": [],
            "ui_journal_has_sales_tax": False,
            "ui_journal_has_broker_fee": False,
        }
        self.sell_price = 8500.0
        self.sell_qty = 100
        self.sell_duration = 90
        self.modify_new_price = 8500.0
        self.market_tx_types = []
        self.journal_has_tax = False
        self.journal_has_broker = False

    def _state(self):
        sell_orders = [dict(self.sell_order)] if self.sell_order else []
        sell_by_type = {}
        if self.sell_order:
            sell_by_type["40"] = {
                "count": 1,
                "price": self.sell_order["price"],
                "vol_remaining": self.sell_order["vol_remaining"],
                "order_id": self.sell_order["order_id"],
            }
        hq = {str(k): int(v) for k, v in self.hangar_qty.items() if int(v) > 0}
        return {
            "session": {"charid": 90000001, "stationid": 60003760, "solarsystemid2": 30000142},
            "active_view": "hangar",
            "wallet_state": dict({"isk_balance": round(self.wallet, 2)}, **self.wallet_ui),
            "inventory_state": {
                "hangar_view_open": self.hangar_view_open,
                "hangar_view_window_id": "StationItems" if self.hangar_view_open else None,
                "hangar_view_item_count": len(hq),
                "hangar_view_quantities": hq,
                "hangar_view_type_ids": sorted(int(k) for k in hq.keys()),
                "hangar_item_quantities": dict(hq),
            },
            "market_state": {
                "char_orders_count": len(sell_orders),
                "sell_dialog": dict(self.sell_dialog),
                "modify_dialog": dict(self.modify_dialog),
                "multibuy_dialog": dict(self.multibuy_dialog),
                "my_orders_ui": {
                    "open": self.orders_open,
                    "sell_count": len(sell_orders),
                    "buy_count": 0,
                    "total_count": len(sell_orders),
                    "sell_orders": sell_orders,
                    "buy_orders": [],
                    "sell_by_type": sell_by_type,
                    "buy_by_type": {},
                    "sell_type_ids": sorted(int(k) for k in sell_by_type.keys()),
                    "buy_type_ids": [],
                },
                "price_history_ui": dict(self.price_history_ui),
            },
            "open_windows": list(self.open_windows),
            "modals": list(self.modals),
            "context_menu": list(self.context_menu),
            "ui": {"open_windows": list(self.open_windows), "modals": list(self.modals), "context_menu": list(self.context_menu)},
        }

    def _ensure_win(self, wid, cls_name=None):
        if not any(w.get("window_id") == wid for w in self.open_windows):
            self.open_windows.append({
                "window_id": wid,
                "name": wid,
                "cls": cls_name or wid,
                "populated_count": 5,
                "has_loading": False,
                "has_error": False,
                "sample_texts": ["Megacyte", "ISK"],
            })

    def _close_win(self, wid):
        self.open_windows = [w for w in self.open_windows if w.get("window_id") != wid]

    def handle_gm(self, act, act_type):
        if act_type in ("slash_command", "run_slash"):
            cmd = str(act.get("command") or "")
            if cmd == "/giveitem 90000001 40 200":
                self.hangar_qty[40] = self.hangar_qty.get(40, 0) + 200
            elif cmd == "/giveitem 90000001 3829 1":
                self.hangar_qty[3829] = self.hangar_qty.get(3829, 0) + 1
            elif cmd == "/giveisk 90000001 10000000":
                self.wallet += 10000000.0
        elif act_type == "advance_server_time":
            self.cooldown_elapsed = True
        return _exec_res()

    def call(self, method, params=None, timeout=15.0):
        if method == "get_state":
            return self._state()
        if method == "get_flight_recorder":
            return {"macho_calls": []}
        if method != "execute_action":
            return {"ok": True}

        act = dict((params or {}).get("action") or {})
        atype = act.get("type")
        tgt = str(act.get("target") or "")
        calls = []
        scatters = []
        macho_excs = []
        self.context_menu = []

        if atype == "open_window":
            if tgt == "itemhangar":
                self.hangar_view_open = True
                self._ensure_win("StationItems", "Inventory")
            elif tgt == "market":
                self._ensure_win("market", "RegionalMarket")
            elif tgt == "marketorders":
                self.orders_open = True
                self._ensure_win("marketOrders", "MarketOrdersWnd")
                calls.append({"service": "marketProxy", "method": "GetCharOrders", "status": "OK"})
            elif tgt == "multibuy":
                self._ensure_win("MultiBuy", "MultiBuy")
                self.multibuy_dialog = {"open": True, "window_id": "MultiBuy", "item_count": 0, "type_ids": [], "total_isk": None, "items": []}
            elif tgt == "wallet":
                self._ensure_win("walletWindow", "WalletWindow")
                self.wallet_ui["ui_open"] = True
        elif atype == "set_clipboard":
            self.clipboard = str(act.get("text") or "")
        elif atype == "type_text":
            txt = str(act.get("text") or "")
            if tgt == "priceEdit":
                self.sell_price = float(txt)
                self._refresh_sell_dialog()
            elif tgt == "qtyEdit":
                self.sell_qty = int(txt)
                self._refresh_sell_dialog()
            elif tgt == "price" and self.modify_dialog.get("open"):
                self.modify_new_price = float(txt)
                self.modify_dialog["new_price"] = self.modify_new_price
                self.modify_dialog["relist_fee_isk"] = 4590.0
            elif tgt == "searchField":
                self._ensure_win("market", "RegionalMarket")
        elif atype == "click_widget":
            if tgt == "ItemEntry_40" and act.get("right_click"):
                self.context_menu = [{"label": "Sell This Item"}]
            elif tgt == "context_menu_Sell This Item":
                self._ensure_win("SellItems", "SellItems")
                self.sell_qty = self.hangar_qty.get(40, 100)
                self._refresh_sell_dialog()
            elif tgt == "3 Months":
                self.sell_duration = 90
                self._refresh_sell_dialog()
            elif tgt == "Immediate":
                self.sell_duration = 0
                self.sell_price = 7700.0
                self._refresh_sell_dialog()
            elif tgt == "confirm_sell_button":
                if self.sell_dialog.get("open"):
                    self._close_win("SellItems")
                    calls.append({"service": "marketProxy", "method": "PlaceMultiSellOrder", "status": "OK"})
                    if self.sell_duration == 90:
                        self.wallet -= 15300.0
                        if not self.stale_hangar_after_sell:
                            self.hangar_qty[40] -= 100
                        self.sell_order = {"order_id": 88001, "type_id": 40, "price": self.sell_price, "vol_remaining": 100}
                        self.cooldown_elapsed = False
                        self.journal_has_broker = True
                        scatters.extend(["OnOwnOrdersChanged", "OnAccountChange", "OnItemChange"])
                    else:
                        self.wallet += (770000.0 - 30492.0)
                        self.hangar_qty[40] -= 100
                        self.market_tx_types.append(40)
                        self.journal_has_tax = True
                        scatters.extend(["OnAccountChange", "OnItemChange"])
                    self.sell_dialog = {"open": False}
                elif self.multibuy_dialog.get("open"):
                    calls.append({"service": "marketProxy", "method": "BuyMultipleItems", "status": "OK"})
                    self.wallet -= 16282.0
                    self.hangar_qty[38] = self.hangar_qty.get(38, 0) + 10
                    self.hangar_qty[39] = self.hangar_qty.get(39, 0) + 5
                    self.market_tx_types.extend([38, 39])
                    scatters.extend(["OnAccountChange", "OnItemChange"])
                    self.multibuy_dialog = {"open": False}
                    self._close_win("MultiBuy")
            elif tgt.startswith("marketOrders/") and tgt.endswith("entry_0") and "sellscroll" in tgt and act.get("right_click"):
                self.context_menu = [{"label": "Modify Order"}, {"label": "Cancel Order"}]
            elif tgt == "context_menu_Modify Order":
                self._ensure_win("marketmodifyaction", "MarketActionWindow")
                self.modify_dialog = {
                    "open": True,
                    "window_id": "marketmodifyaction",
                    "order_id": 88001,
                    "type_id": 40,
                    "old_price": self.sell_order["price"],
                    "new_price": self.sell_order["price"],
                    "vol_remaining": 100,
                    "relist_fee_isk": 4590.0,
                }
            elif tgt == "OK" and self.modify_dialog.get("open"):
                self._close_win("marketmodifyaction")
                self.modify_dialog = {"open": False}
                if self.cooldown_elapsed:
                    calls.append({"service": "marketProxy", "method": "ModifyCharOrder", "status": "OK"})
                    scatters.extend(["OnOwnOrdersChanged", "OnAccountChange"])
                    self.wallet -= 4590.0
                    self.sell_order["price"] = self.modify_new_price
                    self.cooldown_elapsed = False
                else:
                    err = {
                        "service": "marketProxy",
                        "method": "ModifyCharOrder",
                        "status": "ERR",
                        "error": "UserError('OrderModificationCooldown', {})",
                    }
                    calls.append(err)
                    macho_excs.append(err)
                    self.modals = [{
                        "window_id": "modal",
                        "msg_key": "OrderModificationCooldown",
                        "message_text": "Orders cannot be modified within 5 minutes of creation or last modification.",
                    }]
            elif tgt == "ok_dialog_button":
                self.modals = []
            elif tgt == "context_menu_Cancel Order":
                self.modals = [{"window_id": "modal", "msg_key": "CancelMarketOrder", "message_text": "Cancel order?"}]
            elif tgt == "yes_dialog_button":
                self.modals = []
                calls.append({"service": "marketProxy", "method": "CancelCharOrder", "status": "OK"})
                scatters.extend(["OnOwnOrdersChanged", "OnItemChange"])
                self.hangar_qty[40] = self.hangar_qty.get(40, 0) + 100
                self.sell_order = None
            elif tgt == "importMenu" and self.multibuy_dialog.get("open"):
                self.multibuy_dialog = {
                    "open": True,
                    "window_id": "MultiBuy",
                    "item_count": 2,
                    "type_ids": [38, 39],
                    "total_isk": 16282.0,
                    "items": [
                        {"type_id": 38, "quantity": 10, "price": 542.7, "line_total_isk": 5427.0},
                        {"type_id": 39, "quantity": 5, "price": 2171.0, "line_total_isk": 10855.0},
                    ],
                }
            elif tgt == "IskPanelTab_marketTransactions":
                calls.append({"service": "marketProxy", "method": "CharGetTransactions", "status": "OK"})
                self.wallet_ui["ui_market_transactions_count"] = len(self.market_tx_types)
                self.wallet_ui["ui_market_transaction_type_ids"] = sorted(set(self.market_tx_types))
            elif tgt == "IskPanelTab_transactions":
                calls.append({"service": "account", "method": "GetTransactions", "status": "OK"})
                self.wallet_ui["ui_journal_count"] = 4
                self.wallet_ui["ui_journal_has_sales_tax"] = self.journal_has_tax
                self.wallet_ui["ui_journal_has_broker_fee"] = self.journal_has_broker
            elif tgt == "Price History":
                calls.append({"service": "marketProxy", "method": "GetOldPriceHistory", "status": "OK"})
                calls.append({"service": "marketProxy", "method": "GetNewPriceHistory", "status": "OK"})
                self.price_history_ui = {"open": True, "type_id": 40, "has_graph": True, "data_point_count": 2}

        res = _exec_res(calls=calls, scatters=scatters, macho_exceptions=macho_excs)
        res["post_state"] = self._state()
        return res

    def _refresh_sell_dialog(self):
        if self.sell_duration == 90:
            self.sell_dialog = {
                "open": True,
                "window_id": "SellItems",
                "duration": 90,
                "broker_fee_isk": 15300.0,
                "sales_tax_isk": 33660.0,
                "gross_isk": round(self.sell_price * self.sell_qty, 2),
                "total_quantity": self.sell_qty,
                "first_price": self.sell_price,
            }
        else:
            self.sell_dialog = {
                "open": True,
                "window_id": "SellItems",
                "duration": 0,
                "broker_fee_isk": 0.0,
                "sales_tax_isk": 30492.0,
                "gross_isk": 770000.0,
                "total_quantity": self.sell_qty,
                "first_price": 7700.0,
            }


class TestMarketProbeEndToEndScenarioRunnerReplay(unittest.TestCase):
    def _run_mocked_probe(self, *, stale_hangar_after_sell: bool = False):
        loaded = playtester.load_scenario_file(PROBE_SCENARIO_PATH)
        bridge = _MockMarketProbeBridge(stale_hangar_after_sell=stale_hangar_after_sell)
        with tempfile.TemporaryDirectory() as td:
            out_dir = Path(td) / "out"
            args = playtester.parse_args(["--scenario", str(PROBE_SCENARIO_PATH), "--out", str(out_dir)])
            runner = playtester.ScenarioRunner(args, scenario_paths=[PROBE_SCENARIO_PATH], out_dir=out_dir)
            runner.rpc = bridge
            runner.world_db_path = Path(td) / "nonexistent_world.sqlite"
            with mock.patch.object(runner, "start_server", return_value=True), \
                 mock.patch.object(runner, "stop_server", return_value=None), \
                 mock.patch.object(runner, "start_client", return_value=True), \
                 mock.patch.object(runner, "stop_client", return_value=None), \
                 mock.patch.object(runner, "_capture_failure_screenshot", return_value=None), \
                 mock.patch.object(
                     runner,
                     "_execute_gm_or_time_control_via_bridge",
                     side_effect=lambda act, act_type, _cid: bridge.handle_gm(act, act_type),
                 ):
                runner._last_boot_result = {"state": bridge._state(), "flight_recorder": {"macho_calls": []}}
                entry, _meta = runner.run_single_scenario(loaded)
                return entry

    def test_full_43_step_probe_passes_and_balances_to_the_cent(self):
        entry = self._run_mocked_probe(stale_hangar_after_sell=False)
        self.assertTrue(entry["passed"], entry.get("failure"))
        self.assertEqual(entry["ui_steps_passed"], 43)
        self.assertEqual(entry["ui_steps_total"], 43)
        self.assertEqual(entry["captured_vars"]["probe_start_wallet"], 110000000.0)
        self.assertEqual(entry["captured_vars"]["start_mineral_hangar_qty"], 200)
        self.assertEqual(entry["captured_vars"]["step1_broker_fee"], 15300.0)
        self.assertEqual(entry["captured_vars"]["step3_relist_fee"], 4590.0)
        self.assertEqual(entry["captured_vars"]["step4_sale_gross"], 770000.0)
        self.assertEqual(entry["captured_vars"]["step4_sales_tax"], 30492.0)
        self.assertEqual(entry["captured_vars"]["step6_multibuy_total"], 16282.0)

    def test_end_to_end_replay_fails_closed_if_hangar_view_stale_after_step1(self):
        # Shorten confirm_sell_order_90d wait_until timeout in-memory so the negative test finishes fast.
        loaded = playtester.load_scenario_file(PROBE_SCENARIO_PATH)
        for st in loaded["steps"]:
            if st["id"] == "confirm_sell_order_90d" and isinstance(st.get("wait_until"), dict):
                st["wait_until"] = dict(st["wait_until"], timeout_ms=200, poll_interval_ms=250)
        bridge = _MockMarketProbeBridge(stale_hangar_after_sell=True)
        with tempfile.TemporaryDirectory() as td:
            out_dir = Path(td) / "out_stale"
            args = playtester.parse_args(["--scenario", str(PROBE_SCENARIO_PATH), "--out", str(out_dir)])
            runner = playtester.ScenarioRunner(args, scenario_paths=[PROBE_SCENARIO_PATH], out_dir=out_dir)
            runner.rpc = bridge
            runner.world_db_path = Path(td) / "nonexistent_world.sqlite"
            with mock.patch.object(runner, "start_server", return_value=True), \
                 mock.patch.object(runner, "stop_server", return_value=None), \
                 mock.patch.object(runner, "start_client", return_value=True), \
                 mock.patch.object(runner, "stop_client", return_value=None), \
                 mock.patch.object(runner, "_capture_failure_screenshot", return_value=None), \
                 mock.patch.object(
                     runner,
                     "_execute_gm_or_time_control_via_bridge",
                     side_effect=lambda act, act_type, _cid: bridge.handle_gm(act, act_type),
                 ):
                runner._last_boot_result = {"state": bridge._state(), "flight_recorder": {"macho_calls": []}}
                entry, _meta = runner.run_single_scenario(loaded)
        self.assertFalse(entry["passed"])
        self.assertEqual(entry["failure"]["step_id"], "confirm_sell_order_90d")
        self.assertIn("hangar_view_quantities.40", entry["failure"]["reason"])

    def test_required_capture_missing_and_equals_var_fail_closed(self):
        # Required capture missing from post_state must fail closed in ScenarioRunner
        scen = playtester.validate_scenario({
            "id": "missing_capture_probe",
            "steps": [{
                "id": "capture_fee",
                "action": {"type": "wait", "wait_ms": 10},
                "capture": {"broker_fee": "market_state.sell_dialog.broker_fee_isk"},
            }],
        })
        bridge = _MockMarketProbeBridge()
        with tempfile.TemporaryDirectory() as td:
            out_dir = Path(td) / "out_cap"
            args = playtester.parse_args(["--scenario", str(PROBE_SCENARIO_PATH), "--out", str(out_dir)])
            runner = playtester.ScenarioRunner(args, scenario_paths=[PROBE_SCENARIO_PATH], out_dir=out_dir)
            runner.rpc = bridge
            runner.world_db_path = Path(td) / "nonexistent_world.sqlite"
            with mock.patch.object(runner, "start_server", return_value=True), \
                 mock.patch.object(runner, "stop_server", return_value=None), \
                 mock.patch.object(runner, "start_client", return_value=True), \
                 mock.patch.object(runner, "stop_client", return_value=None), \
                 mock.patch.object(runner, "_capture_failure_screenshot", return_value=None):
                runner._last_boot_result = {"state": bridge._state(), "flight_recorder": {"macho_calls": []}}
                entry, _meta = runner.run_single_scenario(scen)
        self.assertFalse(entry["passed"])
        self.assertEqual(entry["failure"]["failed_check"], "capture.broker_fee")

        # equals_var positive & negative checks
        eq_chk = {"state_checks": [{"field": "wallet_isk", "equals_var": "expected_bal", "tolerance": 0.01}]}
        ok_eq, _, _ = playtester.evaluate_scenario_checks(
            eq_chk, {}, {"wallet_state": {"isk_balance": 100.0}}, _exec_res(), context={"captured_vars": {"expected_bal": 100.0}}
        )
        self.assertTrue(ok_eq)
        ok_neq, fk_neq, _ = playtester.evaluate_scenario_checks(
            eq_chk, {}, {"wallet_state": {"isk_balance": 100.05}}, _exec_res(), context={"captured_vars": {"expected_bal": 100.0}}
        )
        self.assertFalse(ok_neq)
        self.assertEqual(fk_neq, "state_checks.wallet_isk")


class TestMarketProbePythonSyntaxCompatibility(unittest.TestCase):
    def test_inclient_modules_are_strictly_python27_ast_compatible(self):
        forbidden = (
            ast.JoinedStr,
            ast.FormattedValue,
            ast.AnnAssign,
            ast.Nonlocal,
            ast.AsyncFunctionDef,
            ast.AsyncFor,
            ast.AsyncWith,
            ast.Await,
            ast.YieldFrom,
            ast.NamedExpr,
        )
        for fname in (
            "evomu_playtester_hook.py",
            "evomu_inclient_helpers.py",
            "evomu_inclient_driver.py",
            "evomu_site.py",
        ):
            mod_path = HARNESS_DIR / fname
            self.assertTrue(mod_path.is_file(), f"Missing in-client module {mod_path}")
            src = mod_path.read_text(encoding="utf-8")
            tree = ast.parse(src, filename=str(mod_path))
            # Allow a single trailing `*args` inside `Call.args` (valid Python 2.7),
            # while rejecting Py3-only starred unpacking (`[*a]`, `a, *b = ...`, multiple `*a, *b`).
            valid_call_starred = set()
            violations = []
            for node in ast.walk(tree):
                if isinstance(node, ast.Call):
                    starred_idxs = [i for i, a in enumerate(node.args) if isinstance(a, ast.Starred)]
                    if len(starred_idxs) == 1 and starred_idxs[0] == len(node.args) - 1:
                        valid_call_starred.add(id(node.args[starred_idxs[0]]))
                    elif starred_idxs:
                        violations.append((node.lineno, "Call(py3_starred)"))
            for node in ast.walk(tree):
                if isinstance(node, forbidden):
                    violations.append((getattr(node, "lineno", 0), type(node).__name__))
                elif isinstance(node, ast.Starred) and id(node) not in valid_call_starred:
                    violations.append((getattr(node, "lineno", 0), "Starred(py3_unpack)"))
                elif isinstance(node, ast.Dict) and any(k is None for k in node.keys):
                    violations.append((getattr(node, "lineno", 0), "Dict(py3_unpack)"))
                elif isinstance(node, ast.FunctionDef):
                    if node.returns is not None or node.args.kwonlyargs:
                        violations.append((node.lineno, "FunctionDef(py3_sig)"))
                    for arg in node.args.args + ([node.args.vararg] if node.args.vararg else []) + ([node.args.kwarg] if node.args.kwarg else []):
                        if getattr(arg, "annotation", None) is not None:
                            violations.append((node.lineno, "arg_annotation"))
                elif isinstance(node, ast.Raise) and node.cause is not None:
                    violations.append((node.lineno, "raise_from"))
                elif isinstance(node, ast.Call) and isinstance(node.func, ast.Name) and node.func.id == "super" and not node.args:
                    violations.append((node.lineno, "zero_arg_super"))
            self.assertEqual(violations, [], f"Python 2.7 violations in {fname}: {violations[:10]}")

    def test_host_modules_are_python39_ast_compatible(self):
        for fname in ("playtester.py", "test_market_sell_modify_probe.py"):
            path = HARNESS_DIR / fname
            ast.parse(path.read_text(encoding="utf-8"), filename=str(path), feature_version=(3, 9))


if __name__ == "__main__":
    unittest.main()
