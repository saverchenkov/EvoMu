#!/usr/bin/python3
"""Zero-cargo (< 1s) source ratchet and commit issue-closure checks for `preflight.py`.

Mirrors the exact Rust ratchet implementations in:
  - `crates/eve-proto/src/pb.rs` (`crates/eve-proto/ratchets/raw_encode_field_ratchet.json`)
  - `crates/eve-testkit/src/notify_ratchet.rs` (`crates/eve-testkit/ratchets/raw_notify_ratchet.json`)
  - `crates/eve-testkit/src/client_harness.rs` (`crates/eve-testkit/ratchets/raw_dispatch_ratchet.json`)
  - `crates/eve-db/src/lock_rank.rs` (`crates/eve-db/lock_rank_ratchet.txt`)
  - Conditional (#1189): `crates/eve-testkit/ratchets/client_compat_ratchet.json`
  - Conditional (#1197): `crates/eve-testkit/ratchets/arch_debt_ratchet.json`
  - Conditional (#1540): `crates/eve-testkit/ratchets/test_fixture_ratchet.json`
  - Conditional (#1542): `crates/eve-testkit/ratchets/system_lifecycle_ratchet.json`
  - Conditional (#1583): `crates/eve-testkit/ratchets/process_global_ratchet.json`

Also enforces the review-branch commit-message guard blocking GitHub auto-closing keywords
(`Fixes #N`, `Closes #N`, `Resolves #N`) against open RFC/architecture umbrella issues or non-zero
ratchet `owning_issue`s, and capping closing defect references at <= 5 distinct issues per commit.
"""
import glob
import hashlib
import json
import os
import posixpath
import re
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
if HERE not in sys.path:
    sys.path.insert(0, HERE)

import review_lib as rl

RATCHET_CACHE_FILENAME = "ratchet_scan_cache_v11.json"
RATCHET_STAT_FILENAME = "ratchet_stat_index_v11.json"
UNTYPED_USER_ERROR_REL = "crates/eve-testkit/ratchets/untyped_user_error_ratchet.json"
TEST_FIXTURE_REL = "crates/eve-testkit/ratchets/test_fixture_ratchet.json"
TEST_FIXTURE_PATTERNS = ("hand_built_sessions", "discarded_rpc_results")
SYSTEM_LIFECYCLE_REL = "crates/eve-testkit/ratchets/system_lifecycle_ratchet.json"
PROCESS_GLOBAL_REL = "crates/eve-testkit/ratchets/process_global_ratchet.json"
PROCESS_GLOBAL_KINDS = ("static_mut", "static_sync", "thread_local", "task_local")
PROCESS_GLOBAL_GROUPS = (
    "A_game_state",
    "B_registries",
    "C_counters",
    "D_ambient_scopes",
    "E_test_seams",
    "F_mutable_static_data_caches",
    "F_set_once_caches",
    "set_once_infra",
    "G_process_wide_allowlist",
)
PROCESS_GLOBAL_DEBT_GROUPS = frozenset({
    "A_game_state",
    "B_registries",
    "C_counters",
    "D_ambient_scopes",
    "E_test_seams",
    "F_mutable_static_data_caches",
    "F_set_once_caches",
})
PROCESS_GLOBAL_SCALAR_PRIMITIVES = frozenset({
    "bool", "char", "i8", "i16", "i32", "i64", "i128", "isize",
    "u8", "u16", "u32", "u64", "u128", "usize", "f32", "f64",
})
PROCESS_GLOBAL_IMMUTABLE_STATIC_TABLES = frozenset({
    ("eve-proto", "marshal.rs", "ENCODE_NONE_FALLBACK", "PyRep"),
    ("eve-sde", "cfsd_nested_layouts.rs", "MILESTONE", "CfsdObject"),
    ("eve-sde", "cfsd_nested_layouts.rs", "SKILL_REQ", "CfsdObject"),
    ("eve-sde", "cfsd_nested_layouts.rs", "TAX_BY_VALUE", "CfsdObject"),
    ("eve-sde", "cfsd_nested_layouts.rs", "TYPE_AMOUNT", "CfsdObject"),
    ("eve-sde", "cfsd_nested_layouts.rs", "PLAYER_QUANTITY", "CfsdObject"),
    ("eve-sde", "cfsd_nested_layouts.rs", "REWARD_TABLE", "CfsdObject"),
    ("eve-sde", "cfsd_nested_layouts.rs", "TASK_PARAMETER", "CfsdObject"),
    ("eve-sde", "cfsd_nested_layouts.rs", "RACE_DUNGEONS", "CfsdObject"),
    ("eve-sde", "cfsd_nested_layouts.rs", "CFSD_NESTED_LAYOUTS", "&[CfsdNestedLayout]"),
    ("eve-sde", "cfsd_nested_layouts_ops.rs", "LOGIN_REWARD", "CfsdObject"),
    ("eve-sde", "cfsd_nested_layouts_ops.rs", "CHALLENGE_REWARD", "CfsdObject"),
    ("eve-sde", "cfsd_nested_layouts_ops.rs", "ATOM_VALUE", "[(u64,CfsdType);19]"),
    ("eve-sde", "cfsd_nested_layouts_ops.rs", "ATOM_INPUT", "CfsdObject"),
    ("eve-sde", "cfsd_nested_layouts_ops.rs", "NODE_INPUT", "CfsdObject"),
    ("eve-sde", "cfsd_nested_layouts_ops.rs", "PARAM_OUTPUT", "CfsdObject"),
    ("eve-sde", "cfsd_nested_layouts_ops.rs", "ATOM_PARAMS", "CfsdObject"),
    ("eve-sde", "cfsd_nested_layouts_ops.rs", "NODE_PARAMS", "CfsdObject"),
    ("eve-sde", "cfsd_nested_layouts_ops.rs", "SUBTITLE", "CfsdObject"),
    ("eve-sde", "cfsd_nested_layouts_ops.rs", "PORTS", "CfsdObject"),
    ("eve-sde", "cfsd_nested_layouts_ops.rs", "CHAIN_DICT_VALUE", "[(u64,CfsdType);5]"),
    ("eve-sde", "cfsd_nested_layouts_ops.rs", "CHAIN_LIST_ITEM", "[(u64,CfsdType);1]"),
    ("eve-sde", "cfsd_nested_layouts_ops.rs", "CHAIN_VALUE", "[(u64,CfsdType);12]"),
    ("eve-sde", "cfsd_nested_layouts_ops.rs", "CHAIN_PARAM", "CfsdObject"),
    ("eve-sde", "cfsd_nested_layouts_ops.rs", "CHAIN_TRIGGER", "CfsdObject"),
    ("eve-sde", "cfsd_nested_layouts_ops.rs", "TASK_OVERRIDE", "CfsdObject"),
    ("eve-sde", "cfsd_nested_layouts_ops.rs", "CHAIN_OBJECTIVE", "CfsdObject"),
    ("eve-sde", "cfsd_nested_layouts_ops.rs", "TYPE_PARAM", "CfsdObject"),
    ("eve-sde", "cfsd_nested_layouts_ops.rs", "TASK_TRIGGER", "CfsdObject"),
    ("eve-sde", "cfsd_nested_layouts_ops.rs", "OBJECTIVE_TASK", "CfsdObject"),
    ("eve-sde", "cfsd_nested_layouts_ops.rs", "OPERATION_REWARD", "CfsdObject"),
    ("eve-sde", "cfsd_nested_layouts_ops.rs", "SKIP_CONDITION", "CfsdObject"),
    ("eve-sde", "cfsd_nested_layouts_ops.rs", "BLACKBOARD_MESSAGE", "CfsdObject"),
    ("eve-sde", "cfsd_nested_layouts_ops.rs", "TASK_REWARD", "CfsdObject"),
    ("eve-sde", "cfsd_nested_layouts_ops.rs", "LICENSE_GRANT", "CfsdObject"),
    ("eve-sde", "cfsd_nested_layouts_ops.rs", "SEQUENCE_BINDER", "CfsdObject"),
    ("eve-sde", "cfsd_nested_layouts_ops.rs", "SPLASH", "CfsdObject"),
    ("eve-sde", "cfsd_nested_layouts_ops.rs", "LOOT_BY_RACE", "CfsdObject"),
    ("eve-sde", "cfsd_nested_layouts_ops.rs", "LINE_HINT", "CfsdObject"),
    ("eve-sde", "cfsd_nested_layouts_ops.rs", "CONVERSATION_LINE", "CfsdObject"),
    ("eve-sde", "cfsd_nested_layouts_ops.rs", "CONTRIBUTION_METHOD_PARAM", "CfsdObject"),
    ("eve-sde", "cfsd_nested_layouts_ops.rs", "DUNGEON_BLACKBOARD_PARAM", "CfsdObject"),
    ("eve-sde", "cfsd_nested_layouts_ops.rs", "DUNGEON_OBJECTIVE_OVERRIDE", "CfsdObject"),
    ("eve-sde", "cfsd_nested_layouts_ops.rs", "DUNGEON_CLIENT_OBJECTIVES", "CfsdObject"),
    ("eve-sde", "cfsd_nested_layouts_ops.rs", "SURVEY_ITEM_REWARD", "CfsdObject"),
    ("eve-sde", "cfsd_nested_layouts_ops.rs", "CFSD_NESTED_LAYOUTS_OPS", "&[CfsdNestedLayout]"),
})
SYSTEM_LIFECYCLE_RULE_GET_OR_SPAWN = "get_or_spawn_calls_outside_wake_entry_points"
SYSTEM_LIFECYCLE_RULE_SEED_IF_MISSING = "seed_if_missing_calls_in_services"
SYSTEM_LIFECYCLE_RULES = (SYSTEM_LIFECYCLE_RULE_GET_OR_SPAWN, SYSTEM_LIFECYCLE_RULE_SEED_IF_MISSING)
SEED_IF_MISSING_HELPERS = frozenset({
    "ensure_system_pve_sites_seeded",
    "ensure_special_sites_initialized",
    "ensure_dungeon_rooms_seeded",
    "ensure_all_mentioned_dungeon_seeded",
    "ensure_homefront_sites_for_system_locked",
    "ensure_homefront_sites_for_system_locked_with_seed",
    "ensure_store_catalog_seeded",
    "ensure_social_extras_mailing_lists_seeded",
    "ensure_corp_rec_ads_populated_in_snap",
    "seed_component_listings_if_empty",
    "ensure_rookie_overview_seeded",
    "ensure_sde_initialized",
    "ensure_client_flatbuffer_storage_seeded",
})
CLIENT_COMPAT_COUNTER_KEYS = (
    "rpc_rules",
    "suppress_rules",
    "notify_arms",
    "destiny_rewrites",
    "production_lines",
    "sequencer_set_state_rewrites",
    "transport_conditionals",
    "direct_layer_test_calls",
    "service_caller_trace_comparisons",
    "service_caller_trace_params",
)

# Protected open RFC/architecture umbrella trackers (#933 closed after all 10/10 client_compat counters reached 0).
DEFAULT_UMBRELLA_ISSUES = frozenset({898, 899, 900, 901, 916, 921, 922, 923, 931, 932})
MAX_FIXES_PER_COMMIT = 5
BATCH_FIXES_ALLOW_RE = re.compile(r"^\s*batch-fixes:\s*allow\b(?:\s+\S.*)?$", re.I | re.M)

# Matches GitHub closing clauses including optional `owner/repo#N` and comma/`and` issue lists
# (`Fixes #101, #102 and Closes #103`), stopping before non-closing prefixes such as `Refs #933`.
_CLOSE_KW = r"(?:close[sd]?|fix(?:e[sd])?|resolve[sd]?)"
_ISSUE_REF = r"(?:[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+)?#(\d+)"
CLOSING_CLAUSE_RE = re.compile(
    r"\b" + _CLOSE_KW + r"\b\s*:?\s*(?:[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+)?#\d+"
    r"(?:\s*(?:,\s*(?:and\s+)?|\band\b\s*)(?:" + _CLOSE_KW + r"\b\s*:?\s*)?(?:[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+)?#\d+)*",
    re.I,
)
ISSUE_NUM_RE = re.compile(_ISSUE_REF)

LEX_START_RE = re.compile(
    r"//[^\n]*"
    r"|/\*"
    r"|(?<![A-Za-z0-9_])b?r(#*)\""
    r"|b?\""
    r"|b?\x27(?:\\[^\n\x27]{1,8}|[^\n\x27\\])\x27"
)
STR_BODY_RE = re.compile(r"(?:\\[\s\S]|[^\"\\])*\"")
NL_SUB_RE = re.compile(r"[^\n]+")
CFG_TEST_RE = re.compile(r"#\[\s*cfg\s*\(\s*test\s*\)\s*\]")

ENC_FIELD_RE = re.compile(
    r"\b(?:encode_varint_field|encode_bytes_field|encode_string_field|encode_fixed32_field|encode_fixed64_field)\s*\("
)
NOTIFY_PLUMBING_FILES = frozenset({
    "router/cache_notifications.rs",
    "router/notify_registry.rs",
    "router/session.rs",
    "router/dispatch.rs",
    "macho_listener.rs",
})
NOTIFY_ROUTER_CRATE_PLUMBING_FILES = NOTIFY_PLUMBING_FILES | frozenset({
    "cache_notifications.rs",
    "notify_registry.rs",
    "session.rs",
    "dispatch.rs",
})


def _is_notify_plumbing_file(crate_name, rel_in_src):
    """Exact 1:1 mirror of `notify_ratchet.rs::is_notification_plumbing_file`."""
    if crate_name == rl.PRIMARY_SERVER_CRATE:
        return rel_in_src in NOTIFY_PLUMBING_FILES
    if rl.is_router_runtime_crate(crate_name):
        return rel_in_src in NOTIFY_ROUTER_CRATE_PLUMBING_FILES
    return False
NOTIFY_METH_RE = re.compile(r"\.(?:notify|push_notification|notify_remote_message)\s*\(")
NOTIFY_FN_RE = re.compile(r"(?<![A-Za-z0-9_.])(build_macho_notification_packet|notify_char)\s*\(")
FN_KW_BEFORE_RE = re.compile(r"\bfn\s+$")

DISPATCH_RPC_RE = re.compile(r"\.dispatch_rpc\s*\(")
COMMA_PAREN_RE = re.compile(r"[(),]")

# Exact regex mirrors of `crates/eve-testkit/src/test_fixture_ratchet.rs` (#1540)
TEST_FIXTURE_SESSION_LIT_RE = re.compile(r"(?<![A-Za-z0-9_])SessionState[ \t\n\x0c\r]*\{")
TEST_FIXTURE_LET_DISCARD_RE = re.compile(r"(?<![A-Za-z0-9_])let[ \t\n\x0c\r]+_[A-Za-z0-9_]*[ \t\n\x0c\r]*=(?![=>])")
TEST_FIXTURE_DELIM_RE = re.compile(r"[()\[\]{};]")
TEST_FIXTURE_STMT_RPC_RE = re.compile(
    r"(?<![A-Za-z0-9_])(?:dispatch_rpc|call_rpc|rpc|rpc_res|call_exchange|call_wire|wire_session_call_ok)[ \t\n\x0c\r]*\("
    r"|\.[ \t\n\x0c\r]*(?:call|call_ok)[ \t\n\x0c\r]*\("
)

DIRECT_LAYER_FNS = (
    "normalize_macho_rpc_reply_at",
    "normalize_macho_rpc_reply",
    "normalize_macho_notification_with_sde",
    "normalize_macho_notification",
    "should_suppress_macho_notification",
)
DIRECT_LAYER_RE = re.compile(
    r"(?<![A-Za-z0-9_.])(?:" + "|".join(DIRECT_LAYER_FNS) + r")\s*\("
)

LOCK_METHODS = frozenset({
    "read", "write", "lock", "try_read", "try_write", "try_lock",
    "read_unranked", "try_write_unranked",
    "with_snapshot", "try_with_snapshot", "with_mut_snapshot", "try_with_mut_snapshot",
    "tx", "read_state", "try_read_state", "assert_no_locks_held", "assert_locks_below",
})
RUST_TOK_RE = re.compile(
    r"//[^\n]*"
    r"|/\*"
    r"|(?<![A-Za-z0-9_])b?r(#*)\""
    r"|r#([A-Za-z_][A-Za-z0-9_]*)"
    r"|b?\"(?:\\[\s\S]|[^\"\\])*\""
    r"|b\x27(?:\\[\s\S]|[^\x27\\])*\x27"
    r"|\x27(?:\\[^\n\x27]*\x27|[^\n\x27\\]\x27|[A-Za-z_][A-Za-z0-9_]*)"
    r"|([A-Za-z_][A-Za-z0-9_]*)"
    r"|(\S)"
)

ARCH_DEBT_PATTERNS = {
    "master_wallet": re.compile(r"\bmaster_wallet\b"),
    "direct_items_map_mut": re.compile(r"\bitems\s*\.\s*(?:remove|get_mut|insert)\s*\("),
    "hardcoded_fallback_entity_ids": re.compile(
        r"\.unwrap_or\s*\(\s*(?:90_?000_?001|30_?000_?142|60_?003_?760)\b"
    ),
    "service_state_blobs_refs": re.compile(r"\bservice_state_blobs\b"),
    "direct_member_roles_get": re.compile(r"\bmember_roles\s*\.\s*get\s*\("),
    "direct_location_or_ship_assign": re.compile(
        r"\.\s*(?:solar_system_id|station_id|structure_id|active_ship_id)\s*=(?!=)"
    ),
    "positional_rpc_args_index": re.compile(r"\bargs\s*\.\s*(?:first\s*\(\s*\)|get\s*\(\s*\d+\s*\))"),
    "stringly_bridge_rpc_error_code": re.compile(r"\bBridgeRpcError\s*\{\s*code\s*:\s*\""),
}

# Custom arch_debt scanners mirroring crates/eve-testkit/src/arch_debt_ratchet.rs (TT-09)
SLASH_CMD_PREFIX_RE = re.compile(r'(?:strip_prefix|starts_with)\s*\(\s*"/')
ROUTER_GRACE_FN_RE = re.compile(r"\bfn\s+([A-Za-z_][A-Za-z0-9_]*)\b")
BALLPARK_LOCK_RE = re.compile(r"\bballpark\s*\.\s*(?:read|write|try_read|try_write|lock)\s*\(")

# Companion stringly BridgeRpcError bypass scanners (TT-11 / #1195)
STRINGLY_ERR_CONST_RE = re.compile(r"\bconst\s+[A-Z0-9_]*ERR[A-Z0-9_]*\s*:\s*&(?:'static\s+)?str\b")
STRINGLY_ERR_NONLIT_CODE_RE = re.compile(
    r"\bcode\s*:\s*(?:[A-Za-z_][A-Za-z0-9_:]*\s*\.\s*(?:into|to_string)\s*\(|String\s*::\s*from\s*\(\s*[A-Za-z_][A-Za-z0-9_:]*\s*\))"
)
STRINGLY_ERR_HELPER_FN_RE = re.compile(
    r"\bfn\s+([A-Za-z_][A-Za-z0-9_]*)\s*(?:<[^>]*>)?\s*\(([^)]{0,300})\)\s*->\s*([^{;]{0,120})\{"
)
STRINGLY_ERR_CODE_PARAM_RE = re.compile(
    r"\bcode\s*:\s*(?:&(?:'[a-z_]+\s+)?str\b|impl\s+Into\s*<\s*String\s*>|String\b)"
)
STRINGLY_ERR_BYPASS_REL = ".agents/skills/evomu-adversarial-review/references/stringly_error_bypass_ratchet.json"


def strip_comments_and_cfg_tests_keep_literals(raw, fully_stripped=None, prod_stripped=None):
    """Strip Rust line/block comments and `#[cfg(test)]` items while keeping string/char literals intact,
    matching `eve-testkit/src/arch_debt_ratchet.rs::strip_comments_and_cfg_tests_keep_literals`."""
    if fully_stripped is None:
        fully_stripped = strip_rust_comments_and_literals(raw)
    if prod_stripped is None:
        prod_stripped = strip_cfg_test_items(fully_stripped)
    out = list(raw)
    n = len(raw)
    pos = 0
    while pos < n:
        m = LEX_START_RE.search(raw, pos)
        if not m:
            break
        s = m.start()
        tok = m.group(0)
        if tok.startswith("//"):
            for k in range(s, m.end()):
                if out[k] != "\n":
                    out[k] = " "
            pos = m.end()
        elif tok == "/*":
            depth = 1
            cur = m.end()
            while cur < n and depth > 0:
                n_open = raw.find("/*", cur)
                n_close = raw.find("*/", cur)
                if n_close < 0:
                    cur = n
                    break
                if 0 <= n_open < n_close:
                    depth += 1
                    cur = n_open + 2
                else:
                    depth -= 1
                    cur = n_close + 2
            for k in range(s, cur):
                if out[k] != "\n":
                    out[k] = " "
            pos = cur
        elif m.group(1) is not None:
            closing = '"' + m.group(1)
            end_q = raw.find(closing, m.end())
            pos = n if end_q < 0 else end_q + len(closing)
        elif tok.endswith("'"):
            pos = m.end()
        else:
            sm = STR_BODY_RE.match(raw, m.end())
            pos = sm.end() if sm else n
    if len(fully_stripped) == n and len(prod_stripped) == n and fully_stripped != prod_stripped:
        for k in range(n):
            if fully_stripped[k] != prod_stripped[k] and out[k] != "\n":
                out[k] = " "
    return "".join(out)


def _count_slash_command_prefix_parse(text):
    return len(SLASH_CMD_PREFIX_RE.findall(text))


def _count_router_binding_grace_helpers(text):
    if "grace" not in text:
        return 0
    count = 0
    for fn_name in ROUTER_GRACE_FN_RE.findall(text):
        is_per_method = (
            (fn_name.startswith("allocate_transition_grace_")
             and fn_name.endswith("_binding")
             and fn_name != "allocate_transition_grace_binding_for_departed_kinds")
            or fn_name.startswith("grace_bound_object_for_inflight_")
            or (fn_name.startswith("has_transition_grace_") and fn_name.endswith("_binding"))
        )
        if is_per_method:
            count += 1
    return count


def _count_ballpark_locks_outside_system_actor(text):
    if "ballpark" not in text:
        return 0
    return len(BALLPARK_LOCK_RE.findall(text))


# Custom scanners map: rule_name -> (counter_fn, default_strip_literals, default_path_include, default_path_exclude)
ARCH_DEBT_CUSTOM_SCANNERS = {
    "slash_command_prefix_parse": (_count_slash_command_prefix_parse, False, None, None),
    "router_binding_grace_helpers": (_count_router_binding_grace_helpers, True, "router/binding.rs", None),
    "ballpark_locks_outside_system_actor": (_count_ballpark_locks_outside_system_actor, True, None, "system_actor"),
}


def _mask_non_newlines(s):
    return NL_SUB_RE.sub(lambda m: " " * len(m.group(0)), s)


def strip_rust_comments_and_literals(src):
    """Replace Rust line/nested-block comments, raw strings, byte/normal strings, and char literals
    with spaces while preserving exact newline layout and byte/char offsets outside literals."""
    out = []
    pos = 0
    n = len(src)
    while pos < n:
        m = LEX_START_RE.search(src, pos)
        if not m:
            out.append(src[pos:])
            break
        s = m.start()
        if s > pos:
            out.append(src[pos:s])
        tok = m.group(0)
        if tok.startswith("//") or tok.endswith("'"):
            out.append(_mask_non_newlines(tok))
            pos = m.end()
        elif tok == "/*":
            depth = 1
            cur = m.end()
            while cur < n and depth > 0:
                n_open = src.find("/*", cur)
                n_close = src.find("*/", cur)
                if n_close < 0:
                    cur = n
                    break
                if 0 <= n_open < n_close:
                    depth += 1
                    cur = n_open + 2
                else:
                    depth -= 1
                    cur = n_close + 2
            out.append(_mask_non_newlines(src[s:cur]))
            pos = cur
        elif m.group(1) is not None:
            hashes = m.group(1)
            closing = '"' + hashes
            end_q = src.find(closing, m.end())
            cur = n if end_q < 0 else end_q + len(closing)
            out.append(_mask_non_newlines(src[s:cur]))
            pos = cur
        else:
            sm = STR_BODY_RE.match(src, m.end())
            cur = sm.end() if sm else n
            out.append(_mask_non_newlines(src[s:cur]))
            pos = cur
    return "".join(out)


def strip_cfg_test_items(clean):
    """Mask `#[cfg(test)]` items (modules, functions, `#[path = ...] mod ...;`) in already
    comment/literal-stripped Rust source, matching `eve-testkit/src/notify_ratchet.rs`."""
    if "cfg" not in clean:
        return clean
    chars = list(clean)
    n = len(chars)
    pos = 0
    while True:
        m = CFG_TEST_RE.search(clean, pos)
        if not m:
            break
        start = m.start()
        cur = m.end()
        while True:
            while cur < n and chars[cur].isspace():
                cur += 1
            if cur + 1 < n and chars[cur] == "#" and chars[cur + 1] == "[":
                cur += 2
                bd = 1
                while cur < n and bd > 0:
                    if chars[cur] == "[":
                        bd += 1
                    elif chars[cur] == "]":
                        bd -= 1
                    cur += 1
                continue
            break
        end = n
        while cur < n:
            if chars[cur] == ";":
                end = cur + 1
                break
            if chars[cur] == "{":
                depth = 1
                cur += 1
                while cur < n and depth > 0:
                    if chars[cur] == "{":
                        depth += 1
                    elif chars[cur] == "}":
                        depth -= 1
                    cur += 1
                end = cur
                break
            cur += 1
        for k in range(start, end):
            if chars[k] != "\n":
                chars[k] = " "
        pos = end
    return "".join(chars)


def is_test_only_rel_path(rel_unix):
    fname = rel_unix.rsplit("/", 1)[-1]
    return (
        rel_unix.startswith("tests/")
        or "/tests/" in rel_unix
        or fname == "tests.rs"
        or fname.endswith("_tests.rs")
        or fname.endswith("_test.rs")
    )


def _read_bytes(path):
    with open(path, "rb") as fh:
        return fh.read()


def _read_text(path):
    with open(path, encoding="utf-8", errors="replace") as fh:
        return fh.read()


def _read_json(path):
    with open(path, encoding="utf-8") as fh:
        return json.load(fh)


def _file_sig(path):
    st = os.stat(path)
    return "%d:%d" % (st.st_mtime_ns, st.st_size)


def _load_cache(cache_path):
    if cache_path and os.path.isfile(cache_path):
        try:
            data = _read_json(cache_path)
            if isinstance(data, dict):
                return data
        except (OSError, ValueError):
            pass
    return {"src_files": {}, "it_files": {}, "lock_files": {}}


def _save_cache(cache_path, cache):
    if not cache_path:
        return
    try:
        os.makedirs(os.path.dirname(cache_path), exist_ok=True)
        tmp = cache_path + ".tmp.%d" % os.getpid()
        with open(tmp, "w", encoding="utf-8") as fh:
            json.dump(cache, fh)
        os.replace(tmp, cache_path)
    except OSError:
        pass


def count_raw_notify_in_prod(prod):
    c = len(NOTIFY_METH_RE.findall(prod))
    for m in NOTIFY_FN_RE.finditer(prod):
        if not FN_KW_BEFORE_RE.search(prod[max(0, m.start() - 16):m.start()]):
            c += 1
    return c


def count_direct_layer_calls(clean_src):
    c = 0
    for m in DIRECT_LAYER_RE.finditer(clean_src):
        if not FN_KW_BEFORE_RE.search(clean_src[max(0, m.start() - 16):m.start()]):
            c += 1
    return c


def _is_ident_b(c):
    return (48 <= c <= 57) or (65 <= c <= 90) or (97 <= c <= 122) or c == 95


def _is_word_at(b, pos, word_b):
    end = pos + len(word_b)
    return (
        end <= len(b)
        and b[pos:end] == word_b
        and (pos == 0 or not _is_ident_b(b[pos - 1]))
        and (end == len(b) or not _is_ident_b(b[end]))
    )


def _skip_ws_back(b, pos):
    while pos > 0 and chr(b[pos - 1]).isspace():
        pos -= 1
    return pos


def _is_prec_matches(cb, vp):
    bv = _skip_ws_back(cb, vp)
    if bv == 0 or cb[bv - 1] != 40:
        return False
    bp = _skip_ws_back(cb, bv - 1)
    mt = b"matches!"
    return (
        bp >= len(mt)
        and cb[bp - len(mt):bp] == mt
        and (bp == len(mt) or not _is_ident_b(cb[bp - len(mt) - 1]))
    )


def count_caller_trace_comparisons(prod_clean):
    if "caller_trace" not in prod_clean:
        return 0
    b = prod_clean.encode("latin1", errors="replace")
    needle = b"caller_trace"
    count = 0
    idx = 0
    while True:
        p = b.find(needle, idx)
        if p < 0:
            break
        if _is_word_at(b, p, needle):
            after = p + len(needle)
            while after < len(b) and chr(b[after]).isspace():
                after += 1
            fwd = (
                after + 2 <= len(b)
                and b[after:after + 2] in (b"==", b"!=")
                and (after + 2 == len(b) or b[after + 2] != 61)
            ) or (_is_prec_matches(b, p) and after < len(b) and b[after] == 44)
            before = _skip_ws_back(b, p)
            bwd = (
                before >= 2
                and b[before - 2:before] in (b"==", b"!=")
                and (before == 2 or b[before - 3] not in (61, 33))
            )
            if fwd or bwd:
                count += 1
        idx = p + len(needle)
    return count


def count_caller_trace_params(prod_clean):
    if "caller_trace" not in prod_clean:
        return 0
    b = prod_clean.encode("latin1", errors="replace")
    needle = b"caller_trace"
    count = 0
    idx = 0
    while True:
        p = b.find(needle, idx)
        if p < 0:
            break
        if _is_word_at(b, p, needle):
            after = p + len(needle)
            while after < len(b) and chr(b[after]).isspace():
                after += 1
            if after < len(b) and b[after] == 58 and (after + 1 == len(b) or b[after + 1] != 58):
                count += 1
        idx = p + len(needle)
    return count


def _scan_server_src_file(path, rel_in_src, src_cache, stat_src=None, crate_name=rl.PRIMARY_SERVER_CRATE):
    sig = _file_sig(path)
    cache_id = rl.repo_rel_for_src_rel(crate_name, rel_in_src)
    if stat_src is not None:
        st_hit = stat_src.get(cache_id)
        if st_hit and st_hit.get("sig") == sig and isinstance(st_hit.get("rec"), dict):
            return st_hit["rec"], False, False
    raw_bytes = _read_bytes(path)
    ckey = "%s:%s" % (cache_id, hashlib.sha1(raw_bytes).hexdigest())
    cached = src_cache.get(ckey)
    if isinstance(cached, dict):
        if stat_src is not None:
            stat_src[cache_id] = {"sig": sig, "rec": cached}
        return cached, False, stat_src is not None
    raw = raw_bytes.decode("utf-8", errors="replace")
    is_test_rel = is_test_only_rel_path(rel_in_src)
    is_services_prod = (not is_test_rel) and rel_in_src.startswith("services/")
    has_sl_spawn_kw = (not is_test_rel) and ("get_or_spawn" in raw)
    has_sl_seed_kw = is_services_prod and ("ensure_" in raw or "seed_" in raw)
    needs_clean = rel_in_src == "outbound_sequencer.rs" or has_sl_spawn_kw or has_sl_seed_kw or any(
        s in raw
        for s in (
            "encode_",
            ".notify",
            ".push_notification",
            "build_macho_notification_packet",
            "notify_char",
            "caller_trace",
            "normalize_macho_",
            "should_suppress_macho_notification",
        )
    )
    is_plumbing = _is_notify_plumbing_file(crate_name, rel_in_src)

    enc_calls = 0
    notify_calls = 0
    ct_cmp = 0
    ct_params = 0
    direct_layer_test = 0
    seq_rw = 0
    sl_spawn = 0
    sl_seed = 0

    if needs_clean:
        clean = strip_rust_comments_and_literals(raw)
        if "encode_" in raw:
            enc_calls = len(ENC_FIELD_RE.findall(clean))
        if is_test_rel:
            if "normalize_macho_" in raw or "should_suppress_macho_notification" in raw:
                direct_layer_test = count_direct_layer_calls(clean)
        else:
            prod = strip_cfg_test_items(clean)
            if rel_in_src == "outbound_sequencer.rs":
                seq_rw = _count_sequencer_set_state_rewrites(prod)
            if not is_plumbing and any(
                s in raw for s in (".notify", ".push_notification", "build_macho_notification_packet", "notify_char")
            ):
                notify_calls = count_raw_notify_in_prod(prod)
            if "caller_trace" in raw:
                ct_cmp = count_caller_trace_comparisons(prod)
                if rel_in_src.startswith("services/"):
                    ct_params = count_caller_trace_params(prod)
            if "normalize_macho_" in raw or "should_suppress_macho_notification" in raw:
                total_dl = count_direct_layer_calls(clean)
                prod_dl = count_direct_layer_calls(prod)
                direct_layer_test = max(0, total_dl - prod_dl)
            if has_sl_spawn_kw:
                sl_spawn = count_get_or_spawn_calls(prod)
            if has_sl_seed_kw:
                sl_seed = count_seed_if_missing_calls(prod)

    rec = {
        "enc": enc_calls,
        "notify": notify_calls,
        "ct_cmp": ct_cmp,
        "ct_params": ct_params,
        "dl_test": direct_layer_test,
        "seq_rw": seq_rw,
        "ue": 0 if "test" in os.path.basename(path) else raw.count("BridgeRpcError::user_error("),
        "sl_spawn": sl_spawn,
        "sl_seed": sl_seed,
    }
    src_cache[ckey] = rec
    if stat_src is not None:
        stat_src[cache_id] = {"sig": sig, "rec": rec}
    return rec, True, stat_src is not None


def _scan_it_file(path, rel_in_it, it_cache, stat_it=None, cache_key_prefix=""):
    sig = _file_sig(path)
    cache_id = (cache_key_prefix + rel_in_it) if cache_key_prefix else rel_in_it
    if stat_it is not None:
        st_hit = stat_it.get(cache_id)
        if st_hit and st_hit.get("sig") == sig and isinstance(st_hit.get("rec"), dict):
            return st_hit["rec"], False, False
    raw_bytes = _read_bytes(path)
    ckey = "%s:%s" % (cache_id, hashlib.sha1(raw_bytes).hexdigest())
    cached = it_cache.get(ckey)
    if isinstance(cached, dict):
        if stat_it is not None:
            stat_it[cache_id] = {"sig": sig, "rec": cached}
        return cached, False, stat_it is not None
    raw = raw_bytes.decode("utf-8", errors="replace")
    has_disp = False
    raw_none = 0
    dl_test = 0
    hbs = 0
    drpc = 0
    has_disp_kw = ".dispatch_rpc" in raw
    has_dl_kw = "normalize_macho_" in raw or "should_suppress_macho_notification" in raw
    has_hbs_kw = "SessionState" in raw
    has_drpc_kw = "let" in raw and "_" in raw and "=" in raw and "(" in raw
    if has_disp_kw or has_dl_kw or has_hbs_kw or has_drpc_kw:
        clean = strip_rust_comments_and_literals(raw)
        if has_disp_kw:
            idx = 0
            while True:
                m = DISPATCH_RPC_RE.search(clean, idx)
                if not m:
                    break
                has_disp = True
                open_p = m.end() - 1
                depth = 1
                last_comma = prev_comma = open_p + 1
                pos = len(clean)
                for pm in COMMA_PAREN_RE.finditer(clean, open_p + 1):
                    ch = pm.group(0)
                    p_idx = pm.start()
                    if ch == "(":
                        depth += 1
                    elif ch == ")":
                        depth -= 1
                        if depth == 0:
                            pos = p_idx
                            break
                    elif ch == "," and depth == 1:
                        prev_comma = last_comma
                        last_comma = p_idx + 1
                tail = clean[last_comma:pos].strip()
                last_arg = clean[prev_comma:last_comma - 1].strip() if (not tail and last_comma > open_p + 1) else tail
                if last_arg == "None":
                    raw_none += 1
                idx = pos + 1
        if has_dl_kw:
            dl_test = count_direct_layer_calls(clean)
        if has_hbs_kw:
            hbs = count_hand_built_sessions_clean(clean)
        if has_drpc_kw:
            drpc = count_discarded_rpc_results_clean(clean)
    rec = {"has_disp": has_disp, "raw_none": raw_none, "dl_test": dl_test, "hbs": hbs, "drpc": drpc}
    it_cache[ckey] = rec
    if stat_it is not None:
        stat_it[cache_id] = {"sig": sig, "rec": rec}
    return rec, True, stat_it is not None


def tokenize_rust_for_lock_rank(src):
    toks = []
    pos = 0
    n = len(src)
    while pos < n:
        m = RUST_TOK_RE.search(src, pos)
        if not m:
            break
        raw_t = m.group(0)
        if raw_t.startswith("//"):
            pos = m.end()
        elif raw_t == "/*":
            depth = 1
            cur = m.end()
            while cur < n and depth > 0:
                no = src.find("/*", cur)
                nc = src.find("*/", cur)
                if nc < 0:
                    cur = n
                    break
                if 0 <= no < nc:
                    depth += 1
                    cur = no + 2
                else:
                    depth -= 1
                    cur = nc + 2
            pos = cur
        elif m.group(1) is not None:
            hashes = m.group(1)
            end_q = src.find('"' + hashes, m.end())
            pos = n if end_q < 0 else end_q + 1 + len(hashes)
            toks.append(("Other", ""))
        elif m.group(2) is not None:
            toks.append(("RawIdent", raw_t))
            pos = m.end()
        elif m.group(3) is not None:
            toks.append(("Ident", m.group(3)))
            pos = m.end()
        elif m.group(4) is not None:
            toks.append(("Punct", m.group(4)))
            pos = m.end()
        else:
            toks.append(("Other", ""))
            pos = m.end()
    return toks


def scan_lock_rank_sites(src):
    tokens = tokenize_rust_for_lock_rank(src)
    brace_depth = 0
    fn_stack = []
    pending_fn = None
    pending_paren = 0
    sites = set()
    nt = len(tokens)
    for idx, (kind, text) in enumerate(tokens):
        if pending_fn is not None and kind == "Punct":
            if text == "(":
                pending_paren += 1
            elif text == ")" and pending_paren > 0:
                pending_paren -= 1
            elif text == ";" and pending_paren == 0:
                pending_fn = None
            elif text == "{" and pending_paren == 0:
                brace_depth += 1
                fn_stack.append((pending_fn, brace_depth))
                pending_fn = None
                continue
        if kind == "Punct":
            if text == "{":
                brace_depth += 1
            elif text == "}":
                brace_depth = max(0, brace_depth - 1)
                while fn_stack and fn_stack[-1][1] > brace_depth:
                    fn_stack.pop()
        elif kind == "Ident" and text == "fn" and pending_fn is None and idx + 1 < nt and tokens[idx + 1][0] == "Ident":
            pending_fn = tokens[idx + 1][1]
            pending_paren = 0

        if kind == "Ident" and text in LOCK_METHODS:
            is_call = False
            if idx + 1 < nt and tokens[idx + 1][0] == "Punct":
                if tokens[idx + 1][1] == "(":
                    is_call = True
                elif (
                    tokens[idx + 1][1] == ":"
                    and idx + 3 < nt
                    and tokens[idx + 2] == ("Punct", ":")
                    and tokens[idx + 3] == ("Punct", "<")
                ):
                    is_call = True
            if not is_call:
                continue
            enclosing_fn = fn_stack[-1][0] if fn_stack else "<module>"
            field_name = text
            if idx >= 1 and tokens[idx - 1] == ("Punct", ".") and idx >= 2:
                pk, pt = tokens[idx - 2]
                if pk in ("Ident", "RawIdent"):
                    field_name = text if pt == "self" else pt
                elif (pk, pt) == ("Punct", ")"):
                    pdepth = 1
                    k = max(0, idx - 3)
                    while True:
                        if tokens[k][0] == "Punct":
                            if tokens[k][1] == ")":
                                pdepth += 1
                            elif tokens[k][1] == "(":
                                pdepth -= 1
                                if pdepth == 0:
                                    break
                        if k == 0:
                            break
                        k -= 1
                    if k > 0 and pdepth == 0 and tokens[k - 1][0] in ("Ident", "RawIdent"):
                        field_name = tokens[k - 1][1]
            sites.add([enclosing_fn, field_name] if False else (enclosing_fn, field_name))
    return sites


def _normalize_rel_file(raw_file):
    f = raw_file.replace("\\", "/")
    idx = f.find("/crates/")
    if idx >= 0:
        return f[idx + 1:]
    if f.startswith("./"):
        return f[2:]
    return f


def _check_lock_rank_ratchet_cached(root, lock_cache=None, stat_lock=None):
    """Validate `crates/eve-db/lock_rank_ratchet.txt` identically to `eve_db::lock_rank::validate_ratchet_against_workspace`."""
    rel_ratchet = "crates/eve-db/lock_rank_ratchet.txt"
    full_ratchet = os.path.join(root, rel_ratchet)
    if not os.path.isfile(full_ratchet):
        return [], False, False
    lock_cache = lock_cache if lock_cache is not None else {}
    dirty = False
    stat_dirty = False
    violations = []
    seen = set()
    entries = []
    raw_lines = _read_text(full_ratchet).splitlines()
    for lineno, raw_line in enumerate(raw_lines, 1):
        trimmed = raw_line.strip()
        if not trimmed or trimmed.startswith("#"):
            continue
        parts = trimmed.split("\t")
        if len(parts) != 3:
            violations.append((
                "RATCHET_LOCK_RANK",
                "line %d: expected 3 tab-separated columns `<held>\\t<acq>\\t<file>::<fn>::<field>`" % lineno,
                rel_ratchet,
                lineno,
            ))
            continue
        try:
            held_rank = int(parts[0])
            acq_rank = int(parts[1])
            if not (0 <= held_rank <= 65535 and 0 <= acq_rank <= 65535):
                raise ValueError("out of u16 range")
        except ValueError:
            violations.append((
                "RATCHET_LOCK_RANK",
                "line %d: invalid rank integer in `%s`" % (lineno, trimmed),
                rel_ratchet,
                lineno,
            ))
            continue
        kparts = [p.strip() for p in parts[2].split("::")]
        if len(kparts) != 3 or any((not x or ":" in x) for x in kparts):
            violations.append((
                "RATCHET_LOCK_RANK",
                "line %d: ratchet key must use structured `<file>::<fn>::<field>` format (legacy `file:line:col` rejected): %s"
                % (lineno, parts[2]),
                rel_ratchet,
                lineno,
            ))
            continue
        rel_f = _normalize_rel_file(kparts[0])
        enc_fn, fld = kparts[1], kparts[2]
        tup = (held_rank, acq_rank, rel_f, enc_fn, fld)
        if tup in seen:
            violations.append((
                "RATCHET_LOCK_RANK",
                "line %d: duplicate ratchet entry `%d\\t%d\\t%s::%s::%s`" % (lineno, held_rank, acq_rank, rel_f, enc_fn, fld),
                rel_ratchet,
                lineno,
            ))
            continue
        seen.add(tup)
        entries.append((lineno, held_rank, acq_rank, rel_f, enc_fn, fld))

    if violations:
        return violations, dirty, stat_dirty

    mem_sites = {}
    for lineno, held_rank, acq_rank, rel_f, enc_fn, fld in entries:
        if held_rank == 20 and acq_rank == 20:
            violations.append((
                "RATCHET_LOCK_RANK",
                "forbidden 20 -> 20 same-rank Ballpark ratchet entry: %s::%s::%s" % (rel_f, enc_fn, fld),
                rel_ratchet,
                lineno,
            ))
        if held_rank in (41, 42) or acq_rank in (41, 42):
            violations.append((
                "RATCHET_LOCK_RANK",
                "stale RANK_SQLITE_CONN/FP (41/42) entry: %d -> %d %s::%s::%s"
                % (held_rank, acq_rank, rel_f, enc_fn, fld),
                rel_ratchet,
                lineno,
            ))
        if held_rank in (60, 40) and acq_rank in (20, 21):
            violations.append((
                "RATCHET_LOCK_RANK",
                "forbidden %d -> %d ratchet entry: %s::%s::%s" % (held_rank, acq_rank, rel_f, enc_fn, fld),
                rel_ratchet,
                lineno,
            ))
        if rel_f not in mem_sites:
            full_src = os.path.join(root, rel_f)
            if not os.path.isfile(full_src):
                violations.append((
                    "RATCHET_LOCK_RANK",
                    "ratchet entry references missing file %s" % rel_f,
                    rel_ratchet,
                    lineno,
                ))
                mem_sites[rel_f] = None
                continue
            sig = _file_sig(full_src)
            st_hit = stat_lock.get(rel_f) if stat_lock is not None else None
            if st_hit and st_hit.get("sig") == sig and isinstance(st_hit.get("sites"), list):
                mem_sites[rel_f] = {tuple(x) for x in st_hit["sites"]}
            else:
                raw_b = _read_bytes(full_src)
                lkey = "%s:%s" % (rel_f, hashlib.sha1(raw_b).hexdigest())
                cached = lock_cache.get(lkey)
                if isinstance(cached, dict) and isinstance(cached.get("sites"), list):
                    sites_list = cached["sites"]
                    mem_sites[rel_f] = {tuple(x) for x in sites_list}
                else:
                    src_txt = raw_b.decode("utf-8", errors="replace")
                    s_set = scan_lock_rank_sites(src_txt)
                    mem_sites[rel_f] = s_set
                    sites_list = sorted(list(x) for x in s_set)
                    lock_cache[lkey] = {"sig": sig, "sites": sites_list}
                    dirty = True
                if stat_lock is not None:
                    stat_lock[rel_f] = {"sig": sig, "sites": sites_list}
                    stat_dirty = True
        if mem_sites[rel_f] is not None and (enc_fn, fld) not in mem_sites[rel_f]:
            violations.append((
                "RATCHET_LOCK_RANK",
                "stale ratchet entry matches 0 live lock sites: %d -> %d %s::%s::%s"
                % (held_rank, acq_rank, rel_f, enc_fn, fld),
                rel_ratchet,
                lineno,
            ))
    return violations, dirty, stat_dirty


def check_lock_rank_ratchet(root, lock_cache=None):
    """Validate `crates/eve-db/lock_rank_ratchet.txt` identically to `eve_db::lock_rank::validate_ratchet_against_workspace`."""
    viols, dirty, _ = _check_lock_rank_ratchet_cached(root, lock_cache=lock_cache)
    return viols, dirty


# ---------------------------------------------------------------------------
# Conditional #1189 `client_compat_ratchet.json` scanner (exact Rust parity)
# ---------------------------------------------------------------------------

def _is_fn_def_header_b(b, start):
    pos = start
    while pos > 0 and chr(b[pos - 1]).isspace():
        pos -= 1
    return pos >= 2 and b[pos - 2:pos] == b"fn" and (pos == 2 or not _is_ident_b(b[pos - 3]))


def _find_fn_body_span(clean_b, fn_name):
    nb = fn_name.encode("ascii")
    idx = 0
    fn_start = None
    while True:
        p = clean_b.find(nb, idx)
        if p < 0:
            break
        if _is_word_at(clean_b, p, nb) and _is_fn_def_header_b(clean_b, p):
            fn_start = p
            break
        idx = p + len(nb)
    if fn_start is None:
        raise ValueError("missing function `%s`" % fn_name)
    pos = fn_start + len(nb)
    pd = brd = 0
    open_b = None
    while pos < len(clean_b):
        c = clean_b[pos]
        if c == 40:
            pd += 1
        elif c == 41:
            pd = max(0, pd - 1)
        elif c == 91:
            brd += 1
        elif c == 93:
            brd = max(0, brd - 1)
        elif c == 123 and pd == 0 and brd == 0:
            open_b = pos
            break
        pos += 1
    if open_b is None:
        raise ValueError("unopened body for `%s`" % fn_name)
    bd = 1
    cur = open_b + 1
    while cur < len(clean_b) and bd > 0:
        if clean_b[cur] == 123:
            bd += 1
        elif clean_b[cur] == 125:
            bd -= 1
            if bd == 0:
                return open_b, cur
        cur += 1
    raise ValueError("unclosed body for `%s`" % fn_name)


def _find_if_header_end(clean_b, if_pos, limit):
    k = if_pos + 2
    kp = kbr = 0
    while k < limit:
        c = clean_b[k]
        if c == 40:
            kp += 1
        elif c == 41:
            kp = max(0, kp - 1)
        elif c == 91:
            kbr += 1
        elif c == 93:
            kbr = max(0, kbr - 1)
        elif c == 123 and kp == 0 and kbr == 0:
            return k
        k += 1
    raise ValueError("unterminated `if` header at byte offset %d" % if_pos)


def _collect_top_if(clean_b, fn_name):
    bo, bc = _find_fn_body_span(clean_b, fn_name)
    bd, pd, brd = 1, 0, 0
    hdrs = []
    i = bo + 1
    while i < bc:
        if bd == 1 and pd == 0 and brd == 0 and _is_word_at(clean_b, i, b"if"):
            hdrs.append((i, _find_if_header_end(clean_b, i, bc)))
        c = clean_b[i]
        if c == 123:
            bd += 1
        elif c == 125:
            bd = max(0, bd - 1)
        elif c == 40:
            pd += 1
        elif c == 41:
            pd = max(0, pd - 1)
        elif c == 91:
            brd += 1
        elif c == 93:
            brd = max(0, brd - 1)
        i += 1
    return hdrs


def _parse_quoted_at(b, oq):
    if oq >= len(b) or b[oq] != 34:
        return None
    out = bytearray()
    i = oq + 1
    while i < len(b):
        ch = b[i]
        if ch == 92 and i + 1 < len(b):
            esc = b[i + 1]
            out.append({34: 34, 92: 92, 110: 10, 114: 13, 116: 9}.get(esc, esc))
            i += 2
            continue
        if ch == 34:
            return out.decode("utf-8", errors="replace"), i + 1
        out.append(ch)
        i += 1
    return None


def _skip_ws_comments_b(b, i):
    n = len(b)
    while i < n:
        if chr(b[i]).isspace():
            i += 1
        elif i + 1 < n and b[i:i + 2] == b"//":
            while i < n and b[i] != 10:
                i += 1
        elif i + 1 < n and b[i:i + 2] == b"/*":
            d = 1
            i += 2
            while i < n and d > 0:
                if b[i:i + 2] == b"/*":
                    d += 1
                    i += 2
                elif b[i:i + 2] == b"*/":
                    d -= 1
                    i += 2
                else:
                    i += 1
        else:
            break
    return i


def _extract_str_lits(rb):
    n = len(rb)
    out = []
    i = 0
    while i < n:
        if i + 1 < n and rb[i] == 47 and rb[i + 1] in (47, 42):
            i = _skip_ws_comments_b(rb, i)
        elif rb[i] == 34:
            pq = _parse_quoted_at(rb, i)
            if pq:
                out.append(pq[0])
                i = pq[1]
            else:
                i += 1
        elif rb[i] == 39:
            if i + 2 < n and rb[i + 1] == 92:
                k = i + 2
                lim = min(i + 10, n)
                while k < lim and rb[k] not in (39, 10):
                    k += 1
                if k < lim and rb[k] == 39:
                    i = k + 1
                    continue
            elif i + 2 < n and rb[i + 2] == 39 and rb[i + 1] != 10:
                i += 3
                continue
            i += 1
        else:
            i += 1
    return out


def _extract_var_matches(cb, rb, var_name):
    vb = var_name.encode("ascii")
    out = []
    i = 0
    while i < len(cb):
        if _is_word_at(cb, i, vb):
            after = i + len(vb)
            while after < len(cb) and chr(cb[after]).isspace():
                after += 1
            if _is_prec_matches(cb, i) and after < len(cb) and cb[after] == 44:
                ps = after + 1
                k = ps
                kp = 1
                kbr = 0
                pe = len(cb)
                while k < len(cb) and kp > 0:
                    if kp == 1 and kbr == 0 and _is_word_at(cb, k, b"if"):
                        pe = k
                        break
                    c = cb[k]
                    if c == 40:
                        kp += 1
                    elif c == 41:
                        kp -= 1
                        if kp == 0:
                            pe = k
                            break
                    elif c == 91:
                        kbr += 1
                    elif c == 93:
                        kbr = max(0, kbr - 1)
                    k += 1
                out.extend(_extract_str_lits(rb[ps:pe]))
                i = pe
                continue
            elif (
                after + 2 <= len(cb)
                and cb[after:after + 2] == b"=="
                and (after + 2 == len(cb) or cb[after + 2] != 61)
            ):
                lp = _skip_ws_comments_b(rb, after + 2)
                pq = _parse_quoted_at(rb, lp)
                if pq:
                    out.append(pq[0])
                    i = pq[1]
                    continue
        i += 1
    return out


def _scan_client_compat_rs(compat_path):
    raw_b = _read_bytes(compat_path)
    clean_s = strip_rust_comments_and_literals(raw_b.decode("latin1"))
    clean_b = clean_s.encode("latin1")

    lines = clean_s.splitlines()
    prod_lines = len(lines)
    for idx, ln in enumerate(lines):
        if "".join(ln.split()).startswith("#[cfg(test)]"):
            prod_lines = idx
            break

    known = set()
    rpc_hdrs = _collect_top_if(clean_b, "normalize_macho_rpc_reply_at")
    for s, e in rpc_hdrs:
        svcs = _extract_var_matches(clean_b[s:e], raw_b[s:e], "service")
        meths = _extract_var_matches(clean_b[s:e], raw_b[s:e], "method")
        if not svcs or not meths:
            raise ValueError("could not extract (service, method) literals from RPC compat header")
        for svc in svcs:
            for meth in meths:
                known.add("rpc:%s.%s" % (svc, meth))

    sup_hdrs = _collect_top_if(clean_b, "should_suppress_macho_notification")
    for s, e in sup_hdrs:
        evs = _extract_var_matches(clean_b[s:e], raw_b[s:e], "event")
        if not evs:
            raise ValueError("could not extract `event` literals from suppress header")
        for ev in evs:
            known.add("suppress:%s" % ev)

    bo, bc = _find_fn_body_span(clean_b, "normalize_macho_notification_with_sde")
    m_match = re.search(rb"\bmatch\s+event\s*\{", clean_b[bo + 1:bc])
    if not m_match:
        raise ValueError("missing `match event {` in `normalize_macho_notification_with_sde`")
    mo = bo + 1 + m_match.end() - 1
    bd = pd = brd = 0
    ps = mo + 1
    notify_arms = 0
    i = mo + 1
    while i < bc:
        if bd == 0 and pd == 0 and brd == 0:
            if clean_b[i] == 125:
                break
            if i + 1 < bc and clean_b[i:i + 2] == b"=>":
                evs = _extract_str_lits(raw_b[ps:i])
                if evs:
                    notify_arms += 1
                    for ev in evs:
                        known.add("notify:%s" % ev)
                ps = None
                i += 2
                continue
            if clean_b[i] == 44:
                ps = i + 1
                i += 1
                continue
        c = clean_b[i]
        if c == 123:
            bd += 1
        elif c == 125:
            bd = max(0, bd - 1)
            if bd == 0 and pd == 0 and brd == 0:
                ps = i + 1
        elif c == 40:
            pd += 1
        elif c == 41:
            pd = max(0, pd - 1)
        elif c == 91:
            brd += 1
        elif c == 93:
            brd = max(0, brd - 1)
        i += 1

    rewrites = 0
    # 1. `normalize_destiny_update_arg`: top-level `if` checks on `name` (0 when deleted).
    try:
        uo, uc = _find_fn_body_span(clean_b, "normalize_destiny_update_arg")
    except ValueError:
        uo = uc = None
    if uo is not None:
        pd = brd = 0
        i = uo + 1
        while i < uc:
            if pd == 0 and brd == 0 and _is_word_at(clean_b, i, b"if"):
                he = _find_if_header_end(clean_b, i, uc)
                ns = _extract_var_matches(clean_b[i:he], raw_b[i:he], "name")
                if ns:
                    rewrites += 1
                    for n in ns:
                        known.add("destiny:update:%s" % n)
            c = clean_b[i]
            if c == 40:
                pd += 1
            elif c == 41:
                pd = max(0, pd - 1)
            elif c == 91:
                brd += 1
            elif c == 93:
                brd = max(0, brd - 1)
            i += 1

    # 2. `normalize_destiny_payload_arg` (0 when deleted or trivial):
    #    (a) `fname` filter clauses in `PyRep::List(items)`
    #    (b) condition headers in `PyRep::Tuple(...) => {` (`name` branches + string literals)
    try:
        po, pc = _find_fn_body_span(clean_b, "normalize_destiny_payload_arg")
    except ValueError:
        po = pc = None
    if po is not None:
        cs = ce = None
        for fm in re.finditer(rb"\.filter(?!\w)\s*\(", clean_b[po + 1:pc]):
            cur = po + 1 + fm.end()
            cp = 1
            while cur < pc and cp > 0:
                if cp == 1 and clean_b[cur] == 123:
                    cand_s = cur + 1
                    cb2 = 1
                    cand_e = cand_s
                    while cand_e < pc and cb2 > 0:
                        if clean_b[cand_e] == 123:
                            cb2 += 1
                        elif clean_b[cand_e] == 125:
                            cb2 -= 1
                            if cb2 == 0:
                                break
                        cand_e += 1
                    cs, ce = cand_s, cand_e
                    break
                if clean_b[cur] == 40:
                    cp += 1
                elif clean_b[cur] == 41:
                    cp -= 1
                cur += 1
            if cs is not None:
                break

        if cs is not None and ce is not None:
            last_semi = None
            lb = lp = lbr = 0
            for k in range(cs, ce):
                c = clean_b[k]
                if c == 123:
                    lb += 1
                elif c == 125:
                    lb = max(0, lb - 1)
                elif c == 40:
                    lp += 1
                elif c == 41:
                    lp = max(0, lp - 1)
                elif c == 91:
                    lbr += 1
                elif c == 93:
                    lbr = max(0, lbr - 1)
                elif c == 59 and lb == 0 and lp == 0 and lbr == 0:
                    last_semi = k
            es = cs if last_semi is None else last_semi + 1
            conj_s = es
            cp = cb2 = cbr = 0
            conjs = []
            k = es
            while k < ce:
                if cb2 == 0 and cp == 0 and cbr == 0 and k + 1 < ce and clean_b[k:k + 2] == b"&&":
                    conjs.append((conj_s, k))
                    conj_s = k + 2
                    k += 2
                    continue
                c = clean_b[k]
                if c == 123:
                    cb2 += 1
                elif c == 125:
                    cb2 = max(0, cb2 - 1)
                elif c == 40:
                    cp += 1
                elif c == 41:
                    cp = max(0, cp - 1)
                elif c == 91:
                    cbr += 1
                elif c == 93:
                    cbr = max(0, cbr - 1)
                k += 1
            conjs.append((conj_s, ce))
            for a_i, b_i in conjs:
                if re.search(rb"\bfname\b", clean_b[a_i:b_i]):
                    rewrites += 1
                    for lit in _extract_str_lits(raw_b[a_i:b_i]):
                        known.add("destiny:payload:%s" % lit)

        ao = None
        tuple_search = po
        while True:
            tpos = clean_b.find(b"PyRep::Tuple", tuple_search, pc)
            if tpos < 0:
                break
            after_pat = _skip_ws_comments_b(clean_b, tpos + len(b"PyRep::Tuple"))
            if after_pat < pc and clean_b[after_pat] == 40:
                pat_p = 1
                after_pat += 1
                while after_pat < pc and pat_p > 0:
                    if clean_b[after_pat] == 40:
                        pat_p += 1
                    elif clean_b[after_pat] == 41:
                        pat_p -= 1
                    after_pat += 1
                arrow_pos = _skip_ws_comments_b(clean_b, after_pat)
                if arrow_pos + 1 < pc and clean_b[arrow_pos:arrow_pos + 2] == b"=>":
                    open_brace = _skip_ws_comments_b(clean_b, arrow_pos + 2)
                    if open_brace < pc and clean_b[open_brace] == 123:
                        ao = open_brace
                        break
            tuple_search = tpos + len(b"PyRep::Tuple")

        if ao is not None:
            ab = 1
            ac = ao + 1
            while ac < pc and ab > 0:
                if clean_b[ac] == 123:
                    ab += 1
                elif clean_b[ac] == 125:
                    ab -= 1
                    if ab == 0:
                        break
                ac += 1
            tp = tbr = 0
            ti = ao + 1
            while ti < ac:
                if tp == 0 and tbr == 0 and _is_word_at(clean_b, ti, b"if"):
                    he = _find_if_header_end(clean_b, ti, ac)
                    if _extract_var_matches(clean_b[ti:he], raw_b[ti:he], "name"):
                        rewrites += 1
                    for lit in _extract_str_lits(raw_b[ti:he]):
                        known.add("destiny:payload:%s" % lit)
                c = clean_b[ti]
                if c == 40:
                    tp += 1
                elif c == 41:
                    tp = max(0, tp - 1)
                elif c == 91:
                    tbr += 1
                elif c == 93:
                    tbr = max(0, tbr - 1)
                ti += 1

    return {
        "rpc_rules": len(rpc_hdrs),
        "suppress_rules": len(sup_hdrs),
        "notify_arms": notify_arms,
        "destiny_rewrites": rewrites,
        "production_lines": prod_lines,
        "known_rules": known,
    }


def _count_sequencer_set_state_rewrites(prod_clean):
    """Exact Python mirror of `client_compat_ratchet.rs::count_sequencer_set_state_rewrites`."""
    prefixes = (b"restamp_", b"rewrite_set_state", b"patch_set_state")
    b = prod_clean.encode("utf-8", errors="replace")
    n = len(b)
    count = 0
    idx = 0
    while idx < n:
        if not (_is_ident_b(b[idx]) and (idx == 0 or not _is_ident_b(b[idx - 1]))):
            idx += 1
            continue
        end = idx + 1
        while end < n and _is_ident_b(b[end]):
            end += 1
        ident = b[idx:end]
        after = end
        while after < n and chr(b[after]).isspace():
            after += 1
        if any(ident.startswith(p) for p in prefixes):
            if _is_fn_def_header_b(b, idx) or (after < n and b[after] == 40):
                count += 1
        elif ident == b"copy_from_slice" and after < n and b[after] == 40:
            before = idx
            while before > 0 and chr(b[before - 1]).isspace():
                before -= 1
            if before > 0 and b[before - 1] == 46 and (before == 1 or b[before - 2] != 46):
                count += 1
        idx = end
    return count


def _validate_per_file_map(
    category,
    label,
    rel_path,
    baseline_map,
    observed_map,
    zero_required=False,
    legacy_eve_server_prefix=None,
):
    """Validate a v2 per-file ratchet map (`observed[file] <= baseline.get(file, 0)`).

    Missing keys imply baseline 0. Never raises on `observed < baseline` for non-zero baselines (#1538).
    When `legacy_eve_server_prefix` is supplied (e.g. `'crates/eve-server/src/'`), seamlessly bridges
    legacy bare `eve-server` keys and canonical repo-relative keys (`workspace_layout.rs` parity) while
    rejecting duplicate aliases in the same baseline map."""
    viols = []
    if not isinstance(baseline_map, dict):
        return [(category, "%s in %s must be a JSON object mapping file -> positive count" % (label, rel_path), rel_path, 1)]
    keys = list(baseline_map.keys())
    if any(not isinstance(k, str) for k in keys) or any(keys[i] >= keys[i + 1] for i in range(len(keys) - 1)):
        viols.append((category, "%s file keys in %s must be strictly sorted and deduplicated" % (label, rel_path), rel_path, 1))
    cleaned = {}
    canonical_seen = {}
    for k, v in baseline_map.items():
        if not isinstance(v, int) or isinstance(v, bool) or v <= 0:
            viols.append((category, "%s entry %r in %s must have a positive integer count (got %r)" % (label, k, rel_path, v), rel_path, 1))
        else:
            cleaned[k] = v
            if legacy_eve_server_prefix and isinstance(k, str):
                canon_k = rl.normalize_ratchet_key(k, legacy_eve_server_prefix=legacy_eve_server_prefix)
                prev_k = canonical_seen.get(canon_k)
                if prev_k is not None and prev_k != k:
                    viols.append((
                        category,
                        "%s in %s contains duplicate alias keys %r and %r for %s"
                        % (label, rel_path, prev_k, k, canon_k),
                        rel_path,
                        1,
                    ))
                else:
                    canonical_seen[canon_k] = k
    if zero_required and cleaned:
        viols.append((category, "%s marks zero_required=true with non-empty baseline files (%d entries)" % (label, len(cleaned)), rel_path, 1))
        return viols
    for rel_f in sorted(observed_map):
        obs_c = int(observed_map[rel_f] or 0)
        if obs_c <= 0:
            continue
        if zero_required:
            base_c = 0
        else:
            found = rl.lookup_baseline_count(cleaned, rel_f, legacy_eve_server_prefix=legacy_eve_server_prefix)
            base_c = int(found) if found is not None else 0
        if obs_c > base_c:
            viols.append((
                category,
                "%s regressed in %s: observed %d > baseline %d (per-file ratchet #1538)"
                % (label, rel_f, obs_c, base_c),
                rel_path,
                1,
            ))
    return viols


def _preceded_by_return_arrow(clean, pos):
    """Return True iff `clean[:pos]` ends with `->` followed by optional whitespace and path segments."""
    k = pos
    while k > 0:
        while k > 0 and clean[k - 1] in " \t\n\x0c\r":
            k -= 1
        if k >= 2 and clean[k - 2:k] == "::":
            k -= 2
            while k > 0 and clean[k - 1] in " \t\n\x0c\r":
                k -= 1
            ident_end = k
            while k > 0 and _pg_is_ident_ch(clean[k - 1]):
                k -= 1
            if k < ident_end:
                continue
            break
        break
    while k > 0 and clean[k - 1] in " \t\n\x0c\r":
        k -= 1
    return k >= 2 and clean[k - 2:k] == "->"


def count_hand_built_sessions_clean(clean):
    """Count hand-built `SessionState { ... }` struct literals on already-stripped Rust source (#1540).

    Excludes function/closure return type annotations like `-> SessionState {` or `-> path::SessionState {`.
    """
    if "SessionState" not in clean:
        return 0
    count = 0
    for m in TEST_FIXTURE_SESSION_LIT_RE.finditer(clean):
        if not _preceded_by_return_arrow(clean, m.start()):
            count += 1
    return count


def count_hand_built_sessions(src):
    """Count hand-built `SessionState { ... }` struct literals in Rust source (#1540)."""
    return count_hand_built_sessions_clean(strip_rust_comments_and_literals(src))


def count_discarded_rpc_results_clean(clean):
    """Exact mirror of `test_fixture_ratchet.rs::count_discarded_rpc_results` on already-stripped Rust source."""
    if "let" not in clean:
        return 0
    n = len(clean)
    count = 0
    pos = 0
    while pos < n:
        m = TEST_FIXTURE_LET_DISCARD_RE.search(clean, pos)
        if not m:
            break
        start_stmt = m.end()
        pd = bd = cd = 0
        end_stmt = n
        for dm in TEST_FIXTURE_DELIM_RE.finditer(clean, start_stmt):
            ch = dm.group(0)
            if ch == "(":
                pd += 1
            elif ch == ")":
                if pd > 0:
                    pd -= 1
            elif ch == "[":
                bd += 1
            elif ch == "]":
                if bd > 0:
                    bd -= 1
            elif ch == "{":
                cd += 1
            elif ch == "}":
                if cd == 0:
                    end_stmt = dm.start()
                    break
                cd -= 1
            elif ch == ";" and pd == 0 and bd == 0 and cd == 0:
                end_stmt = dm.start()
                break
        if TEST_FIXTURE_STMT_RPC_RE.search(clean, start_stmt, end_stmt):
            count += 1
        pos = end_stmt + 1
    return count


def count_discarded_rpc_results(src):
    """Count `let _ = <rpc>;` / `let _name = <rpc>;` discarded RPC statements in Rust source (#1540)."""
    return count_discarded_rpc_results_clean(strip_rust_comments_and_literals(src))


def scan_test_fixture_per_file(root, it_cache=None, stat_it=None, allow_missing_it_dir=False):
    """Exact per-file mirror of `test_fixture_ratchet.rs::scan_it_fixture_counts_in_dirs` (#1540)."""
    it_layout = rl.resolve_server_it_layout(root, require_exists=not allow_missing_it_dir)
    scan_roots = rl.resolve_server_it_scan_roots(root, it_layout=it_layout, require_exists=not allow_missing_it_dir)
    sessions = {}
    discards = {}
    if not scan_roots:
        return {"hand_built_sessions": sessions, "discarded_rpc_results": discards}
    cache = {} if it_cache is None else it_cache
    for prefix_rel, it_dir in scan_roots:
        it_prefix = prefix_rel.rstrip("/") + "/"
        for p in sorted(glob.glob(os.path.join(it_dir, "**", "*.rs"), recursive=True)):
            rel_in_it = os.path.relpath(p, it_dir).replace("\\", "/")
            rec, _, _ = _scan_it_file(p, rel_in_it, cache, stat_it=stat_it, cache_key_prefix=it_prefix)
            key = it_prefix + rel_in_it
            if rec.get("hbs", 0) > 0:
                sessions[key] = int(rec["hbs"])
            if rec.get("drpc", 0) > 0:
                discards[key] = int(rec["drpc"])
    return {
        "hand_built_sessions": dict(sorted(sessions.items())),
        "discarded_rpc_results": dict(sorted(discards.items())),
    }


def check_test_fixture_ratchet(root, rel_path=TEST_FIXTURE_REL, observed_per_file=None):
    """Validate v2 per-file `test_fixture_ratchet.json` (#1540 / #1538) when present."""
    full_path = os.path.join(root, rel_path)
    if not os.path.isfile(full_path):
        return []
    try:
        doc = _read_json(full_path)
    except (OSError, ValueError) as e:
        return [("RATCHET_TEST_FIXTURE", "Failed to parse %s: %s" % (rel_path, e), rel_path, 1)]
    if not isinstance(doc, dict) or int(doc.get("version", 0) or 0) != 2:
        return [("RATCHET_TEST_FIXTURE", "%s expected version 2 ratchet" % rel_path, rel_path, 1)]
    patterns = doc.get("patterns")
    if not isinstance(patterns, dict):
        return [("RATCHET_TEST_FIXTURE", "%s missing `patterns` map" % rel_path, rel_path, 1)]

    obs = scan_test_fixture_per_file(root) if observed_per_file is None else observed_per_file
    violations = []
    for pat in TEST_FIXTURE_PATTERNS:
        spec = patterns.get(pat)
        if not isinstance(spec, dict):
            violations.append((
                "RATCHET_TEST_FIXTURE",
                "Missing `%s` pattern in %s" % (pat, rel_path),
                rel_path,
                1,
            ))
            continue
        violations.extend(
            _validate_per_file_map(
                "RATCHET_TEST_FIXTURE",
                "test_fixture pattern '%s'" % pat,
                rel_path,
                spec.get("files"),
                obs.get(pat, {}),
                zero_required=bool(spec.get("zero_required") is True),
            )
        )
    return violations


_WS_4_BYTES = frozenset((9, 10, 13, 32))
_SYS_LIFECYCLE_TOP_KEYS = frozenset({"version", "description", "rules"})
_SYS_LIFECYCLE_RULE_KEYS = frozenset({"zero_required", "owning_issue", "path_include", "regex", "description", "files"})


def _skip_ws_4_b(b, i):
    n = len(b)
    while i < n and b[i] in _WS_4_BYTES:
        i += 1
    return i


def _is_call_like_suffix_b(b, ident_end):
    """Exact mirror of `system_lifecycle_ratchet.rs::is_call_like_suffix`."""
    n = len(b)
    pos = _skip_ws_4_b(b, ident_end)
    if pos < n and b[pos] == 40:  # '('
        return True
    if pos < n and b[pos] == 41:  # ')' -> parenthesized UFCS `(Type::fn)(...)`
        after = _skip_ws_4_b(b, pos + 1)
        return after < n and b[after] == 40
    if pos + 1 < n and b[pos] == 58 and b[pos + 1] == 58:  # '::' -> turbofish `helper::<...>(...)`
        cur = _skip_ws_4_b(b, pos + 2)
        if cur < n and b[cur] == 60:  # '<'
            depth = 1
            cur += 1
            while cur < n and depth > 0:
                if cur + 1 < n and b[cur] == 45 and b[cur + 1] == 62:  # '->'
                    cur += 2
                    continue
                if b[cur] == 60:
                    depth += 1
                elif b[cur] == 62:
                    depth -= 1
                cur += 1
            cur = _skip_ws_4_b(b, cur)
            return cur < n and b[cur] == 40
    return False


def _count_ident_calls(prod_src, prefixes, candidates):
    """Exact mirror of `system_lifecycle_ratchet.rs::count_ident_calls` on stripped prod Rust source."""
    if not any(p in prod_src for p in prefixes):
        return 0
    b = prod_src.encode("utf-8")
    n = len(b)
    count = 0
    for prefix in prefixes:
        if prefix not in prod_src:
            continue
        pb = prefix.encode("ascii")
        plen = len(pb)
        idx = 0
        while True:
            i = b.find(pb, idx)
            if i < 0:
                break
            idx = i + plen
            if i > 0 and _is_ident_b(b[i - 1]):
                continue
            ident_end = i + plen
            while ident_end < n and _is_ident_b(b[ident_end]):
                ident_end += 1
            ident = b[i:ident_end].decode("ascii", errors="ignore")
            if ident in candidates and not _is_fn_def_header_b(b, i) and _is_call_like_suffix_b(b, ident_end):
                count += 1
    return count


def count_get_or_spawn_calls(prod_src):
    """Count non-definition `get_or_spawn` / `get_or_spawn_if_runtime` calls in stripped prod Rust source (#1542)."""
    return _count_ident_calls(prod_src, ("get_or_spawn",), frozenset(("get_or_spawn", "get_or_spawn_if_runtime")))


def count_seed_if_missing_calls(prod_src):
    """Count non-definition `#1542` seed-if-missing helper calls in stripped prod `services/` Rust source."""
    return _count_ident_calls(prod_src, ("ensure_", "seed_"), SEED_IF_MISSING_HELPERS)


def scan_system_lifecycle_per_file(root, src_cache=None, stat_src=None, canonical_keys=False):
    """Exact per-file mirror of `system_lifecycle_ratchet.rs::SystemLifecycleRatchet::verify_workspace` (#1542)."""
    server_roots = rl.discover_server_source_roots(root)
    spawn_obs = {}
    seed_obs = {}
    if not server_roots:
        return {
            SYSTEM_LIFECYCLE_RULE_GET_OR_SPAWN: spawn_obs,
            SYSTEM_LIFECYCLE_RULE_SEED_IF_MISSING: seed_obs,
        }
    cache = {} if src_cache is None else src_cache
    for sr in server_roots:
        crate_name = sr["crate_name"]
        src_dir = sr["src_dir"]
        for p in sorted(glob.glob(os.path.join(src_dir, "**", "*.rs"), recursive=True)):
            rel_in_src = os.path.relpath(p, src_dir).replace("\\", "/")
            if is_test_only_rel_path(rel_in_src):
                continue
            rec, _, _ = _scan_server_src_file(p, rel_in_src, cache, stat_src=stat_src, crate_name=crate_name)
            emit_key = rl.ratchet_key_for_src_rel(crate_name, rel_in_src, canonical=canonical_keys)
            if rec.get("sl_spawn", 0) > 0:
                spawn_obs[emit_key] = int(rec["sl_spawn"])
            if rec.get("sl_seed", 0) > 0:
                seed_obs[emit_key] = int(rec["sl_seed"])
    return {
        SYSTEM_LIFECYCLE_RULE_GET_OR_SPAWN: dict(sorted(spawn_obs.items())),
        SYSTEM_LIFECYCLE_RULE_SEED_IF_MISSING: dict(sorted(seed_obs.items())),
    }


def check_system_lifecycle_ratchet(root, rel_path=SYSTEM_LIFECYCLE_REL, observed_per_file=None):
    """Validate v2 per-file `system_lifecycle_ratchet.json` (#1542 / #1538) when present."""
    full_path = os.path.join(root, rel_path)
    if not os.path.isfile(full_path):
        return []
    try:
        doc = _read_json(full_path)
    except (OSError, ValueError) as e:
        return [("RATCHET_SYSTEM_LIFECYCLE", "Failed to parse %s: %s" % (rel_path, e), rel_path, 1)]
    if not isinstance(doc, dict):
        return [("RATCHET_SYSTEM_LIFECYCLE", "%s root must be a JSON object" % rel_path, rel_path, 1)]
    extra_top = sorted(set(doc.keys()) - _SYS_LIFECYCLE_TOP_KEYS)
    if extra_top:
        return [("RATCHET_SYSTEM_LIFECYCLE", "%s contains unknown top-level field(s): %s" % (rel_path, extra_top), rel_path, 1)]
    if int(doc.get("version", 0) or 0) != 2:
        return [("RATCHET_SYSTEM_LIFECYCLE", "%s expected version 2 ratchet (got %r)" % (rel_path, doc.get("version")), rel_path, 1)]
    if not isinstance(doc.get("description"), str) or not doc["description"].strip():
        return [("RATCHET_SYSTEM_LIFECYCLE", "%s must declare non-empty description" % rel_path, rel_path, 1)]
    rules = doc.get("rules")
    if not isinstance(rules, dict):
        return [("RATCHET_SYSTEM_LIFECYCLE", "%s missing `rules` map" % rel_path, rel_path, 1)]

    violations = []
    for req in SYSTEM_LIFECYCLE_RULES:
        if req not in rules:
            violations.append(("RATCHET_SYSTEM_LIFECYCLE", "%s missing required rule '%s'" % (rel_path, req), rel_path, 1))
    for rname in sorted(rules):
        if rname not in SYSTEM_LIFECYCLE_RULES:
            violations.append(("RATCHET_SYSTEM_LIFECYCLE", "Unknown rule '%s' in %s" % (rname, rel_path), rel_path, 1))
            continue
        spec = rules[rname]
        if not isinstance(spec, dict):
            violations.append(("RATCHET_SYSTEM_LIFECYCLE", "Rule '%s' in %s must be an object" % (rname, rel_path), rel_path, 1))
            continue
        extra_rk = sorted(set(spec.keys()) - _SYS_LIFECYCLE_RULE_KEYS)
        if extra_rk:
            violations.append(("RATCHET_SYSTEM_LIFECYCLE", "Rule '%s' in %s contains unknown field(s): %s" % (rname, rel_path, extra_rk), rel_path, 1))
        ow = spec.get("owning_issue")
        if not isinstance(ow, int) or isinstance(ow, bool) or ow <= 0:
            violations.append(("RATCHET_SYSTEM_LIFECYCLE", "Rule '%s' must declare positive integer owning_issue" % rname, rel_path, 1))
        if not isinstance(spec.get("regex"), str) or not spec["regex"].strip() or not isinstance(spec.get("description"), str) or not spec["description"].strip():
            violations.append(("RATCHET_SYSTEM_LIFECYCLE", "Rule '%s' must declare non-empty regex and description" % rname, rel_path, 1))
        pinc = spec.get("path_include")
        if rname == SYSTEM_LIFECYCLE_RULE_SEED_IF_MISSING and pinc != "services/":
            violations.append(("RATCHET_SYSTEM_LIFECYCLE", "Rule '%s' must scope path_include to 'services/'" % rname, rel_path, 1))
        if pinc is not None and isinstance(spec.get("files"), dict):
            for rel_k in sorted(spec["files"]):
                stripped_k = rl.strip_server_src_prefix(str(rel_k))
                if not stripped_k.startswith(pinc):
                    violations.append(("RATCHET_SYSTEM_LIFECYCLE", "Rule '%s' baseline entry '%s' must be under '%s'" % (rname, rel_k, pinc), rel_path, 1))

    if violations:
        return violations

    obs = scan_system_lifecycle_per_file(root) if observed_per_file is None else observed_per_file
    for rname in SYSTEM_LIFECYCLE_RULES:
        spec = rules[rname]
        violations.extend(
            _validate_per_file_map(
                "RATCHET_SYSTEM_LIFECYCLE",
                "system_lifecycle rule '%s'" % rname,
                rel_path,
                spec.get("files"),
                obs.get(rname, {}),
                zero_required=bool(spec.get("zero_required") is True),
                legacy_eve_server_prefix=rl.LEGACY_EVE_SERVER_SRC_PREFIX,
            )
        )
    return violations


# ---------------------------------------------------------------------------
# Conditional #1583 `process_global_ratchet.json` scanner (exact Rust parity)
# ---------------------------------------------------------------------------

_PG_WS = frozenset(" \t\n\x0c\r")
_PG_KIND_ORDER = {k: idx for idx, k in enumerate(PROCESS_GLOBAL_KINDS)}


def _pg_is_ident_start_ch(ch):
    o = ord(ch)
    return (65 <= o <= 90) or (97 <= o <= 122) or o == 95


def _pg_is_ident_ch(ch):
    o = ord(ch)
    return (65 <= o <= 90) or (97 <= o <= 122) or (48 <= o <= 57) or o == 95


def _pg_starts_with_word(s, idx, word):
    end = idx + len(word)
    if end > len(s) or s[idx:end] != word:
        return False
    left_ok = idx == 0 or not _pg_is_ident_ch(s[idx - 1])
    right_ok = end == len(s) or not _pg_is_ident_ch(s[end])
    return left_ok and right_ok


def _pg_skip_ws(s, pos):
    n = len(s)
    while pos < n and s[pos] in _PG_WS:
        pos += 1
    return pos


def _pg_find_matching_delim_end(s, pos, open_ch, close_ch):
    n = len(s)
    depth = 1
    while pos < n and depth > 0:
        ch = s[pos]
        if ch == open_ch:
            depth += 1
        elif ch == close_ch:
            depth -= 1
        pos += 1
    return pos


def _pg_skip_visibility(s, pos):
    pos = _pg_skip_ws(s, pos)
    if not _pg_starts_with_word(s, pos, "pub"):
        return pos
    pos = _pg_skip_ws(s, pos + 3)
    if pos < len(s) and s[pos] == "(":
        pos = _pg_find_matching_delim_end(s, pos + 1, "(", ")")
    return pos


def _pg_read_ident(s, pos):
    if pos >= len(s) or not _pg_is_ident_start_ch(s[pos]):
        return None
    end = pos + 1
    n = len(s)
    while end < n and _pg_is_ident_ch(s[end]):
        end += 1
    return s[pos:end], end


def _pg_find_cfg_test_attr_end(s, hash_idx):
    n = len(s)
    j = hash_idx + 2
    bracket_depth = 1
    while j < n and bracket_depth > 0:
        ch = s[j]
        if ch == "[":
            bracket_depth += 1
        elif ch == "]":
            bracket_depth -= 1
            if bracket_depth == 0:
                break
        j += 1
    if bracket_depth != 0:
        return None
    inner = s[hash_idx + 2:j]
    compact = "".join(c for c in inner if c not in _PG_WS)
    return j if compact == "cfg(test)" else None


def _pg_skip_outer_attrs_and_ws(s, pos):
    n = len(s)
    while True:
        pos = _pg_skip_ws(s, pos)
        if pos + 1 < n and s[pos] == "#" and s[pos + 1] == "[":
            pos = _pg_find_matching_delim_end(s, pos + 2, "[", "]")
            continue
        return pos


def _pg_classify_attributed_item(s, pos):
    pos = _pg_skip_visibility(s, pos)
    pos = _pg_skip_ws(s, pos)
    while True:
        if _pg_starts_with_word(s, pos, "async"):
            pos = _pg_skip_ws(s, pos + 5)
        elif _pg_starts_with_word(s, pos, "unsafe"):
            pos = _pg_skip_ws(s, pos + 6)
        elif _pg_starts_with_word(s, pos, "default"):
            pos = _pg_skip_ws(s, pos + 7)
        else:
            break
    if _pg_starts_with_word(s, pos, "const"):
        after_const = _pg_skip_ws(s, pos + 5)
        if (
            _pg_starts_with_word(s, after_const, "fn")
            or _pg_starts_with_word(s, after_const, "unsafe")
            or _pg_starts_with_word(s, after_const, "extern")
        ):
            return "block_or_semi"
        return "semi"
    ident = _pg_read_ident(s, pos)
    if ident is None:
        return "field_variant_or_arm"
    kw = ident[0]
    if kw in ("static", "type", "use", "let"):
        return "semi"
    if kw in ("fn", "mod", "struct", "enum", "trait", "impl", "macro_rules", "extern"):
        return "block_or_semi"
    return "field_variant_or_arm"


def _pg_find_attributed_item_end_depth_aware(s, start):
    n = len(s)
    pos = _pg_skip_outer_attrs_and_ws(s, start)
    mode = _pg_classify_attributed_item(s, pos)

    paren = 0
    bracket = 0
    brace = 0
    angle = 0
    seen_top_colon = False
    seen_fat_arrow = False

    while pos < n:
        ch = s[pos]
        if paren == 0 and bracket == 0 and brace == 0:
            if not seen_fat_arrow and ch == "=" and pos + 1 < n and s[pos + 1] == ">":
                seen_fat_arrow = True
                angle = 0
                pos += 2
                continue
            if ch == ":" and (pos + 1 >= n or s[pos + 1] != ":") and (pos == 0 or s[pos - 1] != ":"):
                seen_top_colon = True
            if ch == "}":
                return pos
            if ch == ";":
                return pos + 1
            if ch == "," and mode == "field_variant_or_arm" and angle == 0:
                return pos + 1
            if ch == "{":
                brace = 1
                pos += 1
                while pos < n and brace > 0:
                    c2 = s[pos]
                    if c2 == "{":
                        brace += 1
                    elif c2 == "}":
                        brace -= 1
                    pos += 1
                if mode == "semi":
                    continue
                if mode == "field_variant_or_arm":
                    after_ws = _pg_skip_ws(s, pos)
                    if not seen_fat_arrow and (
                        s[after_ws:after_ws + 2] == "=>"
                        or _pg_starts_with_word(s, after_ws, "if")
                        or (after_ws < n and s[after_ws] == "|")
                    ):
                        continue
                    if after_ws < n and s[after_ws] == ",":
                        return after_ws + 1
                return pos
            if ch == "<" and mode == "field_variant_or_arm" and seen_top_colon and not seen_fat_arrow:
                angle += 1
            elif ch == ">" and mode == "field_variant_or_arm" and seen_top_colon and not seen_fat_arrow:
                is_arrow = pos > 0 and s[pos - 1] in ("-", "=")
                if not is_arrow and angle > 0:
                    angle -= 1
            elif ch == "(":
                paren += 1
            elif ch == ")":
                if paren > 0:
                    paren -= 1
            elif ch == "[":
                bracket += 1
            elif ch == "]":
                if bracket > 0:
                    bracket -= 1
        else:
            if ch == "(":
                paren += 1
            elif ch == ")":
                if paren > 0:
                    paren -= 1
            elif ch == "[":
                bracket += 1
            elif ch == "]":
                if bracket > 0:
                    bracket -= 1
            elif ch == "{":
                brace += 1
            elif ch == "}":
                if brace > 0:
                    brace -= 1
        pos += 1
    return n


def strip_cfg_test_items_depth_aware(stripped_src):
    """Exact mirror of `process_global_ratchet.rs::strip_cfg_test_items_depth_aware`."""
    if "cfg" not in stripped_src:
        return stripped_src
    chars = list(stripped_src)
    i = 0
    while True:
        idx = stripped_src.find("#[", i)
        if idx < 0:
            break
        attr_end = _pg_find_cfg_test_attr_end(stripped_src, idx)
        if attr_end is not None:
            item_end = _pg_find_attributed_item_end_depth_aware(stripped_src, attr_end + 1)
            for k in range(idx, item_end):
                if chars[k] != "\n":
                    chars[k] = " "
            i = item_end
            continue
        i = idx + 2
    return "".join(chars)


def _pg_extract_path_attr_value(raw_attr):
    compact = raw_attr.strip(" \t\n\x0c\r")
    if not compact.startswith("path"):
        return None
    after_key = compact[4:].lstrip(" \t\n\x0c\r")
    if not after_key.startswith("="):
        return None
    rhs = after_key[1:].strip(" \t\n\x0c\r")
    if rhs.startswith('r"') and rhs.endswith('"') and len(rhs) >= 3:
        return rhs[2:-1]
    if rhs.startswith('"') and rhs.endswith('"') and len(rhs) >= 2:
        return rhs[1:-1]
    return None


def _pg_collect_contiguous_outer_attrs(clean_src, raw_src, pos):
    has_cfg_test = False
    path_override = None
    n = len(clean_src)
    raw_n = len(raw_src)
    while True:
        pos = _pg_skip_ws(clean_src, pos)
        if pos + 1 < n and clean_src[pos] == "#" and clean_src[pos + 1] == "[":
            attr_start = pos
            if _pg_find_cfg_test_attr_end(clean_src, attr_start) is not None:
                has_cfg_test = True
            attr_end = _pg_find_matching_delim_end(clean_src, attr_start + 2, "[", "]")
            slice_start = min(attr_start + 2, raw_n)
            slice_end = max(slice_start, min(max(0, attr_end - 1), raw_n))
            p = _pg_extract_path_attr_value(raw_src[slice_start:slice_end])
            if p is not None:
                path_override = p
            pos = attr_end
            continue
        break
    return has_cfg_test, path_override, pos


def _pg_extract_cfg_test_mod_specs(raw_src, no_lit):
    """Extract `[mod_name, path_override_or_None]` entries for external `#[cfg(test)] mod <name>;` items."""
    if "cfg" not in raw_src or "test" not in raw_src or "mod" not in raw_src:
        return []
    specs = []
    n = len(no_lit)
    i = 0
    while True:
        idx = no_lit.find("#[", i)
        if idx < 0:
            break
        has_cfg_test, path_override, after_attrs = _pg_collect_contiguous_outer_attrs(no_lit, raw_src, idx)
        if has_cfg_test:
            pos = _pg_skip_visibility(no_lit, after_attrs)
            pos = _pg_skip_ws(no_lit, pos)
            if _pg_starts_with_word(no_lit, pos, "mod"):
                pos = _pg_skip_ws(no_lit, pos + 3)
                ident = _pg_read_ident(no_lit, pos)
                if ident is not None:
                    mod_name, after_name = ident
                    semi = _pg_skip_ws(no_lit, after_name)
                    if semi < n and no_lit[semi] == ";":
                        specs.append([mod_name, path_override])
                        i = semi + 1
                        continue
        i = max(after_attrs, idx + 2)
    return specs


def _pg_resolve_cfg_test_mod_targets(rel_files_set, file_mod_specs):
    """Resolve cached `(parent_rel_unix, mod_name, path_override)` items against a crate's `.rs` rel paths."""
    out = set()
    for parent_rel, specs in file_mod_specs:
        if not specs:
            continue
        file_dir = posixpath.dirname(parent_rel)
        fname = posixpath.basename(parent_rel)
        if fname in ("mod.rs", "lib.rs", "main.rs"):
            parent_dir = file_dir
        else:
            stem = os.path.splitext(fname)[0]
            parent_dir = posixpath.join(file_dir, stem) if file_dir else stem
        for mod_name, path_override in specs:
            if path_override is not None:
                ov = str(path_override).replace("\\", "/")
                if ov.startswith("/"):
                    continue
                joined = posixpath.join(file_dir, ov) if file_dir else ov
                norm = posixpath.normpath(joined)
                if not norm.startswith("..") and norm in rel_files_set:
                    out.add(norm)
                continue
            c1 = posixpath.normpath(posixpath.join(parent_dir, mod_name + ".rs") if parent_dir else (mod_name + ".rs"))
            c2 = posixpath.normpath(
                posixpath.join(parent_dir, mod_name, "mod.rs") if parent_dir else posixpath.join(mod_name, "mod.rs")
            )
            for cand in (c1, c2):
                if not cand.startswith("..") and cand in rel_files_set:
                    out.add(cand)
                    break
    return out


def _pg_is_static_decl_keyword(s, idx):
    if not _pg_starts_with_word(s, idx, "static"):
        return False
    if idx > 0 and s[idx - 1] in ("'", "#"):
        return False
    return True


def _pg_rewind_macro_path_prefix(chars, start):
    while True:
        p = start
        while p > 0 and chars[p - 1] in _PG_WS:
            p -= 1
        if p >= 2 and chars[p - 2] == ":" and chars[p - 1] == ":":
            p -= 2
            while p > 0 and chars[p - 1] in _PG_WS:
                p -= 1
            ident_end = p
            while p > 0 and _pg_is_ident_ch(chars[p - 1]):
                p -= 1
            if p < ident_end:
                start = p
                continue
        break
    return start


def _pg_find_static_semicolon(s, start):
    pos = start
    n = len(s)
    angle = paren = brace = bracket = 0
    in_initializer = False
    while pos < n:
        ch = s[pos]
        if ch == ";" and angle == 0 and paren == 0 and brace == 0 and bracket == 0:
            return pos
        if ch == "(":
            paren += 1
        elif ch == ")":
            if paren > 0:
                paren -= 1
        elif ch == "{":
            brace += 1
        elif ch == "}":
            if brace > 0:
                brace -= 1
        elif ch == "[":
            bracket += 1
        elif ch == "]":
            if bracket > 0:
                bracket -= 1
        elif ch == "=" and not in_initializer and angle == 0 and paren == 0 and brace == 0 and bracket == 0:
            in_initializer = True
        elif ch == "<" and not in_initializer and paren == 0 and bracket == 0 and brace == 0:
            angle += 1
        elif ch == ">" and not in_initializer and paren == 0 and bracket == 0 and brace == 0:
            if not (pos > 0 and s[pos - 1] == "-"):
                if angle > 0:
                    angle -= 1
        pos += 1
    return n


def _pg_find_top_level_assign_eq(s):
    n = len(s)
    angle = paren = brace = bracket = 0
    for pos, ch in enumerate(s):
        if (
            ch == "="
            and angle == 0
            and paren == 0
            and brace == 0
            and bracket == 0
            and (pos + 1 >= n or s[pos + 1] != ">")
        ):
            return pos
        if ch == "(":
            paren += 1
        elif ch == ")":
            if paren > 0:
                paren -= 1
        elif ch == "{":
            brace += 1
        elif ch == "}":
            if brace > 0:
                brace -= 1
        elif ch == "[":
            bracket += 1
        elif ch == "]":
            if bracket > 0:
                bracket -= 1
        elif ch == "<" and paren == 0 and bracket == 0 and brace == 0:
            angle += 1
        elif ch == ">" and paren == 0 and bracket == 0 and brace == 0:
            if not (pos > 0 and s[pos - 1] in ("-", "=")):
                if angle > 0:
                    angle -= 1
    return None


def _pg_outer_delim_wraps(s, open_ch, close_ch):
    if len(s) < 2 or s[0] != open_ch or s[-1] != close_ch:
        return False
    paren = bracket = brace = 0
    last = len(s) - 1
    for idx, ch in enumerate(s):
        if ch == "(":
            paren += 1
        elif ch == ")":
            if paren > 0:
                paren -= 1
        elif ch == "[":
            bracket += 1
        elif ch == "]":
            if bracket > 0:
                bracket -= 1
        elif ch == "{":
            brace += 1
        elif ch == "}":
            if brace > 0:
                brace -= 1
        if paren == 0 and bracket == 0 and brace == 0:
            return idx == last
    return False


def _pg_find_top_level_char(s, target):
    paren = bracket = brace = angle = 0
    for idx, ch in enumerate(s):
        if ch == target and paren == 0 and bracket == 0 and brace == 0 and angle == 0:
            return idx
        if ch == "(":
            paren += 1
        elif ch == ")":
            if paren > 0:
                paren -= 1
        elif ch == "[":
            bracket += 1
        elif ch == "]":
            if bracket > 0:
                bracket -= 1
        elif ch == "{":
            brace += 1
        elif ch == "}":
            if brace > 0:
                brace -= 1
        elif ch == "<" and paren == 0 and bracket == 0 and brace == 0:
            angle += 1
        elif ch == ">" and paren == 0 and bracket == 0 and brace == 0:
            if not (idx > 0 and s[idx - 1] in ("-", "=")):
                if angle > 0:
                    angle -= 1
    return None


def _pg_split_top_level(s, delim):
    parts = []
    start = 0
    while True:
        rel = _pg_find_top_level_char(s[start:], delim)
        if rel is None:
            parts.append(s[start:])
            break
        parts.append(s[start:start + rel])
        start += rel + 1
    return parts


def _pg_is_provably_immutable_type_expr(raw):
    s = raw.strip(" \t\n\x0c\r")
    if not s:
        return False
    if _pg_outer_delim_wraps(s, "(", ")"):
        inner = s[1:-1].strip(" \t\n\x0c\r")
        if not inner:
            return True
        parts = [p for p in _pg_split_top_level(inner, ",") if p.strip(" \t\n\x0c\r")]
        return all(_pg_is_provably_immutable_type_expr(p) for p in parts)
    if s.startswith("&"):
        rest = s[1:].strip(" \t\n\x0c\r")
        if rest.startswith("'"):
            after_tick = rest[1:]
            idx = 0
            while idx < len(after_tick) and _pg_is_ident_ch(after_tick[idx]):
                idx += 1
            if idx == 0:
                return False
            rest = after_tick[idx:].strip(" \t\n\x0c\r")
        if _pg_starts_with_word(rest, 0, "mut"):
            return False
        if rest == "str":
            return True
        if _pg_outer_delim_wraps(rest, "[", "]"):
            inner = rest[1:-1]
            semi = _pg_find_top_level_char(inner, ";")
            return _pg_is_provably_immutable_type_expr(inner[:semi] if semi is not None else inner)
        return _pg_is_provably_immutable_type_expr(rest)
    if _pg_outer_delim_wraps(s, "[", "]"):
        inner = s[1:-1]
        semi = _pg_find_top_level_char(inner, ";")
        if semi is None:
            return False
        return _pg_is_provably_immutable_type_expr(inner[:semi])
    return s in PROCESS_GLOBAL_SCALAR_PRIMITIVES


def _pg_is_provably_immutable_static(crate_name, rel_file, symbol, type_slice):
    if _pg_is_provably_immutable_type_expr(type_slice):
        return True
    compact = "".join(c for c in type_slice if c not in _PG_WS)
    return (crate_name, rel_file, symbol, compact) in PROCESS_GLOBAL_IMMUTABLE_STATIC_TABLES


def scan_process_globals_in_rust_source(crate_name, rel_file, raw_src, no_lit=None):
    """Exact mirror of `process_global_ratchet.rs::scan_rust_source`.

    Returns sorted `[(line, kind, symbol), ...]` for production declarations.
    """
    if "static" not in raw_src and "thread_local" not in raw_src and "task_local" not in raw_src:
        return []
    if no_lit is None:
        no_lit = strip_rust_comments_and_literals(raw_src)
    prod_only = strip_cfg_test_items_depth_aware(no_lit)

    def _line_of(pos):
        return prod_only.count("\n", 0, pos) + 1

    chars = list(prod_only) if ("thread_local" in prod_only or "task_local" in prod_only) else None
    n = len(prod_only)
    findings = []

    # Pass 1: thread_local! / task_local! blocks
    has_tl = "thread_local" in prod_only
    has_tk = "task_local" in prod_only
    if has_tl or has_tk:
        i = 0
        while i < n:
            p_tl = prod_only.find("thread_local", i) if has_tl else -1
            p_tk = prod_only.find("task_local", i) if has_tk else -1
            if p_tl < 0 and p_tk < 0:
                break
            if p_tl >= 0 and (p_tk < 0 or p_tl < p_tk):
                i, kw_len, kind = p_tl, 12, "thread_local"
            else:
                i, kw_len, kind = p_tk, 10, "task_local"
            if not _pg_starts_with_word(prod_only, i, "thread_local" if kind == "thread_local" else "task_local"):
                i += kw_len
                continue
            after_kw = _pg_skip_ws(prod_only, i + kw_len)
            if after_kw >= n or prod_only[after_kw] != "!":
                i += kw_len
                continue
            open_pos = _pg_skip_ws(prod_only, after_kw + 1)
            if open_pos >= n:
                break
            open_ch = prod_only[open_pos]
            close_ch = {"{": "}", "(": ")", "[": "]"}.get(open_ch)
            if close_ch is None:
                i = after_kw + 1
                continue
            body_start = open_pos + 1
            end_pos = _pg_find_matching_delim_end(prod_only, body_start, open_ch, close_ch)
            body_end = max(body_start, end_pos - 1)

            pos = body_start
            brace_depth = 0
            while pos < body_end:
                ch = prod_only[pos]
                if ch == "{":
                    brace_depth += 1
                    pos += 1
                    continue
                if ch == "}":
                    if brace_depth > 0:
                        brace_depth -= 1
                    pos += 1
                    continue
                if brace_depth == 0 and _pg_is_static_decl_keyword(prod_only, pos) and pos + 6 < body_end:
                    cursor = _pg_skip_ws(prod_only, pos + 6)
                    if _pg_starts_with_word(prod_only, cursor, "mut"):
                        cursor = _pg_skip_ws(prod_only, cursor + 3)
                    ident = _pg_read_ident(prod_only, cursor)
                    if ident is not None:
                        sym, after_sym = ident
                        colon_pos = _pg_skip_ws(prod_only, after_sym)
                        if colon_pos < body_end and prod_only[colon_pos] == ":":
                            findings.append((_line_of(pos), kind, sym))
                            pos = colon_pos + 1
                            continue
                pos += 1

            mask_start = _pg_rewind_macro_path_prefix(chars, i)
            for k in range(mask_start, end_pos):
                if chars[k] != "\n":
                    chars[k] = " "
            i = end_pos

    # Pass 2: remaining static / static mut declarations
    work = "".join(chars) if (has_tl or has_tk) else prod_only
    i = 0
    while True:
        idx = work.find("static", i)
        if idx < 0:
            break
        if not _pg_is_static_decl_keyword(work, idx):
            i = idx + 6
            continue
        cursor = _pg_skip_ws(work, idx + 6)
        is_mut = False
        if _pg_starts_with_word(work, cursor, "mut"):
            cursor = _pg_skip_ws(work, cursor + 3)
            is_mut = True
        ident = _pg_read_ident(work, cursor)
        if ident is None:
            i = idx + 6
            continue
        sym, after_sym = ident
        colon_pos = _pg_skip_ws(work, after_sym)
        if colon_pos >= n or work[colon_pos] != ":":
            i = after_sym
            continue
        semi_pos = _pg_find_static_semicolon(work, colon_pos + 1)
        type_and_init = work[colon_pos + 1:semi_pos]
        eq_rel = _pg_find_top_level_assign_eq(type_and_init)
        type_slice = type_and_init if eq_rel is None else type_and_init[:eq_rel]
        if is_mut:
            findings.append((_line_of(idx), "static_mut", sym))
        elif not _pg_is_provably_immutable_static(crate_name, rel_file, sym, type_slice):
            findings.append((_line_of(idx), "static_sync", sym))
        i = semi_pos + 1

    findings.sort(key=lambda t: (t[0], _PG_KIND_ORDER.get(t[1], 99), t[2]))
    return findings


def _scan_process_global_file(full_path, crate_name, rel_unix, pg_cache, stat_pg=None):
    sig = _file_sig(full_path)
    cache_id = "%s/%s" % (crate_name, rel_unix)
    if stat_pg is not None:
        st_rec = stat_pg.get(cache_id)
        if (
            isinstance(st_rec, dict)
            and st_rec.get("sig") == sig
            and isinstance(st_rec.get("findings"), list)
            and isinstance(st_rec.get("cfg_mods"), list)
        ):
            return st_rec, False, False
    raw_b = _read_bytes(full_path)
    key = "%s:%s" % (cache_id, hashlib.sha1(raw_b).hexdigest())
    rec = pg_cache.get(key)
    if (
        isinstance(rec, dict)
        and isinstance(rec.get("findings"), list)
        and isinstance(rec.get("cfg_mods"), list)
    ):
        stat_dirty = False
        if stat_pg is not None:
            stat_pg[cache_id] = dict(rec, sig=sig)
            stat_dirty = True
        return rec, False, stat_dirty
    raw = raw_b.decode("utf-8", errors="replace")
    need_cfg = ("cfg" in raw and "test" in raw and "mod" in raw)
    need_pg = (not is_test_only_rel_path(rel_unix)) and (
        "static" in raw or "thread_local" in raw or "task_local" in raw
    )
    no_lit = strip_rust_comments_and_literals(raw) if (need_cfg or need_pg) else None
    cfg_mods = _pg_extract_cfg_test_mod_specs(raw, no_lit) if need_cfg else []
    findings = (
        [[ln, kind, sym] for (ln, kind, sym) in scan_process_globals_in_rust_source(crate_name, rel_unix, raw, no_lit=no_lit)]
        if need_pg
        else []
    )
    rec = {"sig": sig, "findings": findings, "cfg_mods": cfg_mods}
    pg_cache[key] = rec
    stat_dirty = False
    if stat_pg is not None:
        stat_pg[cache_id] = rec
        stat_dirty = True
    return rec, True, stat_dirty


def scan_workspace_process_globals(root, excluded_crates=frozenset({"eve-testkit"}), pg_cache=None, stat_pg=None):
    """Exact mirror of `process_global_ratchet.rs::scan_workspace_process_globals`."""
    crates_dir = os.path.join(root, "crates")
    excluded = set(excluded_crates or ())
    cache = {} if pg_cache is None else pg_cache
    dirty = False
    stat_dirty = False

    crate_dirs = []
    if os.path.isdir(crates_dir):
        for name in sorted(os.listdir(crates_dir)):
            if name in excluded or name == rl.EXTRACTED_SERVER_IT_PACKAGE:
                continue
            src_dir = os.path.join(crates_dir, name, "src")
            if os.path.isdir(src_dir):
                crate_dirs.append((name, src_dir))

    scanned_crates = []
    scanned_files = 0
    findings = []
    per_decl_counts = {}
    per_crate_counts = {}

    for crate_name, src_dir in crate_dirs:
        scanned_crates.append(crate_name)
        rs_files = []
        for p in sorted(glob.glob(os.path.join(src_dir, "**", "*.rs"), recursive=True)):
            rel_unix = os.path.relpath(p, src_dir).replace("\\", "/")
            rs_files.append((rel_unix, p))
        rs_files.sort(key=lambda item: item[0])
        rel_set = {rel_unix for rel_unix, _ in rs_files}

        recs_by_rel = {}
        file_mod_specs = []
        for rel_unix, p in rs_files:
            rec, chg, st_chg = _scan_process_global_file(p, crate_name, rel_unix, cache, stat_pg=stat_pg)
            dirty = dirty or chg
            stat_dirty = stat_dirty or st_chg
            recs_by_rel[rel_unix] = rec
            if rec["cfg_mods"]:
                file_mod_specs.append((rel_unix, rec["cfg_mods"]))

        cfg_test_external_files = _pg_resolve_cfg_test_mod_targets(rel_set, file_mod_specs)

        for rel_unix, _ in rs_files:
            if is_test_only_rel_path(rel_unix) or rel_unix in cfg_test_external_files:
                continue
            scanned_files += 1
            for ln, kind, sym in recs_by_rel[rel_unix]["findings"]:
                findings.append((crate_name, rel_unix, int(ln), str(kind), str(sym)))
                dkey = (crate_name, rel_unix, str(sym), str(kind))
                per_decl_counts[dkey] = per_decl_counts.get(dkey, 0) + 1
                per_crate_counts[crate_name] = per_crate_counts.get(crate_name, 0) + 1

    findings.sort(key=lambda f: (f[0], f[1], f[2], _PG_KIND_ORDER.get(f[3], 99), f[4]))
    report = {
        "scanned_crates": scanned_crates,
        "scanned_files": scanned_files,
        "findings": findings,
        "per_declaration_counts": per_decl_counts,
        "per_crate_counts": per_crate_counts,
    }
    return report, dirty, stat_dirty


def validate_process_global_ratchet_doc(doc, rel_path=PROCESS_GLOBAL_REL):
    """Exact mirror of `process_global_ratchet.rs::ProcessGlobalRatchet::validate`."""
    violations = []
    if not isinstance(doc, dict):
        return [("RATCHET_PROCESS_GLOBAL", "%s root must be a JSON object" % rel_path, rel_path, 1)]
    ver = doc.get("version")
    if not isinstance(ver, int) or isinstance(ver, bool) or ver != 1:
        violations.append((
            "RATCHET_PROCESS_GLOBAL",
            "process_global_ratchet.json unsupported version %r (expected 1)" % (ver,),
            rel_path,
            1,
        ))
        return violations
    excluded = doc.get("excluded_crates")
    if not isinstance(excluded, list) or not all(isinstance(c, str) for c in excluded) or "eve-testkit" not in excluded:
        violations.append((
            "RATCHET_PROCESS_GLOBAL",
            "process_global_ratchet.json must include `eve-testkit` in `excluded_crates`",
            rel_path,
            1,
        ))
        return violations
    groups = doc.get("groups")
    if not isinstance(groups, dict):
        violations.append((
            "RATCHET_PROCESS_GLOBAL",
            "process_global_ratchet.json missing `groups` map",
            rel_path,
            1,
        ))
        return violations
    for group in PROCESS_GLOBAL_GROUPS:
        pol = groups.get(group)
        if not isinstance(pol, dict):
            violations.append((
                "RATCHET_PROCESS_GLOBAL",
                "process_global_ratchet.json missing group policy `%s`" % group,
                rel_path,
                1,
            ))
            continue
        if not isinstance(pol.get("zero_required"), bool):
            violations.append((
                "RATCHET_PROCESS_GLOBAL",
                "group `%s` must declare boolean zero_required" % group,
                rel_path,
                1,
            ))
        mc = pol.get("max_count")
        if not isinstance(mc, int) or isinstance(mc, bool) or mc < 0:
            violations.append((
                "RATCHET_PROCESS_GLOBAL",
                "group `%s` must declare non-negative integer max_count" % group,
                rel_path,
                1,
            ))
    if violations:
        return violations

    decls = doc.get("declarations")
    if not isinstance(decls, list):
        return [("RATCHET_PROCESS_GLOBAL", "process_global_ratchet.json missing `declarations` list", rel_path, 1)]

    prev_key = None
    group_entry_sums = {g: 0 for g in PROCESS_GLOBAL_GROUPS}

    for entry in decls:
        if not isinstance(entry, dict):
            violations.append(("RATCHET_PROCESS_GLOBAL", "declaration entry in %s must be an object" % rel_path, rel_path, 1))
            continue
        crate_name = entry.get("crate_name")
        rel_file = entry.get("rel_file")
        symbol = entry.get("symbol")
        kind = entry.get("kind")
        group = entry.get("group")
        max_count = entry.get("max_count")
        if not all(isinstance(x, str) and x for x in (crate_name, rel_file, symbol)):
            violations.append((
                "RATCHET_PROCESS_GLOBAL",
                "declaration entry in %s must have non-empty crate_name/rel_file/symbol" % rel_path,
                rel_path,
                1,
            ))
            continue
        if kind not in PROCESS_GLOBAL_KINDS:
            violations.append((
                "RATCHET_PROCESS_GLOBAL",
                "process_global_ratchet entry crates/%s/src/%s `%s` has unknown kind `%r`"
                % (crate_name, rel_file, symbol, kind),
                rel_path,
                1,
            ))
            continue
        if group not in groups:
            violations.append((
                "RATCHET_PROCESS_GLOBAL",
                "missing policy for group `%r`" % (group,),
                rel_path,
                1,
            ))
            continue
        if not isinstance(max_count, int) or isinstance(max_count, bool) or max_count <= 0:
            violations.append((
                "RATCHET_PROCESS_GLOBAL",
                "process_global_ratchet entry crates/%s/src/%s `%s` has invalid max_count=%r (remove solved entries instead)"
                % (crate_name, rel_file, symbol, max_count),
                rel_path,
                1,
            ))
            continue
        key = (crate_name, rel_file, symbol)
        if prev_key is not None:
            if key == prev_key:
                violations.append((
                    "RATCHET_PROCESS_GLOBAL",
                    "duplicate entry in process_global_ratchet.json for crates/%s/src/%s `%s`"
                    % (crate_name, rel_file, symbol),
                    rel_path,
                    1,
                ))
                continue
            if key < prev_key:
                violations.append((
                    "RATCHET_PROCESS_GLOBAL",
                    "process_global_ratchet.json declarations are not canonically sorted around crates/%s/src/%s `%s`"
                    % (crate_name, rel_file, symbol),
                    rel_path,
                    1,
                ))
        prev_key = key

        policy = groups[group]
        if policy.get("zero_required"):
            violations.append((
                "RATCHET_PROCESS_GLOBAL",
                "group `%s` has zero_required=true but still lists crates/%s/src/%s `%s` (max_count=%d)"
                % (group, crate_name, rel_file, symbol, max_count),
                rel_path,
                1,
            ))
        rationale = entry.get("rationale")
        rat_req = bool(policy.get("rationale_required", False))
        if rationale is not None:
            if not isinstance(rationale, str) or not rationale.strip() or "\n" in rationale or "\r" in rationale:
                violations.append((
                    "RATCHET_PROCESS_GLOBAL",
                    "process_global_ratchet entry crates/%s/src/%s `%s` rationale must be a non-empty single line"
                    % (crate_name, rel_file, symbol),
                    rel_path,
                    1,
                ))
        elif rat_req:
            violations.append((
                "RATCHET_PROCESS_GLOBAL",
                "Group `%s` allowlist entry crates/%s/src/%s `%s` is missing required 1-line rationale"
                % (group, crate_name, rel_file, symbol),
                rel_path,
                1,
            ))
        group_entry_sums[group] = group_entry_sums.get(group, 0) + max_count

    for group in PROCESS_GLOBAL_GROUPS:
        policy = groups[group]
        total = group_entry_sums.get(group, 0)
        if policy.get("zero_required") and policy.get("max_count", 0) != 0:
            violations.append((
                "RATCHET_PROCESS_GLOBAL",
                "group `%s` has zero_required=true so max_count must be 0, found %d"
                % (group, policy.get("max_count", 0)),
                rel_path,
                1,
            ))
        if total > policy.get("max_count", 0):
            violations.append((
                "RATCHET_PROCESS_GLOBAL",
                "group `%s` baseline entries sum to %d, exceeding group max_count=%d"
                % (group, total, policy.get("max_count", 0)),
                rel_path,
                1,
            ))
    return violations


def _check_process_global_ratchet_cached(root, rel_path=PROCESS_GLOBAL_REL, pg_cache=None, stat_pg=None):
    """Validate `crates/eve-testkit/ratchets/process_global_ratchet.json` (#1583) with 1:1 Rust parity."""
    full_path = os.path.join(root, rel_path)
    if not os.path.isfile(full_path):
        return [], False, False
    try:
        doc = _read_json(full_path)
    except (OSError, ValueError) as e:
        return [("RATCHET_PROCESS_GLOBAL", "Failed to parse %s: %s" % (rel_path, e), rel_path, 1)], False, False
    val_viols = validate_process_global_ratchet_doc(doc, rel_path=rel_path)
    if val_viols:
        return val_viols, False, False

    report, dirty, stat_dirty = scan_workspace_process_globals(
        root,
        excluded_crates=set(doc.get("excluded_crates") or ("eve-testkit",)),
        pg_cache=pg_cache,
        stat_pg=stat_pg,
    )
    index = {
        (e["crate_name"], e["rel_file"], e["symbol"]): e
        for e in doc["declarations"]
    }
    violations = []
    unlisted_or_mismatch = set()

    for crate_name, rel_file, line, kind, symbol in report["findings"]:
        key = (crate_name, rel_file, symbol)
        baseline = index.get(key)
        repo_src = "crates/%s/src/%s" % (crate_name, rel_file)
        if baseline is None:
            unlisted_or_mismatch.add(key)
            violations.append((
                "RATCHET_PROCESS_GLOBAL",
                "Unlisted process-global declaration detected at %s:%d (`%s %s`). Give it an explicit owner "
                "(ServerContext/WorldRepository/SystemActor/SdeRegistry per #1583) or classify it if genuinely process-wide."
                % (repo_src, line, kind, symbol),
                repo_src,
                line,
            ))
            continue
        if baseline["kind"] != kind:
            unlisted_or_mismatch.add(key)
            violations.append((
                "RATCHET_PROCESS_GLOBAL",
                "Process-global declaration kind changed at %s:%d `%s`: baseline expects `%s`, found `%s`."
                % (repo_src, line, symbol, baseline["kind"], kind),
                repo_src,
                line,
            ))

    per_group_counts = {g: 0 for g in PROCESS_GLOBAL_GROUPS}
    for (crate_name, rel_file, symbol, _kind), actual_count in sorted(report["per_declaration_counts"].items()):
        key = (crate_name, rel_file, symbol)
        if key in unlisted_or_mismatch:
            continue
        baseline = index.get(key)
        if baseline is None:
            continue
        if actual_count > baseline["max_count"]:
            repo_src = "crates/%s/src/%s" % (crate_name, rel_file)
            violations.append((
                "RATCHET_PROCESS_GLOBAL",
                "Process-global declaration count regressed at %s `%s` (group %s): found %d, allowed max_count=%d."
                % (repo_src, symbol, baseline["group"], actual_count, baseline["max_count"]),
                repo_src,
                1,
            ))
        per_group_counts[baseline["group"]] = per_group_counts.get(baseline["group"], 0) + actual_count

    groups = doc["groups"]
    for group in PROCESS_GLOBAL_GROUPS:
        policy = groups[group]
        actual = per_group_counts.get(group, 0)
        if policy.get("zero_required") and actual > 0:
            violations.append((
                "RATCHET_PROCESS_GLOBAL",
                "Process-global group `%s` has zero_required=true (#1583) but %d declaration(s) remain."
                % (group, actual),
                rel_path,
                1,
            ))
        if actual > policy.get("max_count", 0):
            violations.append((
                "RATCHET_PROCESS_GLOBAL",
                "Process-global group `%s` count regressed: found %d, max_count=%d."
                % (group, actual, policy.get("max_count", 0)),
                rel_path,
                1,
            ))
    return violations, dirty, stat_dirty


def check_process_global_ratchet(root, rel_path=PROCESS_GLOBAL_REL):
    """Validate `crates/eve-testkit/ratchets/process_global_ratchet.json` (#1583) when present."""
    viols, _, _ = _check_process_global_ratchet_cached(root, rel_path=rel_path)
    return viols


def scan_untyped_user_error_per_file(root, canonical_keys=False):
    """Exact per-file mirror of `client_contract.rs::scan_untyped_user_error_in_workspace`."""
    server_roots = rl.discover_server_source_roots(root)
    if not server_roots:
        return {}
    out = {}
    for sr in server_roots:
        crate_name = sr["crate_name"]
        src_dir = sr["src_dir"]
        for p in sorted(glob.glob(os.path.join(src_dir, "**", "*.rs"), recursive=True)):
            if "test" in os.path.basename(p):
                continue
            c = _read_text(p).count("BridgeRpcError::user_error(")
            if c > 0:
                rel_in_src = os.path.relpath(p, src_dir).replace("\\", "/")
                emit_key = rl.ratchet_key_for_src_rel(crate_name, rel_in_src, canonical=canonical_keys)
                out[emit_key] = c
    return dict(sorted(out.items()))


def check_untyped_user_error_ratchet(root, rel_path=UNTYPED_USER_ERROR_REL, observed_per_file=None):
    """Validate v2 per-file `untyped_user_error_ratchet.json` (#929 / #1538) when present."""
    full_path = os.path.join(root, rel_path)
    if not os.path.isfile(full_path):
        return []
    try:
        doc = _read_json(full_path)
    except (OSError, ValueError) as e:
        return [("RATCHET_UNTYPED_USER_ERROR", "Failed to parse %s: %s" % (rel_path, e), rel_path, 1)]
    if not isinstance(doc, dict) or not isinstance(doc.get("files"), dict):
        return [("RATCHET_UNTYPED_USER_ERROR", "%s missing `files` per-file baseline map" % rel_path, rel_path, 1)]
    obs = scan_untyped_user_error_per_file(root) if observed_per_file is None else observed_per_file
    return _validate_per_file_map(
        "RATCHET_UNTYPED_USER_ERROR",
        "untyped_user_error",
        rel_path,
        doc["files"],
        obs,
        zero_required=False,
        legacy_eve_server_prefix=rl.LEGACY_EVE_SERVER_SRC_PREFIX,
    )


def _it_dispatch_entry_allowed(entry, repo_rel, allowed_set):
    """Exact 1:1 mirror of `client_compat_ratchet.rs::assert_it_dispatch_allowlist_subset` predicate."""
    if entry in allowed_set:
        return True
    if repo_rel and repo_rel in allowed_set:
        return True
    if not str(entry).startswith("crates/"):
        for cand in (
            "crates/eve-server/tests/it/" + entry,
            "crates/eve-server-it/tests/it/" + entry,
            "crates/eve-server-it/src/" + entry,
        ):
            if cand in allowed_set:
                return True
    return False


def _scan_direct_layer_extra_crate_files(crate_dir, crate_rel, skip_prefixes, all_files_are_tests, out_map):
    if not os.path.isdir(crate_dir):
        return
    for p in sorted(glob.glob(os.path.join(crate_dir, "**", "*.rs"), recursive=True)):
        rel_in_crate = os.path.relpath(p, crate_dir).replace("\\", "/")
        if skip_prefixes and rel_in_crate.startswith(skip_prefixes):
            continue
        raw = _read_text(p)
        if "normalize_macho_" in raw or "should_suppress_macho_notification" in raw:
            clean = strip_rust_comments_and_literals(raw)
            if all_files_are_tests or is_test_only_rel_path(rel_in_crate):
                dl = count_direct_layer_calls(clean)
            else:
                dl = max(0, count_direct_layer_calls(clean) - count_direct_layer_calls(strip_cfg_test_items(clean)))
            if dl > 0:
                out_map[crate_rel + "/" + rel_in_crate] = dl


def scan_client_compat_per_file(root, src_cache=None, it_cache=None, stat_src=None, stat_it=None):
    """Scan all 10 `client_compat_ratchet` counters per file + allowlist sets (exact Rust parity)."""
    src_cache = {} if src_cache is None else src_cache
    it_cache = {} if it_cache is None else it_cache
    server_roots = rl.discover_server_source_roots(root)
    it_layout = rl.resolve_server_it_layout(root, require_exists=False, require_if_workspace=True)
    it_scan_roots = rl.resolve_server_it_scan_roots(root, it_layout=it_layout, require_exists=False)

    counters = {k: {} for k in CLIENT_COMPAT_COUNTER_KEYS}
    known_rules = set()
    dirty = False
    stat_dirty = False
    service_ct_files = set()
    it_dispatch_files = set()
    it_dispatch_repo_paths = {}

    for sr in server_roots:
        crate_name = sr["crate_name"]
        src_dir = sr["src_dir"]
        compat_rs = os.path.join(src_dir, "router", "client_compat.rs")
        if os.path.isfile(compat_rs):
            crep = _scan_client_compat_rs(compat_rs)
            known_rules.update(crep["known_rules"])
            compat_rel = rl.repo_rel_for_src_rel(crate_name, "router/client_compat.rs")
            for k in ("rpc_rules", "suppress_rules", "notify_arms", "destiny_rewrites", "production_lines"):
                if crep[k] > 0:
                    counters[k][compat_rel] = crep[k]
        seq_rs = os.path.join(src_dir, "outbound_sequencer.rs")
        if os.path.isfile(seq_rs):
            seq_prod = strip_cfg_test_items(strip_rust_comments_and_literals(_read_text(seq_rs)))
            seq_cnt = _count_sequencer_set_state_rewrites(seq_prod)
            if seq_cnt > 0:
                counters["sequencer_set_state_rewrites"][
                    rl.repo_rel_for_src_rel(crate_name, "outbound_sequencer.rs")
                ] = seq_cnt

        for p in sorted(glob.glob(os.path.join(src_dir, "**", "*.rs"), recursive=True)):
            rel_in_src = os.path.relpath(p, src_dir).replace("\\", "/")
            rec, chg, st_chg = _scan_server_src_file(
                p, rel_in_src, src_cache, stat_src=stat_src, crate_name=crate_name
            )
            dirty = dirty or chg
            stat_dirty = stat_dirty or st_chg
            repo_rel = rl.repo_rel_for_src_rel(crate_name, rel_in_src)
            if rec["ct_cmp"] > 0:
                counters["transport_conditionals"][repo_rel] = rec["ct_cmp"]
            if rec["dl_test"] > 0:
                counters["direct_layer_test_calls"][repo_rel] = rec["dl_test"]
            if rel_in_src.startswith("services/") and (rec["ct_cmp"] > 0 or rec["ct_params"] > 0):
                service_ct_files.add(repo_rel)
                if rec["ct_cmp"] > 0:
                    counters["service_caller_trace_comparisons"][repo_rel] = rec["ct_cmp"]
                if rec["ct_params"] > 0:
                    counters["service_caller_trace_params"][repo_rel] = rec["ct_params"]

        skip_pfx = ("src/", "tests/it/") if sr["is_primary"] else ("src/",)
        _scan_direct_layer_extra_crate_files(
            sr["crate_dir"], sr["crate_rel"], skip_pfx, False, counters["direct_layer_test_calls"]
        )

    it_entries = []
    for dir_idx, (prefix_rel, scan_dir) in enumerate(it_scan_roots):
        for p in sorted(glob.glob(os.path.join(scan_dir, "**", "*.rs"), recursive=True)):
            rel_in_it = os.path.relpath(p, scan_dir).replace("\\", "/")
            it_entries.append((rel_in_it, dir_idx, prefix_rel, p))
    it_entries.sort(key=lambda item: (item[0], item[1], item[3]))
    for rel_in_it, _dir_idx, prefix_rel, p in it_entries:
        it_prefix = prefix_rel.rstrip("/") + "/"
        rec, chg, st_chg = _scan_it_file(p, rel_in_it, it_cache, stat_it=stat_it, cache_key_prefix=it_prefix)
        dirty = dirty or chg
        stat_dirty = stat_dirty or st_chg
        repo_rel_it = it_prefix + rel_in_it
        if rec["has_disp"]:
            key = repo_rel_it if rel_in_it in it_dispatch_files else rel_in_it
            it_dispatch_files.add(key)
            it_dispatch_repo_paths[key] = repo_rel_it
        if rec["dl_test"] > 0:
            counters["direct_layer_test_calls"][repo_rel_it] = rec["dl_test"]

    if it_layout["extracted"]:
        _scan_direct_layer_extra_crate_files(
            it_layout["crate_dir"],
            it_layout["crate_rel"],
            ("tests/it/", "src/"),
            True,
            counters["direct_layer_test_calls"],
        )

    sorted_counters = {k: dict(sorted(v.items())) for k, v in counters.items()}
    return {
        "counters": sorted_counters,
        "known_rules": sorted(known_rules),
        "service_caller_trace_files": sorted(service_ct_files),
        "it_dispatch_rpc_files": sorted(it_dispatch_files),
        "it_dispatch_rpc_repo_paths": dict(sorted(it_dispatch_repo_paths.items())),
        "_dirty": dirty,
        "_stat_dirty": stat_dirty,
    }


def _iter_arch_debt_entries(doc):
    """Normalize supported `arch_debt_ratchet.json` layouts into `(name, spec_dict)` pairs."""
    if not isinstance(doc, dict):
        return []
    if isinstance(doc.get("patterns"), dict):
        return [(str(k), v) for k, v in doc["patterns"].items() if isinstance(v, dict)]
    if isinstance(doc.get("entries"), list):
        out = []
        for item in doc["entries"]:
            if isinstance(item, dict) and item.get("name"):
                out.append((str(item["name"]), item))
        return out
    return [
        (str(k), v)
        for k, v in doc.items()
        if k not in ("version", "notes", "description", "schema_version") and isinstance(v, dict)
    ]


def _scan_stringly_error_bypass_file(prod):
    """Count TT-11 stringly BridgeRpcError bypass vectors in comment/literal/cfg(test)-stripped prod source."""
    c_const = len(STRINGLY_ERR_CONST_RE.findall(prod))
    c_nonlit = 0
    c_hdefs = 0
    c_hcalls = 0
    if "BridgeRpcError" in prod:
        c_nonlit = len(STRINGLY_ERR_NONLIT_CODE_RE.findall(prod))
        helper_names = set()
        for m in STRINGLY_ERR_HELPER_FN_RE.finditer(prod):
            fn_name, params, ret = m.group(1), m.group(2), m.group(3)
            if "BridgeRpcError" in ret and STRINGLY_ERR_CODE_PARAM_RE.search(params):
                c_hdefs += 1
                helper_names.add(fn_name)
        for fn_name in sorted(helper_names):
            all_calls = len(re.findall(r"(?<![A-Za-z0-9_.])\b" + re.escape(fn_name) + r"\s*\(", prod))
            def_cnt = len(re.findall(r"\bfn\s+" + re.escape(fn_name) + r"\s*(?:<[^>]*>)?\s*\(", prod))
            c_hcalls += max(0, all_calls - def_cnt)
    return {
        "const_err_str_defs": c_const,
        "bridge_rpc_error_nonlit_code": c_nonlit,
        "bridge_rpc_error_helper_defs": c_hdefs,
        "bridge_rpc_error_helper_calls": c_hcalls,
    }


STRINGLY_ERR_BYPASS_KEYS = (
    "const_err_str_defs",
    "bridge_rpc_error_nonlit_code",
    "bridge_rpc_error_helper_defs",
    "bridge_rpc_error_helper_calls",
)


def scan_stringly_error_bypass_per_file(root, bypass_cache=None, stat_bypass=None, canonical_keys=False):
    """Scan companion stringly BridgeRpcError bypass metrics per file across all server crates."""
    server_roots = rl.discover_server_source_roots(root)
    per_file = {k: {} for k in STRINGLY_ERR_BYPASS_KEYS}
    if not server_roots:
        return per_file, False, False
    dirty = False
    stat_dirty = False
    for sr in server_roots:
        crate_name = sr["crate_name"]
        src_dir = sr["src_dir"]
        for p in sorted(glob.glob(os.path.join(src_dir, "**", "*.rs"), recursive=True)):
            rel = os.path.relpath(p, src_dir).replace("\\", "/")
            if is_test_only_rel_path(rel):
                continue
            repo_rel = rl.repo_rel_for_src_rel(crate_name, rel)
            emit_key = rl.ratchet_key_for_src_rel(crate_name, rel, canonical=canonical_keys)
            rec = None
            sig = _file_sig(p) if stat_bypass is not None else None
            if stat_bypass is not None:
                st_hit = stat_bypass.get(repo_rel)
                if st_hit and st_hit.get("sig") == sig and isinstance(st_hit.get("rec"), dict):
                    rec = st_hit["rec"]
            if rec is None:
                raw_bytes = _read_bytes(p)
                ckey = "%s:%s" % (repo_rel, hashlib.sha1(raw_bytes).hexdigest()) if bypass_cache is not None else None
                if bypass_cache is not None and isinstance(bypass_cache.get(ckey), dict):
                    rec = bypass_cache[ckey]
                else:
                    raw = raw_bytes.decode("utf-8", errors="replace")
                    if "ERR" not in raw and "BridgeRpcError" not in raw:
                        rec = {k: 0 for k in STRINGLY_ERR_BYPASS_KEYS}
                    else:
                        prod = strip_cfg_test_items(strip_rust_comments_and_literals(raw))
                        rec = _scan_stringly_error_bypass_file(prod)
                    if bypass_cache is not None:
                        bypass_cache[ckey] = rec
                        dirty = True
                if stat_bypass is not None:
                    stat_bypass[repo_rel] = {"sig": sig, "rec": rec}
                    stat_dirty = True
            for k in STRINGLY_ERR_BYPASS_KEYS:
                c = int(rec.get(k, 0) or 0)
                if c > 0:
                    per_file[k][emit_key] = c
    return per_file, dirty, stat_dirty


def _check_stringly_error_bypass_cached(
    root,
    rel_path=STRINGLY_ERR_BYPASS_REL,
    bypass_cache=None,
    stat_bypass=None,
):
    """Validate companion stringly BridgeRpcError bypass ratchet (TT-11 / #1195 / #1538, v1 + v2)."""
    full_path = os.path.join(root, rel_path)
    if not os.path.isfile(full_path):
        # For pre-rebase real worktrees that have `.agents/` and `arch_debt_ratchet.json`,
        # fall back to the running gate's own reference file. Synthetic tempdirs stay isolated.
        if (
            rel_path == STRINGLY_ERR_BYPASS_REL
            and os.path.isdir(os.path.join(root, ".agents"))
            and os.path.isfile(os.path.join(root, "crates/eve-testkit/ratchets/arch_debt_ratchet.json"))
        ):
            fallback = os.path.join(
                os.path.dirname(os.path.dirname(os.path.abspath(__file__))),
                "references",
                "stringly_error_bypass_ratchet.json",
            )
            if os.path.isfile(fallback):
                full_path = fallback
            else:
                return [], False, False
        else:
            return [], False, False

    try:
        doc = _read_json(full_path)
    except (OSError, ValueError) as e:
        return [("RATCHET_ARCH_DEBT", "Failed to parse %s: %s" % (rel_path, e), rel_path, 1)], False, False

    rules = doc.get("rules") if isinstance(doc, dict) else None
    if not isinstance(rules, dict) or not rules:
        return [("RATCHET_ARCH_DEBT", "%s missing non-empty `rules` map" % rel_path, rel_path, 1)], False, False

    if not rl.discover_server_source_roots(root):
        return [], False, False

    violations = []
    for k in rules:
        if k not in STRINGLY_ERR_BYPASS_KEYS:
            violations.append(("RATCHET_ARCH_DEBT", "Unknown stringly-error bypass rule '%s'" % k, rel_path, 1))

    per_file, dirty, stat_dirty = scan_stringly_error_bypass_per_file(
        root, bypass_cache=bypass_cache, stat_bypass=stat_bypass
    )
    is_v2 = int(doc.get("version", 1) or 1) >= 2

    for k, spec in rules.items():
        if k not in per_file or not isinstance(spec, dict):
            continue
        obs_pf = per_file[k]
        if is_v2 or isinstance(spec.get("files"), dict):
            violations.extend(
                _validate_per_file_map(
                    "RATCHET_ARCH_DEBT",
                    "Stringly BridgeRpcError bypass metric '%s'" % k,
                    rel_path,
                    spec.get("files"),
                    obs_pf,
                    zero_required=bool(spec.get("zero_required") is True),
                    legacy_eve_server_prefix=rl.LEGACY_EVE_SERVER_SRC_PREFIX,
                )
            )
        else:
            got_occ = sum(obs_pf.values())
            got_files = len(obs_pf)
            max_occ = spec.get("max_occurrences")
            max_files = spec.get("max_files")
            if max_occ is not None and got_occ > max_occ:
                violations.append((
                    "RATCHET_ARCH_DEBT",
                    "Stringly BridgeRpcError bypass metric '%s' regressed above ratchet: found %d occurrences (max %d)"
                    % (k, got_occ, max_occ),
                    rel_path,
                    1,
                ))
            if max_files is not None and got_files > max_files:
                violations.append((
                    "RATCHET_ARCH_DEBT",
                    "Stringly BridgeRpcError bypass metric '%s' file count regressed above ratchet: found %d files (max %d)"
                    % (k, got_files, max_files),
                    rel_path,
                    1,
                ))
    return violations, dirty, stat_dirty


def check_stringly_error_bypass_ratchet(root, rel_path=STRINGLY_ERR_BYPASS_REL):
    """Validate companion stringly BridgeRpcError bypass ratchet (TT-11 / #1195)."""
    viols, _, _ = _check_stringly_error_bypass_cached(root, rel_path=rel_path)
    return viols


def _matches_arch_debt_path_include(crate_name, rel_in_src, repo_rel, inc):
    """Exact 1:1 mirror of `arch_debt_ratchet.rs::matches_rule_path_include`."""
    if inc.startswith("crates/"):
        return repo_rel == inc
    if crate_name == rl.PRIMARY_SERVER_CRATE:
        return rel_in_src == inc
    if inc == "router/binding.rs" and rl.is_router_runtime_crate(crate_name):
        return rel_in_src in ("router/binding.rs", "binding.rs")
    return False


def _matches_arch_debt_path_exclude(crate_name, rel_in_src, repo_rel, exc):
    """Exact 1:1 mirror of `arch_debt_ratchet.rs::matches_rule_path_exclude`."""
    if exc.startswith("crates/"):
        return repo_rel.startswith(exc)
    if crate_name == rl.PRIMARY_SERVER_CRATE:
        return exc in rel_in_src
    if exc == "system_actor":
        return rl.is_system_actor_crate(crate_name) or (
            rl.is_router_runtime_crate(crate_name) and "system_actor" in rel_in_src
        )
    if exc == "router/delta_":
        return rl.is_router_runtime_crate(crate_name) and (
            "router/delta_" in rel_in_src or rel_in_src.startswith("delta_")
        )
    if exc == "router/session.rs":
        return rl.is_router_runtime_crate(crate_name) and (
            "router/session.rs" in rel_in_src or rel_in_src == "session.rs"
        )
    return False


def scan_arch_debt_per_file(
    root,
    doc,
    rel_path="crates/eve-testkit/ratchets/arch_debt_ratchet.json",
    arch_cache=None,
    stat_arch=None,
    canonical_keys=False,
):
    """Compile and scan all rules in an `arch_debt_ratchet.json` document (v1 or v2), returning per-file counts."""
    entries = _iter_arch_debt_entries(doc)
    is_v2 = isinstance(doc, dict) and int(doc.get("version", 1) or 1) >= 2
    compiled = []
    violations = []
    needs_keep_literals = False
    for name, spec in entries:
        uses_per_file = is_v2 or isinstance(spec.get("files"), dict)
        max_occ = spec.get("max_occurrences", spec.get("max_calls", spec.get("max_count")))
        max_files = spec.get("max_files")
        if not uses_per_file:
            if max_occ is not None and (not isinstance(max_occ, int) or isinstance(max_occ, bool) or max_occ < 0):
                violations.append(("RATCHET_ARCH_DEBT", "%s has invalid max_occurrences=%r" % (name, max_occ), rel_path, 1))
                continue
            if max_files is not None and (not isinstance(max_files, int) or isinstance(max_files, bool) or max_files < 0):
                violations.append(("RATCHET_ARCH_DEBT", "%s has invalid max_files=%r" % (name, max_files), rel_path, 1))
                continue
            if spec.get("zero_required") is True and ((max_occ or 0) > 0 or (max_files or 0) > 0):
                violations.append((
                    "RATCHET_ARCH_DEBT",
                    "%s marks zero_required=true while max ceiling is non-zero (max_occurrences=%r, max_files=%r)"
                    % (name, max_occ, max_files),
                    rel_path,
                    1,
                ))
                continue
            if max_occ is None and max_files is None:
                continue

        counter = None
        rule_key_sig = None
        default_strip_lit = True
        default_path_inc = None
        default_path_exc = None

        if isinstance(spec.get("regex"), str) and spec["regex"]:
            try:
                rx = re.compile(spec["regex"])
            except re.error as e:
                violations.append(("RATCHET_ARCH_DEBT", "%s has invalid regex: %s" % (name, e), rel_path, 1))
                continue
            counter = lambda text, _rx=rx: len(_rx.findall(text))
            rule_key_sig = ("rx", spec["regex"])
        elif isinstance(spec.get("literals"), list) and spec["literals"]:
            pat = "|".join(re.escape(str(x)) for x in spec["literals"] if x)
            rx = re.compile(pat)
            counter = lambda text, _rx=rx: len(_rx.findall(text))
            rule_key_sig = ("lit", pat)
        elif name in ARCH_DEBT_CUSTOM_SCANNERS:
            counter, default_strip_lit, default_path_inc, default_path_exc = ARCH_DEBT_CUSTOM_SCANNERS[name]
            rule_key_sig = ("custom", name)
        elif name in ARCH_DEBT_PATTERNS:
            rx = ARCH_DEBT_PATTERNS[name]
            counter = lambda text, _rx=rx: len(_rx.findall(text))
            rule_key_sig = ("builtin", rx.pattern)
        else:
            violations.append((
                "RATCHET_ARCH_DEBT",
                "Architecture debt rule '%s' has no compiled regex, literals, or custom scanner and cannot be enforced (TT-09)"
                % name,
                rel_path,
                1,
            ))
            continue

        strip_lit = spec.get("strip_literals")
        if strip_lit is None:
            strip_lit = default_strip_lit
        keep_literals = not bool(strip_lit)
        needs_keep_literals = needs_keep_literals or keep_literals
        path_inc = spec.get("path_include") if spec.get("path_include") is not None else default_path_inc
        path_exc = (
            spec.get("path_exclude_substring")
            if spec.get("path_exclude_substring") is not None
            else default_path_exc
        )
        compiled.append((name, spec, counter, max_occ, max_files, keep_literals, path_inc, path_exc, rule_key_sig, uses_per_file))

    per_file = {name: {} for name, *_ in compiled}
    server_roots = rl.discover_server_source_roots(root)
    if not compiled or not server_roots:
        return per_file, compiled, violations, False, False

    rules_sig_raw = json.dumps(
        [(n, kl, pi, pe, rks) for n, _, _, _, _, kl, pi, pe, rks, _ in compiled],
        sort_keys=True,
    )
    rules_sig = hashlib.sha1(rules_sig_raw.encode("utf-8")).hexdigest()[:16]

    dirty = False
    stat_dirty = False
    for sr in server_roots:
        crate_name = sr["crate_name"]
        src_dir = sr["src_dir"]
        for p in sorted(glob.glob(os.path.join(src_dir, "**", "*.rs"), recursive=True)):
            rel = os.path.relpath(p, src_dir).replace("\\", "/")
            if is_test_only_rel_path(rel):
                continue
            repo_rel = rl.repo_rel_for_src_rel(crate_name, rel)
            emit_key = rl.ratchet_key_for_src_rel(crate_name, rel, canonical=canonical_keys)
            file_counts = None
            sig = _file_sig(p) if stat_arch is not None else None
            if stat_arch is not None:
                st_hit = stat_arch.get(repo_rel)
                if (
                    st_hit
                    and st_hit.get("sig") == sig
                    and st_hit.get("rsig") == rules_sig
                    and isinstance(st_hit.get("counts"), dict)
                ):
                    file_counts = st_hit["counts"]
            if file_counts is None:
                raw_bytes = _read_bytes(p)
                ckey = (
                    "%s:%s:%s" % (repo_rel, rules_sig, hashlib.sha1(raw_bytes).hexdigest())
                    if arch_cache is not None
                    else None
                )
                if arch_cache is not None and isinstance(arch_cache.get(ckey), dict):
                    file_counts = arch_cache[ckey]
                else:
                    raw = raw_bytes.decode("utf-8", errors="replace")
                    fully = strip_rust_comments_and_literals(raw)
                    prod = strip_cfg_test_items(fully)
                    prod_keep = (
                        strip_comments_and_cfg_tests_keep_literals(raw, fully, prod)
                        if needs_keep_literals
                        else None
                    )
                    file_counts = {}
                    for name, _, counter, _, _, keep_literals, path_inc, path_exc, _, _ in compiled:
                        if path_inc is not None and not _matches_arch_debt_path_include(crate_name, rel, repo_rel, path_inc):
                            continue
                        if path_exc is not None and _matches_arch_debt_path_exclude(crate_name, rel, repo_rel, path_exc):
                            continue
                        target_txt = prod_keep if keep_literals else prod
                        c = counter(target_txt)
                        if c > 0:
                            file_counts[name] = c
                    if arch_cache is not None:
                        arch_cache[ckey] = file_counts
                        dirty = True
                if stat_arch is not None:
                    stat_arch[repo_rel] = {"sig": sig, "rsig": rules_sig, "counts": file_counts}
                    stat_dirty = True
            for name, c in file_counts.items():
                if name in per_file and c > 0:
                    per_file[name][emit_key] = c

    return per_file, compiled, violations, dirty, stat_dirty


def _check_arch_debt_ratchet_cached(
    root,
    rel_path="crates/eve-testkit/ratchets/arch_debt_ratchet.json",
    arch_cache=None,
    stat_arch=None,
):
    """Conditionally validate `arch_debt_ratchet.json` (#1197 / #1538, v1 + v2 per-file).

    Enforces ALL configured rules — including custom non-regex scanners (`slash_command_prefix_parse`,
    `router_binding_grace_helpers`, `ballpark_locks_outside_system_actor`) and fails hard on any rule
    without a compiled scanner/regex/literals (TT-09). Zero-required rules stay pinned at 0; non-zero
    rules enforce upper bounds (per-file in v2, aggregate in v1) with NO non-zero equality pins (#1538)."""
    full_path = os.path.join(root, rel_path)
    if not os.path.isfile(full_path):
        return [], False, False
    try:
        doc = _read_json(full_path)
    except (OSError, ValueError) as e:
        return [("RATCHET_ARCH_DEBT", "Failed to parse %s: %s" % (rel_path, e), rel_path, 1)], False, False

    per_file, compiled, violations, dirty, stat_dirty = scan_arch_debt_per_file(
        root, doc, rel_path=rel_path, arch_cache=arch_cache, stat_arch=stat_arch
    )
    if not compiled or not rl.discover_server_source_roots(root):
        return violations, dirty, stat_dirty

    for name, spec, _, max_occ, max_files, _, _, _, _, uses_per_file in compiled:
        obs_pf = per_file[name]
        if uses_per_file:
            violations.extend(
                _validate_per_file_map(
                    "RATCHET_ARCH_DEBT",
                    "Architecture debt pattern '%s'" % name,
                    rel_path,
                    spec.get("files"),
                    obs_pf,
                    zero_required=bool(spec.get("zero_required") is True),
                    legacy_eve_server_prefix=rl.LEGACY_EVE_SERVER_SRC_PREFIX,
                )
            )
            continue
        got_occ = sum(obs_pf.values())
        got_files = len(obs_pf)
        if max_occ is not None and got_occ > max_occ:
            violations.append((
                "RATCHET_ARCH_DEBT",
                "Architecture debt pattern '%s' regressed above ratchet: found %d occurrences (max %d)"
                % (name, got_occ, max_occ),
                rel_path,
                1,
            ))
        if max_files is not None and got_files > max_files:
            violations.append((
                "RATCHET_ARCH_DEBT",
                "Architecture debt pattern '%s' file count regressed above ratchet: found %d files (max %d)"
                % (name, got_files, max_files),
                rel_path,
                1,
            ))
    return violations, dirty, stat_dirty


def check_arch_debt_ratchet(root, rel_path="crates/eve-testkit/ratchets/arch_debt_ratchet.json"):
    """Conditionally validate `arch_debt_ratchet.json` (#1197) when present."""
    viols, _, _ = _check_arch_debt_ratchet_cached(root, rel_path=rel_path)
    return viols


class _LazyCacheSection(object):
    """Defer parsing the large cross-worktree content-addressed cache until a stat-index miss occurs."""

    def __init__(self, loader, section):
        self._loader = loader
        self._section = section

    def get(self, key, default=None):
        return self._loader().setdefault(self._section, {}).get(key, default)

    def __getitem__(self, key):
        return self._loader().setdefault(self._section, {})[key]

    def __contains__(self, key):
        return key in self._loader().setdefault(self._section, {})

    def __setitem__(self, key, val):
        self._loader().setdefault(self._section, {})[key] = val


def check_all_ratchets(root, cache_path=None):
    """Run all workspace source ratchets in < 1s without spawning `cargo`."""
    stat_path = None
    if cache_path is None:
        try:
            cache_path = os.path.join(rl.main_state_dir(root), RATCHET_CACHE_FILENAME)
            stat_path = os.path.join(rl.state_dir(root), RATCHET_STAT_FILENAME)
        except BaseException:  # noqa: BLE001
            cache_path = None
            stat_path = None

    cache_box = [None]

    def _get_cache():
        if cache_box[0] is None:
            cache_box[0] = _load_cache(cache_path)
        return cache_box[0]

    stat_idx = _load_cache(stat_path) if stat_path else None
    src_cache = _LazyCacheSection(_get_cache, "src_files")
    it_cache = _LazyCacheSection(_get_cache, "it_files")
    lock_cache = _LazyCacheSection(_get_cache, "lock_files")
    arch_cache = _LazyCacheSection(_get_cache, "arch_files")
    bypass_cache = _LazyCacheSection(_get_cache, "bypass_files")
    pg_cache = _LazyCacheSection(_get_cache, "pg_files")
    stat_src = stat_idx.setdefault("src_files", {}) if stat_idx is not None else None
    stat_it = stat_idx.setdefault("it_files", {}) if stat_idx is not None else None
    stat_lock = stat_idx.setdefault("lock_files", {}) if stat_idx is not None else None
    stat_arch = stat_idx.setdefault("arch_files", {}) if stat_idx is not None else None
    stat_bypass = stat_idx.setdefault("bypass_files", {}) if stat_idx is not None else None
    stat_pg = stat_idx.setdefault("pg_files", {}) if stat_idx is not None else None
    dirty = False
    stat_dirty = False
    violations = []

    enc_ratchet_rel = "crates/eve-proto/ratchets/raw_encode_field_ratchet.json"
    notify_ratchet_rel = "crates/eve-testkit/ratchets/raw_notify_ratchet.json"
    dispatch_ratchet_rel = "crates/eve-testkit/ratchets/raw_dispatch_ratchet.json"
    compat_ratchet_rel = "crates/eve-testkit/ratchets/client_compat_ratchet.json"
    untyped_ue_rel = UNTYPED_USER_ERROR_REL
    test_fixture_rel = TEST_FIXTURE_REL
    sys_lifecycle_rel = SYSTEM_LIFECYCLE_REL

    has_enc = os.path.isfile(os.path.join(root, enc_ratchet_rel))
    has_notify = os.path.isfile(os.path.join(root, notify_ratchet_rel))
    has_dispatch = os.path.isfile(os.path.join(root, dispatch_ratchet_rel))
    has_compat = os.path.isfile(os.path.join(root, compat_ratchet_rel))
    has_untyped_ue = os.path.isfile(os.path.join(root, untyped_ue_rel))
    has_test_fixture = os.path.isfile(os.path.join(root, test_fixture_rel))
    has_sys_lifecycle = os.path.isfile(os.path.join(root, sys_lifecycle_rel))

    server_roots = rl.discover_server_source_roots(root)
    it_layout = rl.resolve_server_it_layout(
        root,
        require_exists=(has_dispatch or has_test_fixture),
        require_if_workspace=True,
    )
    it_scan_roots = rl.resolve_server_it_scan_roots(
        root,
        it_layout=it_layout,
        require_exists=(has_dispatch or has_test_fixture),
    )

    enc_calls = enc_files = 0
    notify_calls = notify_files = 0
    transport_conditionals_pf = {}
    service_ct_cmp_pf = {}
    service_ct_params_pf = {}
    service_ct_files = set()
    direct_layer_test_calls_pf = {}
    ue_per_file = {}
    sl_spawn_pf = {}
    sl_seed_pf = {}
    seq_pf = {}

    if (has_enc or has_notify or has_compat or has_untyped_ue or has_sys_lifecycle) and server_roots:
        for sr in server_roots:
            crate_name = sr["crate_name"]
            src_dir = sr["src_dir"]
            for p in sorted(glob.glob(os.path.join(src_dir, "**", "*.rs"), recursive=True)):
                rel_in_src = os.path.relpath(p, src_dir).replace("\\", "/")
                rec, chg, st_chg = _scan_server_src_file(
                    p, rel_in_src, src_cache, stat_src=stat_src, crate_name=crate_name
                )
                dirty = dirty or chg
                stat_dirty = stat_dirty or st_chg
                repo_rel = rl.repo_rel_for_src_rel(crate_name, rel_in_src)
                emit_key = rl.ratchet_key_for_src_rel(crate_name, rel_in_src)
                if rec["enc"] > 0:
                    enc_calls += rec["enc"]
                    enc_files += 1
                if rec["notify"] > 0:
                    notify_calls += rec["notify"]
                    notify_files += 1
                if rec["ct_cmp"] > 0:
                    transport_conditionals_pf[repo_rel] = rec["ct_cmp"]
                if rec["dl_test"] > 0:
                    direct_layer_test_calls_pf[repo_rel] = rec["dl_test"]
                if rel_in_src == "outbound_sequencer.rs" and int(rec.get("seq_rw", 0) or 0) > 0:
                    seq_pf[repo_rel] = int(rec["seq_rw"])
                if rel_in_src.startswith("services/") and (rec["ct_cmp"] > 0 or rec["ct_params"] > 0):
                    if rec["ct_cmp"] > 0:
                        service_ct_cmp_pf[repo_rel] = rec["ct_cmp"]
                    if rec["ct_params"] > 0:
                        service_ct_params_pf[repo_rel] = rec["ct_params"]
                    service_ct_files.add(repo_rel)
                if rec.get("ue", 0) > 0:
                    ue_per_file[emit_key] = rec["ue"]
                if rec.get("sl_spawn", 0) > 0:
                    sl_spawn_pf[emit_key] = int(rec["sl_spawn"])
                if rec.get("sl_seed", 0) > 0:
                    sl_seed_pf[emit_key] = int(rec["sl_seed"])

    disp_none_calls = disp_none_files = 0
    it_dispatch_files = set()
    it_dispatch_repo_paths = {}
    test_fixture_hbs_pf = {}
    test_fixture_drpc_pf = {}
    if (has_dispatch or has_compat or has_test_fixture) and it_scan_roots:
        it_entries = []
        for dir_idx, (prefix_rel, scan_dir) in enumerate(it_scan_roots):
            for p in sorted(glob.glob(os.path.join(scan_dir, "**", "*.rs"), recursive=True)):
                rel_in_it = os.path.relpath(p, scan_dir).replace("\\", "/")
                it_entries.append((rel_in_it, dir_idx, prefix_rel, p))
        it_entries.sort(key=lambda item: (item[0], item[1], item[3]))
        for rel_in_it, _dir_idx, prefix_rel, p in it_entries:
            it_prefix = prefix_rel.rstrip("/") + "/"
            rec, chg, st_chg = _scan_it_file(p, rel_in_it, it_cache, stat_it=stat_it, cache_key_prefix=it_prefix)
            dirty = dirty or chg
            stat_dirty = stat_dirty or st_chg
            repo_rel_it = it_prefix + rel_in_it
            if rec["raw_none"] > 0:
                disp_none_calls += rec["raw_none"]
                disp_none_files += 1
            if rec["has_disp"]:
                key = repo_rel_it if rel_in_it in it_dispatch_files else rel_in_it
                it_dispatch_files.add(key)
                it_dispatch_repo_paths[key] = repo_rel_it
            if rec["dl_test"] > 0:
                direct_layer_test_calls_pf[repo_rel_it] = rec["dl_test"]
            if rec.get("hbs", 0) > 0:
                test_fixture_hbs_pf[repo_rel_it] = int(rec["hbs"])
            if rec.get("drpc", 0) > 0:
                test_fixture_drpc_pf[repo_rel_it] = int(rec["drpc"])

    # Also check non-`src/` files across all server crates & extracted-IT crate for `client_compat`
    if has_compat:
        for sr in server_roots:
            skip_pfx = ("src/", "tests/it/") if sr["is_primary"] else ("src/",)
            _scan_direct_layer_extra_crate_files(
                sr["crate_dir"], sr["crate_rel"], skip_pfx, False, direct_layer_test_calls_pf
            )
        if it_layout["extracted"]:
            _scan_direct_layer_extra_crate_files(
                it_layout["crate_dir"],
                it_layout["crate_rel"],
                ("tests/it/", "src/"),
                True,
                direct_layer_test_calls_pf,
            )

    if has_enc:
        try:
            er = _read_json(os.path.join(root, enc_ratchet_rel))
            max_c = int(er["max_raw_encode_field_calls"])
            max_f = int(er["max_files_with_raw_encode_field"])
            if enc_calls > max_c:
                violations.append((
                    "RATCHET_RAW_ENCODE_FIELD",
                    "Raw encode_*_field(...) count regressed above falling ratchet: found %d, max_raw_encode_field_calls=%d. Use eve_proto::pb::message(type_name) instead."
                    % (enc_calls, max_c),
                    enc_ratchet_rel,
                    1,
                ))
            if enc_files > max_f:
                violations.append((
                    "RATCHET_RAW_ENCODE_FIELD",
                    "Files containing encode_*_field(...) regressed above ratchet: found %d, max_files_with_raw_encode_field=%d."
                    % (enc_files, max_f),
                    enc_ratchet_rel,
                    1,
                ))
        except (OSError, ValueError, KeyError, TypeError) as e:
            violations.append(("RATCHET_RAW_ENCODE_FIELD", "Invalid %s: %s" % (enc_ratchet_rel, e), enc_ratchet_rel, 1))

    if has_notify:
        try:
            nr = _read_json(os.path.join(root, notify_ratchet_rel))
            max_c = int(nr["max_raw_notify_calls"])
            max_f = int(nr["max_files_with_raw_notify"])
            if notify_calls > max_c:
                violations.append((
                    "RATCHET_RAW_NOTIFY",
                    "Raw untyped notify call count regressed above falling ratchet: found %d calls across %d files, max_raw_notify_calls=%d, max_files_with_raw_notify=%d. Route new/modified notifications through router::notify_registry instead."
                    % (notify_calls, notify_files, max_c, max_f),
                    notify_ratchet_rel,
                    1,
                ))
            if notify_files > max_f:
                violations.append((
                    "RATCHET_RAW_NOTIFY",
                    "Files containing raw untyped notify calls regressed above ratchet: found %d files (%d calls), max_files_with_raw_notify=%d."
                    % (notify_files, notify_calls, max_f),
                    notify_ratchet_rel,
                    1,
                ))
        except (OSError, ValueError, KeyError, TypeError) as e:
            violations.append(("RATCHET_RAW_NOTIFY", "Invalid %s: %s" % (notify_ratchet_rel, e), notify_ratchet_rel, 1))

    if has_dispatch:
        try:
            dr = _read_json(os.path.join(root, dispatch_ratchet_rel))
            max_c = int(dr["max_raw_dispatch_calls"])
            max_f = int(dr["max_files_with_raw_dispatch"])
            if disp_none_calls > max_c:
                violations.append((
                    "RATCHET_RAW_DISPATCH",
                    "Raw ctx.dispatch_rpc(..., None) count regressed above falling ratchet: found %d, max_raw_dispatch_calls=%d. Route new/modified calls through ClientHarness instead of None."
                    % (disp_none_calls, max_c),
                    dispatch_ratchet_rel,
                    1,
                ))
            if disp_none_files > max_f:
                violations.append((
                    "RATCHET_RAW_DISPATCH",
                    "Files containing ctx.dispatch_rpc(..., None) regressed above ratchet: found %d, max_files_with_raw_dispatch=%d."
                    % (disp_none_files, max_f),
                    dispatch_ratchet_rel,
                    1,
                ))
        except (OSError, ValueError, KeyError, TypeError) as e:
            violations.append(("RATCHET_RAW_DISPATCH", "Invalid %s: %s" % (dispatch_ratchet_rel, e), dispatch_ratchet_rel, 1))

    lr_viol, lr_dirty, lr_sdirty = _check_lock_rank_ratchet_cached(root, lock_cache=lock_cache, stat_lock=stat_lock)
    violations.extend(lr_viol)
    dirty = dirty or lr_dirty
    stat_dirty = stat_dirty or lr_sdirty

    if has_compat:
        try:
            cr = _read_json(os.path.join(root, compat_ratchet_rel))
            compat_pf = {
                "rpc_rules": {},
                "suppress_rules": {},
                "notify_arms": {},
                "destiny_rewrites": {},
                "production_lines": {},
            }
            compat_known_rules = set()
            for sr in server_roots:
                compat_rs = os.path.join(sr["src_dir"], "router", "client_compat.rs")
                if os.path.isfile(compat_rs):
                    crep = _scan_client_compat_rs(compat_rs)
                    compat_known_rules.update(crep["known_rules"])
                    compat_rel = rl.repo_rel_for_src_rel(sr["crate_name"], "router/client_compat.rs")
                    for ck in compat_pf:
                        if crep[ck] > 0:
                            compat_pf[ck][compat_rel] = crep[ck]
            seq_cnt = sum(seq_pf.values())

            for field in ("known_rules", "allowed_service_caller_trace_files", "allowed_it_dispatch_rpc_files"):
                arr = cr.get(field, [])
                if not isinstance(arr, list) or any(arr[i] >= arr[i + 1] for i in range(len(arr) - 1)):
                    violations.append((
                        "RATCHET_CLIENT_COMPAT",
                        "%s in %s must be strictly sorted and deduplicated" % (field, compat_ratchet_rel),
                        compat_ratchet_rel,
                        1,
                    ))

            is_v2 = int(cr.get("version", 1) or 1) >= 2 or isinstance(cr.get("counters"), dict)
            if is_v2:
                obs_counters = {
                    "rpc_rules": compat_pf["rpc_rules"],
                    "suppress_rules": compat_pf["suppress_rules"],
                    "notify_arms": compat_pf["notify_arms"],
                    "destiny_rewrites": compat_pf["destiny_rewrites"],
                    "production_lines": compat_pf["production_lines"],
                    "sequencer_set_state_rewrites": seq_pf,
                    "transport_conditionals": transport_conditionals_pf,
                    "direct_layer_test_calls": direct_layer_test_calls_pf,
                    "service_caller_trace_comparisons": service_ct_cmp_pf,
                    "service_caller_trace_params": service_ct_params_pf,
                }
                base_counters = cr.get("counters")
                if not isinstance(base_counters, dict):
                    violations.append((
                        "RATCHET_CLIENT_COMPAT",
                        "%s v2 missing `counters` map" % compat_ratchet_rel,
                        compat_ratchet_rel,
                        1,
                    ))
                else:
                    for cname in CLIENT_COMPAT_COUNTER_KEYS:
                        if cname not in base_counters:
                            violations.append((
                                "RATCHET_CLIENT_COMPAT",
                                "%s v2 missing counter `%s`" % (compat_ratchet_rel, cname),
                                compat_ratchet_rel,
                                1,
                            ))
                            continue
                        violations.extend(
                            _validate_per_file_map(
                                "RATCHET_CLIENT_COMPAT",
                                "client_compat counter '%s'" % cname,
                                compat_ratchet_rel,
                                base_counters[cname],
                                obs_counters[cname],
                                zero_required=True,
                            )
                        )
            else:
                upper_pairs = [
                    ("max_rpc_rules", sum(compat_pf["rpc_rules"].values())),
                    ("max_suppress_rules", sum(compat_pf["suppress_rules"].values())),
                    ("max_notify_arms", sum(compat_pf["notify_arms"].values())),
                    ("max_destiny_rewrites", sum(compat_pf["destiny_rewrites"].values())),
                    ("max_production_lines", sum(compat_pf["production_lines"].values())),
                    ("max_transport_conditionals", sum(transport_conditionals_pf.values())),
                    ("max_direct_layer_test_calls", sum(direct_layer_test_calls_pf.values())),
                    ("max_service_caller_trace_comparisons", sum(service_ct_cmp_pf.values())),
                    ("max_service_caller_trace_params", sum(service_ct_params_pf.values())),
                ]
                if cr.get("max_sequencer_set_state_rewrites") is not None:
                    upper_pairs.append(("max_sequencer_set_state_rewrites", seq_cnt))
                for fname, obs_val in upper_pairs:
                    exp_val = int(cr[fname])
                    if obs_val > exp_val:
                        violations.append((
                            "RATCHET_CLIENT_COMPAT",
                            "%s regressed above falling ratchet: observed %d, %s=%d"
                            % (fname, obs_val, fname, exp_val),
                            compat_ratchet_rel,
                            1,
                        ))

            # Allowlist sets enforce subset-only (`observed <= allowed`): deletions never collide (#1538).
            exp_rules = set(cr.get("known_rules", ()))
            added_rules = sorted(compat_known_rules - exp_rules)
            if added_rules:
                violations.append((
                    "RATCHET_CLIENT_COMPAT",
                    "Unlisted client_compat rules added without updating %s: %s" % (compat_ratchet_rel, added_rules[:10]),
                    compat_ratchet_rel,
                    1,
                ))
            exp_svc = set(cr.get("allowed_service_caller_trace_files", ()))
            added_svc = sorted(service_ct_files - exp_svc)
            if added_svc:
                violations.append((
                    "RATCHET_CLIENT_COMPAT",
                    "New caller_trace usage appeared in server services/: %s" % added_svc[:10],
                    compat_ratchet_rel,
                    1,
                ))
            allowed_it = set(cr.get("allowed_it_dispatch_rpc_files", ()))
            disallowed_it = sorted(
                entry
                for entry in it_dispatch_files
                if not _it_dispatch_entry_allowed(entry, it_dispatch_repo_paths.get(entry), allowed_it)
            )
            if disallowed_it:
                violations.append((
                    "RATCHET_CLIENT_COMPAT",
                    "Integration test files outside allowed_it_dispatch_rpc_files contain .dispatch_rpc(: %s"
                    % disallowed_it[:10],
                    compat_ratchet_rel,
                    1,
                ))
        except (OSError, ValueError, KeyError, TypeError) as e:
            violations.append(("RATCHET_CLIENT_COMPAT", "Invalid client_compat ratchet state: %s" % e, compat_ratchet_rel, 1))

    if has_untyped_ue:
        violations.extend(check_untyped_user_error_ratchet(root, rel_path=untyped_ue_rel, observed_per_file=ue_per_file))

    if has_test_fixture:
        violations.extend(
            check_test_fixture_ratchet(
                root,
                rel_path=test_fixture_rel,
                observed_per_file={
                    "hand_built_sessions": test_fixture_hbs_pf,
                    "discarded_rpc_results": test_fixture_drpc_pf,
                },
            )
        )

    if has_sys_lifecycle:
        violations.extend(
            check_system_lifecycle_ratchet(
                root,
                rel_path=sys_lifecycle_rel,
                observed_per_file={
                    SYSTEM_LIFECYCLE_RULE_GET_OR_SPAWN: sl_spawn_pf,
                    SYSTEM_LIFECYCLE_RULE_SEED_IF_MISSING: sl_seed_pf,
                },
            )
        )

    ad_viol, ad_dirty, ad_sdirty = _check_arch_debt_ratchet_cached(
        root, arch_cache=arch_cache, stat_arch=stat_arch
    )
    violations.extend(ad_viol)
    dirty = dirty or ad_dirty
    stat_dirty = stat_dirty or ad_sdirty

    sb_viol, sb_dirty, sb_sdirty = _check_stringly_error_bypass_cached(
        root, bypass_cache=bypass_cache, stat_bypass=stat_bypass
    )
    violations.extend(sb_viol)
    dirty = dirty or sb_dirty
    stat_dirty = stat_dirty or sb_sdirty

    pg_viol, pg_dirty, pg_sdirty = _check_process_global_ratchet_cached(
        root, pg_cache=pg_cache, stat_pg=stat_pg
    )
    violations.extend(pg_viol)
    dirty = dirty or pg_dirty
    stat_dirty = stat_dirty or pg_sdirty

    if dirty and cache_box[0] is not None:
        _save_cache(cache_path, cache_box[0])
    if stat_dirty and stat_path:
        _save_cache(stat_path, stat_idx)
    return violations


# ---------------------------------------------------------------------------
# Umbrella / RFC `Fixes #<N>` Auto-Close Guard & `<= 5` Batch Cap
# ---------------------------------------------------------------------------

def _parse_issue_numbers(val):
    nums = set()
    if isinstance(val, int) and not isinstance(val, bool) and val > 0:
        nums.add(val)
    elif isinstance(val, str):
        for m in re.findall(r"\d+", val):
            nums.add(int(m))
    elif isinstance(val, list):
        for item in val:
            nums |= _parse_issue_numbers(item)
    return nums


def protected_umbrella_issues(root):
    """Return `{issue_num: reason_str}` of umbrella RFC/architecture issues and non-zero ratchet
    `owning_issue`s that must NOT be auto-closed via `Fixes #N` / `Closes #N` / `Resolves #N`."""
    protected = {
        n: "open RFC/architecture umbrella tracker"
        for n in DEFAULT_UMBRELLA_ISSUES
    }

    # Check if #932 or #933 ratchets have reached complete zero across all owning ratchets.
    notify_path = os.path.join(root, "crates/eve-testkit/ratchets/raw_notify_ratchet.json")
    if os.path.isfile(notify_path):
        try:
            nr = _read_json(notify_path)
            if int(nr.get("max_raw_notify_calls", 1)) == 0:
                protected.pop(932, None)
        except (OSError, ValueError, TypeError):
            pass

    compat_path = os.path.join(root, "crates/eve-testkit/ratchets/client_compat_ratchet.json")
    enc_path = os.path.join(root, "crates/eve-proto/ratchets/raw_encode_field_ratchet.json")
    if os.path.isfile(compat_path) and os.path.isfile(enc_path):
        try:
            cr = _read_json(compat_path)
            er = _read_json(enc_path)
            if isinstance(cr.get("counters"), dict):
                compat_counters = [
                    sum(int(v or 0) for v in (cr["counters"].get(k) or {}).values())
                    for k in (
                        "rpc_rules",
                        "suppress_rules",
                        "notify_arms",
                        "destiny_rewrites",
                        "sequencer_set_state_rewrites",
                        "transport_conditionals",
                        "service_caller_trace_comparisons",
                        "service_caller_trace_params",
                    )
                ]
            else:
                compat_counters = [
                    int(cr.get(k, 1) or 0)
                    for k in (
                        "max_rpc_rules",
                        "max_suppress_rules",
                        "max_notify_arms",
                        "max_destiny_rewrites",
                        "max_transport_conditionals",
                        "max_service_caller_trace_comparisons",
                        "max_service_caller_trace_params",
                    )
                ]
            if int(er.get("max_raw_encode_field_calls", 1)) == 0 and sum(compat_counters) == 0:
                protected.pop(933, None)
            else:
                for iss in _parse_issue_numbers(cr.get("owning_issue")):
                    protected[iss] = "non-zero client_compat_ratchet.json"
        except (OSError, ValueError, TypeError):
            pass

    arch_path = os.path.join(root, "crates/eve-testkit/ratchets/arch_debt_ratchet.json")
    if os.path.isfile(arch_path):
        try:
            ad = _read_json(arch_path)
            by_issue = {}
            for name, spec in _iter_arch_debt_entries(ad):
                if isinstance(spec.get("files"), dict):
                    cnt_i = sum(int(v or 0) for v in spec["files"].values())
                else:
                    cnt = spec.get("max_occurrences", spec.get("max_calls", spec.get("max_count", 0)))
                    cnt_i = int(cnt) if isinstance(cnt, int) and not isinstance(cnt, bool) else 0
                for iss in _parse_issue_numbers(spec.get("owning_issue", spec.get("owning_issues"))):
                    by_issue.setdefault(iss, []).append((name, cnt_i))
            for iss, items in by_issue.items():
                nonzero = [nm for nm, c in items if c > 0]
                if nonzero:
                    protected[iss] = "non-zero arch_debt_ratchet.json (%s)" % ", ".join(nonzero[:3])
                elif iss not in DEFAULT_UMBRELLA_ISSUES:
                    protected.pop(iss, None)
        except (OSError, ValueError, TypeError):
            pass

    tf_path = os.path.join(root, TEST_FIXTURE_REL)
    if os.path.isfile(tf_path):
        try:
            tf = _read_json(tf_path)
            if isinstance(tf, dict) and isinstance(tf.get("patterns"), dict):
                nonzero = []
                for pat_name, spec in tf["patterns"].items():
                    if isinstance(spec, dict) and isinstance(spec.get("files"), dict):
                        if sum(int(v or 0) for v in spec["files"].values()) > 0:
                            nonzero.append(str(pat_name))
                for iss in _parse_issue_numbers(tf.get("owning_issue")):
                    if nonzero:
                        protected[iss] = "non-zero test_fixture_ratchet.json (%s)" % ", ".join(nonzero[:3])
                    elif iss not in DEFAULT_UMBRELLA_ISSUES:
                        protected.pop(iss, None)
        except (OSError, ValueError, TypeError):
            pass

    sl_path = os.path.join(root, SYSTEM_LIFECYCLE_REL)
    if os.path.isfile(sl_path):
        try:
            sl = _read_json(sl_path)
            if isinstance(sl, dict) and isinstance(sl.get("rules"), dict):
                by_issue = {}
                for rname, spec in sl["rules"].items():
                    if not isinstance(spec, dict) or not isinstance(spec.get("files"), dict):
                        continue
                    cnt_i = sum(int(v or 0) for v in spec["files"].values())
                    for iss in _parse_issue_numbers(spec.get("owning_issue")):
                        by_issue.setdefault(iss, []).append((str(rname), cnt_i))
                for iss, items in by_issue.items():
                    nonzero = [nm for nm, c in items if c > 0]
                    if nonzero:
                        protected[iss] = "non-zero system_lifecycle_ratchet.json (%s)" % ", ".join(nonzero[:3])
                    elif iss not in DEFAULT_UMBRELLA_ISSUES:
                        protected.pop(iss, None)
        except (OSError, ValueError, TypeError):
            pass

    pg_path = os.path.join(root, PROCESS_GLOBAL_REL)
    if os.path.isfile(pg_path):
        try:
            pg = _read_json(pg_path)
            if isinstance(pg, dict):
                groups = pg.get("groups") if isinstance(pg.get("groups"), dict) else {}
                decls = pg.get("declarations") if isinstance(pg.get("declarations"), list) else []
                nonzero_groups = []
                for gname in PROCESS_GLOBAL_GROUPS:
                    if gname not in PROCESS_GLOBAL_DEBT_GROUPS:
                        continue
                    pol = groups.get(gname)
                    pol_max = int(pol.get("max_count", 0) or 0) if isinstance(pol, dict) else 0
                    decl_sum = sum(
                        int(e.get("max_count", 0) or 0)
                        for e in decls
                        if isinstance(e, dict) and e.get("group") == gname
                    )
                    if pol_max > 0 or decl_sum > 0:
                        nonzero_groups.append(gname)
                for iss in _parse_issue_numbers(pg.get("owning_issue")):
                    if nonzero_groups:
                        protected[iss] = "non-zero process_global_ratchet.json (%s)" % ", ".join(nonzero_groups[:3])
                    elif iss not in DEFAULT_UMBRELLA_ISSUES:
                        protected.pop(iss, None)
        except (OSError, ValueError, TypeError):
            pass

    return protected


def extract_closing_issues(commit_message):
    """Extract sorted distinct GitHub issue numbers targeted by auto-closing keywords in `commit_message`."""
    closed = set()
    for m in CLOSING_CLAUSE_RE.finditer(commit_message):
        for num_str in ISSUE_NUM_RE.findall(m.group(0)):
            closed.add(int(num_str))
    return sorted(closed)


def lint_commit_messages_for_issue_closures(commits, protected_issues, claims_allow_batch=False, max_fixes=MAX_FIXES_PER_COMMIT):
    """Validate `(sha, message)` pairs from a review branch (`base..HEAD`)."""
    violations = []
    for sha, msg in commits:
        short = sha[:9]
        closing = extract_closing_issues(msg)
        if not closing:
            continue
        for iss in closing:
            if iss in protected_issues:
                violations.append((
                    "UMBRELLA_ISSUE_AUTOCLOSE",
                    "Commit %s uses a GitHub closing keyword on #%d (%s). Use `Refs #%d` instead until its ratchet reaches 0."
                    % (short, iss, protected_issues[iss], iss),
                    None,
                    None,
                ))
        non_umbrella = [iss for iss in closing if iss not in protected_issues]
        allow_batch = claims_allow_batch or bool(BATCH_FIXES_ALLOW_RE.search(msg))
        if len(closing) > max_fixes and not allow_batch:
            sample = ", ".join("#%d" % i for i in (non_umbrella or closing)[:8])
            violations.append((
                "TOO_MANY_FIXES_PER_COMMIT",
                "Commit %s cites %d distinct issues with Fixes/Closes/Resolves (%s; max %d per commit). "
                "Keep tracks single-focused or add a `batch-fixes: allow <reason>` trailer when genuinely required."
                % (short, len(closing), sample, max_fixes),
                None,
                None,
            ))
    return violations


def lint_branch_commit_issue_closures(root, claims_path=None):
    """Inspect unmerged review-branch commits (`HEAD` not in `origin/main` or `main`).
    Passes cleanly on `origin/main` / `main` itself (`0` unmerged commits)."""
    trunk_refs = []
    for ref in ("origin/main", "main"):
        if subprocess.run(["git", "rev-parse", "--verify", "-q", ref], cwd=root, capture_output=True).returncode == 0:
            trunk_refs.append(ref)
    if not trunk_refs:
        return []
    proc = subprocess.run(
        ["git", "log", "--format=%H%x00%B%x1e", "HEAD", "--not"] + trunk_refs,
        cwd=root,
        capture_output=True,
        text=True,
    )
    if proc.returncode != 0 or not proc.stdout.strip():
        return []
    commits = []
    for rec in proc.stdout.split("\x1e"):
        rec = rec.strip()
        if not rec or "\x00" not in rec:
            continue
        sha, body = rec.split("\x00", 1)
        commits.append((sha.strip(), body))
    if not commits:
        return []
    claims_allow = False
    if claims_path and os.path.isfile(claims_path):
        try:
            claims_allow = bool(BATCH_FIXES_ALLOW_RE.search(_read_text(claims_path)))
        except OSError:
            pass
    protected = protected_umbrella_issues(root)
    return lint_commit_messages_for_issue_closures(commits, protected, claims_allow_batch=claims_allow)


def main(argv=None):
    root = os.path.abspath(argv[0]) if argv else os.getcwd()
    viols = check_all_ratchets(root)
    if viols:
        for cat, msg, path, line in viols:
            loc = "%s:%s" % (path, line) if path else "<repo>"
            sys.stderr.write("[%s] %s: %s\n" % (cat, loc, msg))
        sys.stderr.write("ratchet_checks: FAILED (%d violation(s))\n" % len(viols))
        return 1
    print("ratchet_checks: CLEAN (0 violations)")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
