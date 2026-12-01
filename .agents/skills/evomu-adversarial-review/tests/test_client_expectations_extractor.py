#!/usr/bin/env python3
"""Unit tests for client_expectations/extractor.py control-flow tracking (#1684)."""

import hashlib
import json
import os
import sys
import unittest

TESTS_DIR = os.path.dirname(os.path.abspath(__file__))
SKILL_DIR = os.path.dirname(TESTS_DIR)
CE_DIR = os.path.join(SKILL_DIR, "scripts", "client_expectations")
REPO_ROOT = os.path.dirname(os.path.dirname(os.path.dirname(SKILL_DIR)))
if CE_DIR not in sys.path:
    sys.path.insert(0, CE_DIR)

import ccp_reader as CR  # noqa: E402
import extractor  # noqa: E402


# Python 2.7 opcodes used to assemble deterministic synthetic code objects.
POP_TOP = 1
BINARY_ADD = 23
BINARY_SUBSCR = 25
RETURN_VALUE = 83
STORE_ATTR = 95
LOAD_CONST = 100
LOAD_ATTR = 106
COMPARE_OP = 107
JUMP_FORWARD = 110
JUMP_IF_TRUE_OR_POP = 112
POP_JUMP_IF_FALSE = 114
LOAD_GLOBAL = 116
LOAD_FAST = 124
STORE_FAST = 125
CALL_FUNCTION = 131

CMP_EQ = 2
CMP_GT = 4


def _asm(ops):
    """Assemble (op,) or (op, arg) tuples into Python 2.7 bytecode bytes."""
    out = bytearray()
    for item in ops:
        op = item[0]
        out.append(op)
        if op >= 90:
            arg = item[1]
            out.append(arg & 0xFF)
            out.append((arg >> 8) & 0xFF)
    return bytes(out)


def _code(
    name,
    bytecode,
    consts=(None,),
    names=(),
    varnames=(),
    argcount=0,
    firstlineno=1,
):
    c = CR.Code()
    c.argcount = argcount
    c.nlocals = len(varnames)
    c.stacksize = 16
    c.flags = 0
    c.code = bytecode
    c.consts = tuple(consts)
    c.names = tuple(names)
    c.varnames = tuple(varnames)
    c.freevars = ()
    c.cellvars = ()
    c.filename = "<synthetic>"
    c.name = name
    c.firstlineno = firstlineno
    c.lnotab = b""
    return c


def _run_pipeline(mods):
    """Run extractor prepass + pass1 + pass2 + pass3 over synthetic modules."""
    world = extractor.World()
    extractor.prepass(world, mods)
    extractor.pass1(world, mods)
    extractor.pass2(world, mods)
    sites = []
    obs = {}
    for mod_name, qual, co, _parent in extractor.iter_code(mods):
        seeds = dict(world.param_seeds.get((mod_name, qual), {}))
        seeds.update(world.t_param_seeds.get((mod_name, qual), {}))
        it = extractor.Interp(world, mod_name, qual, co, 3, seeds).run()
        sites.extend(s for s in it.sites if "svc" in s)
        for k, uses in it.obs.items():
            obs.setdefault(k, set()).update(uses)
    return sites, obs


class TestClientExpectationsExtractor(unittest.TestCase):
    def test_caller_param_short_circuit_or_does_not_leak_branch_subscript_onto_rpc(self):
        """Regression for #1684: `dna = dna or sm.RemoteSvc('paperDollServer').GetPaperDollData(charID)`
        followed by `self.dna = dna` must not attribute YAML-list `self.dna[0] == 'male'` or sibling
        class `self.dna + 'x'` to `paperDollServer.GetPaperDollData`."""
        # def __init__(self, charID, dna=None):
        #     dna = dna or sm.RemoteSvc('paperDollServer').GetPaperDollData(charID)
        #     self.dna = dna
        #     return None
        init_co = _code(
            "__init__",
            _asm([
                (LOAD_FAST, 2),                 # 0: dna
                (JUMP_IF_TRUE_OR_POP, 27),      # 3: -> 27
                (LOAD_GLOBAL, 0),               # 6: sm
                (LOAD_ATTR, 1),                 # 9: RemoteSvc
                (LOAD_CONST, 1),                # 12: 'paperDollServer'
                (CALL_FUNCTION, 1),             # 15
                (LOAD_ATTR, 2),                 # 18: GetPaperDollData
                (LOAD_FAST, 1),                 # 21: charID
                (CALL_FUNCTION, 1),             # 24
                (STORE_FAST, 2),                # 27: dna
                (LOAD_FAST, 2),                 # 30: dna
                (LOAD_FAST, 0),                 # 33: self
                (STORE_ATTR, 3),                # 36: self.dna = dna
                (LOAD_CONST, 0),                # 39: None
                (RETURN_VALUE,),                # 42
            ]),
            consts=(None, "paperDollServer"),
            names=("sm", "RemoteSvc", "GetPaperDollData", "dna"),
            varnames=("self", "charID", "dna"),
            argcount=3,
            firstlineno=1389,
        )

        # def LoadScene(self):
        #     if self.charID > 65535:
        #         pass
        #     else:
        #         if self.dna[0] == 'male':
        #             pass
        #     return None
        load_scene_co = _code(
            "LoadScene",
            _asm([
                (LOAD_FAST, 0),                 # 0: self
                (LOAD_ATTR, 0),                 # 3: charID
                (LOAD_CONST, 1),                # 6: 65535
                (COMPARE_OP, CMP_GT),           # 9
                (POP_JUMP_IF_FALSE, 18),        # 12: -> 18
                (JUMP_FORWARD, 20),             # 15: -> 38
                (LOAD_FAST, 0),                 # 18: self
                (LOAD_ATTR, 1),                 # 21: dna
                (LOAD_CONST, 2),                # 24: 0
                (BINARY_SUBSCR,),               # 27: self.dna[0]
                (LOAD_CONST, 3),                # 28: 'male'
                (COMPARE_OP, CMP_EQ),           # 31
                (POP_JUMP_IF_FALSE, 38),        # 34: -> 38
                (POP_TOP,),                     # 37 (no-op padding if fallen through)
                (LOAD_CONST, 0),                # 38: None
                (RETURN_VALUE,),                # 41
            ]),
            consts=(None, 65535, 0, "male"),
            names=("charID", "dna"),
            varnames=("self",),
            argcount=1,
            firstlineno=1408,
        )

        # Sibling class in the same module using `self.dna + 'x'` (ship SOF DNA string).
        sof_load_co = _code(
            "LoadScene",
            _asm([
                (LOAD_FAST, 0),                 # 0: self
                (LOAD_ATTR, 0),                 # 3: dna
                (LOAD_CONST, 1),                # 6: 'x'
                (BINARY_ADD,),                  # 9
                (POP_TOP,),                     # 10
                (LOAD_CONST, 0),                # 11: None
                (RETURN_VALUE,),                # 14
            ]),
            consts=(None, "x"),
            names=("dna",),
            varnames=("self",),
            argcount=1,
            firstlineno=1500,
        )

        avatar_cls = _code(
            "AvatarCharacterSceneContext",
            _asm([(LOAD_CONST, 0), (RETURN_VALUE,)]),
            consts=(None, init_co, load_scene_co),
            names=("__module__",),
        )
        sof_cls = _code(
            "SofDnaSceneContext",
            _asm([(LOAD_CONST, 0), (RETURN_VALUE,)]),
            consts=(None, sof_load_co),
            names=("__module__",),
        )
        mod_co = _code(
            "<module>",
            _asm([(LOAD_CONST, 0), (RETURN_VALUE,)]),
            consts=(None, avatar_cls, sof_cls),
        )

        sites, obs = _run_pipeline([("avatardisplay/avatardisplay.pyj", mod_co, None)])
        pd_sites = [s for s in sites if s["svc"] == "paperDollServer" and s["method"] == "GetPaperDollData"]
        self.assertEqual(len(pd_sites), 1, f"expected 1 GetPaperDollData site, got {pd_sites}")
        site_obs = obs.get(pd_sites[0]["key"], set())
        self.assertNotIn(("$", "subscript[0]"), site_obs)
        self.assertNotIn(("[0]", 'compare=="male"'), site_obs)
        self.assertNotIn(("$", "arith"), site_obs)
        self.assertNotIn(("$", "stored_attr:dna"), site_obs)

    def test_chained_or_and_nested_call_arg_caller_param_join(self):
        """Chained `param or local_var or rpc()` and nested `sink(prefix, param or rpc())` both
        clear the joined RPC tracking without disturbing deeper stack entries."""
        # def chained(self, param=None):
        #     val = param or fallback or sm.RemoteSvc('svc').GetChained()
        #     return val[0]
        chained_co = _code(
            "chained",
            _asm([
                (LOAD_FAST, 1),                 # 0: param
                (JUMP_IF_TRUE_OR_POP, 30),      # 3: -> 30
                (LOAD_GLOBAL, 0),               # 6: fallback
                (JUMP_IF_TRUE_OR_POP, 30),      # 9: -> 30
                (LOAD_GLOBAL, 1),               # 12: sm
                (LOAD_ATTR, 2),                 # 15: RemoteSvc
                (LOAD_CONST, 1),                # 18: 'svc'
                (CALL_FUNCTION, 1),             # 21
                (LOAD_ATTR, 3),                 # 24: GetChained
                (CALL_FUNCTION, 0),             # 27
                (STORE_FAST, 2),                # 30: val
                (LOAD_FAST, 2),                 # 33: val
                (LOAD_CONST, 2),                # 36: 0
                (BINARY_SUBSCR,),               # 39: val[0]
                (RETURN_VALUE,),                # 40
            ]),
            consts=(None, "svc", 0),
            names=("fallback", "sm", "RemoteSvc", "GetChained"),
            varnames=("self", "param", "val"),
            argcount=2,
        )

        # def nested(self, param=None):
        #     return sink(sm.RemoteSvc('svc').GetKept(), param or sm.RemoteSvc('svc').GetMixed())
        nested_co = _code(
            "nested",
            _asm([
                (LOAD_GLOBAL, 0),               # 0: sink
                (LOAD_GLOBAL, 1),               # 3: sm
                (LOAD_ATTR, 2),                 # 6: RemoteSvc
                (LOAD_CONST, 1),                # 9: 'svc'
                (CALL_FUNCTION, 1),             # 12
                (LOAD_ATTR, 3),                 # 15: GetKept
                (CALL_FUNCTION, 0),             # 18
                (LOAD_FAST, 1),                 # 21: param
                (JUMP_IF_TRUE_OR_POP, 45),      # 24: -> 45
                (LOAD_GLOBAL, 1),               # 27: sm
                (LOAD_ATTR, 2),                 # 30: RemoteSvc
                (LOAD_CONST, 1),                # 33: 'svc'
                (CALL_FUNCTION, 1),             # 36
                (LOAD_ATTR, 4),                 # 39: GetMixed
                (CALL_FUNCTION, 0),             # 42
                (CALL_FUNCTION, 2),             # 45: sink(kept, mixed)
                (RETURN_VALUE,),                # 48
            ]),
            consts=(None, "svc"),
            names=("sink", "sm", "RemoteSvc", "GetKept", "GetMixed"),
            varnames=("self", "param"),
            argcount=2,
        )

        mod_co = _code(
            "<module>",
            _asm([(LOAD_CONST, 0), (RETURN_VALUE,)]),
            consts=(None, chained_co, nested_co),
        )
        sites, obs = _run_pipeline([("test/chained.pyj", mod_co, None)])
        by_meth = {s["method"]: s["key"] for s in sites}
        self.assertEqual(set(by_meth), {"GetChained", "GetKept", "GetMixed"})
        self.assertEqual(obs.get(by_meth["GetChained"], set()), set())
        self.assertIn(("$", "passed_to:sink#0"), obs.get(by_meth["GetKept"], set()))
        self.assertEqual(obs.get(by_meth["GetMixed"], set()), set())

    def test_non_param_short_circuit_or_and_direct_rpc_preserve_tracking(self):
        """Non-parameter LHS (`attributes.get(...) or rpc()`, `None or rpc()`, `self.OVERRIDE or guid`)
        and direct RPC stores must retain all reply/notification shape observations."""
        # Case 1: attributes.get('warNegotiation', None) or sm.RemoteSvc('warRegistry').GetWarNegotiation(wid)
        apply_attrs_co = _code(
            "ApplyAttributes",
            _asm([
                (LOAD_FAST, 1),                 # 0: attributes
                (LOAD_ATTR, 0),                 # 3: get
                (LOAD_CONST, 1),                # 6: 'warNegotiation'
                (LOAD_CONST, 0),                # 9: None
                (CALL_FUNCTION, 2),             # 12 -> ('CR', 'get')
                (STORE_FAST, 2),                # 15: warNegotiation
                (LOAD_FAST, 2),                 # 18: warNegotiation
                (JUMP_IF_TRUE_OR_POP, 42),      # 21: -> 42
                (LOAD_GLOBAL, 1),               # 24: sm
                (LOAD_ATTR, 2),                 # 27: RemoteSvc
                (LOAD_CONST, 2),                # 30: 'warRegistry'
                (CALL_FUNCTION, 1),             # 33
                (LOAD_ATTR, 3),                 # 36: GetWarNegotiation
                (CALL_FUNCTION, 0),             # 39
                (STORE_FAST, 2),                # 42: warNegotiation
                (LOAD_FAST, 2),                 # 45
                (LOAD_FAST, 0),                 # 48: self
                (STORE_ATTR, 4),                # 51: self.warNegotiation = warNegotiation
                (LOAD_CONST, 0),                # 54: None
                (RETURN_VALUE,),                # 57
            ]),
            consts=(None, "warNegotiation", "warRegistry"),
            names=("get", "sm", "RemoteSvc", "GetWarNegotiation", "warNegotiation"),
            varnames=("self", "attributes", "warNegotiation"),
            argcount=2,
        )
        read_war_co = _code(
            "ReadWar",
            _asm([
                (LOAD_FAST, 0),                 # 0: self
                (LOAD_ATTR, 0),                 # 3: warNegotiation
                (LOAD_ATTR, 1),                 # 6: warID
                (RETURN_VALUE,),                # 9
            ]),
            consts=(None,),
            names=("warNegotiation", "warID"),
            varnames=("self",),
            argcount=1,
        )
        war_cls = _code(
            "BaseNegotiationWnd",
            _asm([(LOAD_CONST, 0), (RETURN_VALUE,)]),
            consts=(None, apply_attrs_co, read_war_co),
            names=("__module__",),
        )

        # Case 2: None or sm.RemoteSvc('svc').GetDirect()
        none_or_co = _code(
            "none_or",
            _asm([
                (LOAD_CONST, 0),                # 0: None
                (JUMP_IF_TRUE_OR_POP, 24),      # 3: -> 24
                (LOAD_GLOBAL, 0),               # 6: sm
                (LOAD_ATTR, 1),                 # 9: RemoteSvc
                (LOAD_CONST, 1),                # 12: 'svc'
                (CALL_FUNCTION, 1),             # 15
                (LOAD_ATTR, 2),                 # 18: GetDirect
                (CALL_FUNCTION, 0),             # 21
                (LOAD_ATTR, 3),                 # 24: field
                (RETURN_VALUE,),                # 27
            ]),
            consts=(None, "svc"),
            names=("sm", "RemoteSvc", "GetDirect", "field"),
            varnames=(),
            argcount=0,
        )
        mod_co = _code(
            "<module>",
            _asm([(LOAD_CONST, 0), (RETURN_VALUE,)]),
            consts=(None, war_cls, none_or_co),
        )
        sites, obs = _run_pipeline([("test/war.pyj", mod_co, None)])
        by_meth = {s["method"]: s["key"] for s in sites}
        self.assertIn(("$", "attr:warID"), obs.get(by_meth["GetWarNegotiation"], set()))
        self.assertIn(("$", "attr:field"), obs.get(by_meth["GetDirect"], set()))

        # Case 3: Notification handler `guid = self.JUMP_EFFECT_OVERRIDE or guid; StartJump(guid)`
        on_fx_co = _code(
            "OnSpecialFX",
            _asm([
                (LOAD_FAST, 0),                 # 0: self
                (LOAD_ATTR, 0),                 # 3: JUMP_EFFECT_OVERRIDE
                (JUMP_IF_TRUE_OR_POP, 12),      # 6: -> 12
                (LOAD_FAST, 1),                 # 9: guid (seeded T)
                (STORE_FAST, 1),                # 12: guid
                (LOAD_GLOBAL, 1),               # 15: StartJump
                (LOAD_FAST, 1),                 # 18: guid
                (CALL_FUNCTION, 1),             # 21
                (RETURN_VALUE,),                # 24
            ]),
            consts=(None,),
            names=("JUMP_EFFECT_OVERRIDE", "StartJump"),
            varnames=("self", "guid"),
            argcount=2,
        )
        world = extractor.World()
        guid_key = "N|test/fx.pyj|Subway.OnSpecialFX|guid"
        it = extractor.Interp(
            world,
            "test/fx.pyj",
            "Subway.OnSpecialFX",
            on_fx_co,
            3,
            seeds={"guid": ("T", guid_key, ())},
        ).run()
        self.assertIn(("$", "passed_to:StartJump#0"), it.obs.get(guid_key, set()))

    def test_pinned_client_expectations_and_contract_ratchet_sha256_and_paperdoll_shape(self):
        """Pinned client_expectations.json and client_contract_ratchet.json stay in lockstep and
        reflect the cleaned paperDollServer.GetPaperDollData shape (#1684)."""
        exp_path = os.path.join(SKILL_DIR, "references", "parity", "sources", "client_expectations.json")
        ratchet_path = os.path.join(REPO_ROOT, "crates", "eve-testkit", "ratchets", "client_contract_ratchet.json")

        with open(exp_path, "rb") as f:
            raw_exp = f.read()
        actual_sha = hashlib.sha256(raw_exp).hexdigest()
        ce = json.loads(raw_exp.decode("utf-8"))
        with open(ratchet_path, encoding="utf-8") as f:
            ratchet = json.load(f)

        self.assertEqual(
            ratchet["expectations_sha256"],
            actual_sha,
            "client_contract_ratchet.json expectations_sha256 must match client_expectations.json",
        )
        pd = ce["rpc"]["paperDollServer.GetPaperDollData"]
        shape = pd["reply_shape"]
        root_ops = set(shape.get("$", []))
        self.assertNotIn("subscript[0]", root_ops)
        self.assertNotIn("[0]", shape)
        self.assertNotIn("arith", root_ops)
        self.assertNotIn("passed_to:?.BuildFromDNA#0", root_ops)
        self.assertIn("passed_to:Character.AddCharacterToScene(dna=)", root_ops)
        self.assertIn("compareisnull", root_ops)
        self.assertIn("compareis_notnull", root_ops)

        self.assertIn("paperDollServer.GetPaperDollData", ratchet["expected_validated_rpcs"])
        self.assertFalse(
            any(v.startswith("paperDollServer.GetPaperDollData:") for v in ratchet["allowed_shape_violations"]),
            "paperDollServer.GetPaperDollData false-positive subscript[0] entry must be removed from allowed_shape_violations",
        )


if __name__ == "__main__":
    unittest.main()
