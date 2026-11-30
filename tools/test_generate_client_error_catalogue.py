#!/usr/bin/env python3
"""Offline and SharedCache-verified unit tests for `tools/generate_client_error_catalogue.py`."""

from __future__ import annotations

import json
import pickle
import struct
import sys
import tempfile
import unittest
from pathlib import Path

TOOLS_DIR = Path(__file__).resolve().parent
if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))

import generate_client_error_catalogue as gen  # noqa: E402

SAMPLE_SCHEMA = """\
keyFooter:
  type: list
keyTypes: {type: string}
type: dict
valueTypes:
  optionalValueLookups: {bodyID: 1, closable: 4, suppressable: 2, titleID: 8, urlAudio: 16, urlIcon: 32}
  type: object
"""


def build_synthetic_dialogs_static(
    entries: list[tuple[str, int, int, dict[int, int | str]]],
) -> bytes:
    """Encodes a synthetic FSD `dialogs.static` buffer exercising arbitrary optional bitfields."""
    value_stream = bytearray()
    val_offsets: list[tuple[str, int]] = []

    for key, dialog_id, dialog_type, fields in entries:
        val_off = len(value_stream)
        val_offsets.append((key, val_off))
        opt_bits = 0
        for bit in fields:
            opt_bits |= bit
        set_bits = [bit for bit in gen.ORDERED_OPTIONAL_BITS if opt_bits & bit]

        payload = bytearray()
        rel_offs: list[int] = []
        for bit in set_bits:
            rel_offs.append(len(payload))
            val = fields[bit]
            if bit in (gen.BIT_BODY_ID, gen.BIT_TITLE_ID):
                payload.extend(struct.pack("<I", int(val)))
            elif bit in (gen.BIT_SUPPRESSABLE, gen.BIT_CLOSABLE):
                payload.extend(struct.pack("<B", int(val)))
            elif bit in (gen.BIT_URL_AUDIO, gen.BIT_URL_ICON):
                raw_s = str(val).encode("utf-8")
                payload.extend(struct.pack("<I", len(raw_s)))
                payload.extend(raw_s)

        value_stream.extend(struct.pack("<IBQ", dialog_id, dialog_type, opt_bits))
        for ro in rel_offs:
            value_stream.extend(struct.pack("<I", ro))
        value_stream.extend(payload)

    footer_items = bytearray()
    footer_item_rel_offs: list[int] = []
    # Reserve space for cnt (u32) + offset table (len * u32)
    header_len = 4 + 4 * len(val_offsets)
    for key, val_off in val_offsets:
        footer_item_rel_offs.append(header_len + len(footer_items))
        key_bytes = key.encode("utf-8")
        # val_off (u32), 12 padding/metadata bytes, key_len (u32), key_bytes
        footer_items.extend(struct.pack("<I", val_off))
        footer_items.extend(b"\x00" * 12)
        footer_items.extend(struct.pack("<I", len(key_bytes)))
        footer_items.extend(key_bytes)

    footer = bytearray()
    footer.extend(struct.pack("<I", len(val_offsets)))
    for item_off in footer_item_rel_offs:
        footer.extend(struct.pack("<I", item_off))
    footer.extend(footer_items)

    raw = bytearray()
    raw.extend(struct.pack("<I", len(value_stream) + len(footer)))
    raw.extend(value_stream)
    raw.extend(footer)
    raw.extend(struct.pack("<I", len(footer)))
    return bytes(raw)


class GenerateClientErrorCatalogueTests(unittest.TestCase):
    def test_placeholder_parser_handles_all_eve_syntax_and_dedupes_title_body(self) -> None:
        self.assertEqual(
            gen.parse_template_params(None, "{info}"),
            [{"name": "info", "kind": "plain"}],
        )
        self.assertEqual(
            gen.parse_template_params(
                None,
                '{[numeric]volume} {[numeric]volume -> "cargo unit", "cargo units"} needed, '
                '{[numeric]available} {[numeric]available -> "unit", "units"} free.',
            ),
            [
                {"name": "volume", "kind": "numeric"},
                {"name": "available", "kind": "numeric"},
            ],
        )
        self.assertEqual(
            gen.parse_template_params(
                None,
                "Your wallet contains only {[numeric]balance.isk}, but you require {[numeric]amount.isk}.",
            ),
            [
                {"name": "balance", "kind": "numeric"},
                {"name": "amount", "kind": "numeric"},
            ],
        )
        self.assertEqual(
            gen.parse_template_params(
                "<b>{[item]shipTypeID.name}</b>",
                "<color=0xffff0000>Cannot board</color><br>"
                "Pilot {[character]charID.name} in {[location]solarSystemID.name} "
                "at {[datetime]time, date=medium, time=short} for {[timeinterval]duration.writtenForm, from=day, to=day} "
                "({[npcOrganization]ownerID.name}, {[messageid]abilityNameID}, {[generic]owner}): "
                "needs {[item]shipTypeID.name} & {whitelist}.",
            ),
            [
                {"name": "shipTypeID", "kind": "item"},
                {"name": "charID", "kind": "character"},
                {"name": "solarSystemID", "kind": "location"},
                {"name": "time", "kind": "datetime"},
                {"name": "duration", "kind": "timeinterval"},
                {"name": "ownerID", "kind": "npcOrganization"},
                {"name": "abilityNameID", "kind": "messageid"},
                {"name": "owner", "kind": "generic"},
                {"name": "whitelist", "kind": "plain"},
            ],
        )

    def test_placeholder_parser_handles_nested_braces_escaped_braces_and_leading_dot(self) -> None:
        self.assertEqual(
            gen.parse_template_params(
                None,
                'Literal {{braces}} plus {[numeric]count -> "one {sub}", "many"} and {[numeric].expectedCost}',
            ),
            [
                {"name": "count", "kind": "numeric"},
                {"name": "sub", "kind": "plain"},
                {"name": "expectedCost", "kind": "numeric"},
            ],
        )
        self.assertEqual(
            gen.parse_template_params(
                None,
                '{[numeric]outer -> "one {sub} in {[item]shipTypeID.name} ({[numeric]inner -> \"a {deep}\", \"b {[character]sub}\"})", "none"}',
            ),
            [
                {"name": "outer", "kind": "numeric"},
                {"name": "sub", "kind": "character"},
                {"name": "shipTypeID", "kind": "item"},
                {"name": "inner", "kind": "numeric"},
                {"name": "deep", "kind": "plain"},
            ],
        )
        self.assertEqual(
            gen.parse_template_params("{header}", "{header}: {question}"),
            [
                {"name": "header", "kind": "plain"},
                {"name": "question", "kind": "plain"},
            ],
        )

    def test_fsd_optional_bitfield_decoding_all_field_combinations(self) -> None:
        raw = build_synthetic_dialogs_static(
            [
                ("PlainNoOptionals", 101, 3, {}),
                (
                    "FullOptionals",
                    202,
                    2,
                    {
                        gen.BIT_BODY_ID: 5001,
                        gen.BIT_SUPPRESSABLE: 1,
                        gen.BIT_CLOSABLE: 0,
                        gen.BIT_TITLE_ID: 5002,
                        gen.BIT_URL_AUDIO: "wise:/hello",
                        gen.BIT_URL_ICON: "res:/ui/icon.png",
                    },
                ),
                (
                    "BodyAndIconOnly",
                    303,
                    6,
                    {
                        gen.BIT_BODY_ID: 5003,
                        gen.BIT_URL_ICON: "res:/ui/warn.png",
                    },
                ),
            ]
        )
        msgs = {
            5001: "<b>{[item]shipTypeID.name}</b><br>{whitelist}",
            5002: "Title for {whitelist}",
            5003: "Only {[numeric]balance.isk}",
        }
        cat = gen.build_catalogue_from_data(raw, SAMPLE_SCHEMA, msgs)
        self.assertEqual(cat["version"], 1)
        self.assertEqual(cat["dialog_count"], 3)
        self.assertEqual(list(cat["dialogs"].keys()), ["BodyAndIconOnly", "FullOptionals", "PlainNoOptionals"])
        self.assertEqual(
            cat["dialogs"]["PlainNoOptionals"],
            {
                "dialog_id": 101,
                "dialog_type": 3,
                "body_id": None,
                "title_id": None,
                "params": [],
            },
        )
        self.assertEqual(
            cat["dialogs"]["FullOptionals"],
            {
                "dialog_id": 202,
                "dialog_type": 2,
                "body_id": 5001,
                "title_id": 5002,
                "params": [
                    {"name": "whitelist", "kind": "plain"},
                    {"name": "shipTypeID", "kind": "item"},
                ],
            },
        )
        self.assertEqual(
            cat["dialogs"]["BodyAndIconOnly"],
            {
                "dialog_id": 303,
                "dialog_type": 6,
                "body_id": 5003,
                "title_id": None,
                "params": [{"name": "balance", "kind": "numeric"}],
            },
        )

    def test_cli_write_and_check_round_trip_with_synthetic_shared_cache(self) -> None:
        raw = build_synthetic_dialogs_static(
            [
                ("NotCloseEnoughToJump", 1329, 3, {gen.BIT_BODY_ID: 259222, gen.BIT_TITLE_ID: 259221}),
            ]
        )
        msgs = {
            259221: ("Too Far Away",),
            259222: ("Please get within {maxdist} meters of the stargate to jump.",),
        }
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            sc = root / "SharedCache"
            rfi = sc / "tq" / "resfileindex.txt"
            rfi.parent.mkdir(parents=True)
            res_files = sc / "ResFiles"
            (res_files / "a").mkdir(parents=True)
            (res_files / "a" / "dialogs.static").write_bytes(raw)
            (res_files / "a" / "dialogs.schema").write_text(SAMPLE_SCHEMA, encoding="utf-8")
            with (res_files / "a" / "en_us.pickle").open("wb") as fh:
                pickle.dump(("en-us", msgs), fh, protocol=2)

            rfi.write_text(
                "\n".join(
                    [
                        "res:/staticdata/dialogs.static,a/dialogs.static,hash1,10,10",
                        "res:/staticdata/dialogs.schema,a/dialogs.schema,hash2,10,10",
                        "res:/localizationfsd/localization_fsd_en-us.pickle,a/en_us.pickle,hash3,10,10",
                    ]
                )
                + "\n",
                encoding="utf-8",
            )

            out_json = root / "out" / "cat.json"
            self.assertEqual(
                gen.main(["--write", "--shared-cache", str(sc), "--output", str(out_json)]),
                0,
            )
            self.assertEqual(
                gen.main(["--check", "--shared-cache", str(sc), "--output", str(out_json)]),
                0,
            )
            parsed = json.loads(out_json.read_text(encoding="utf-8"))
            self.assertEqual(parsed["dialog_count"], 1)
            self.assertEqual(
                parsed["dialogs"]["NotCloseEnoughToJump"]["params"],
                [{"name": "maxdist", "kind": "plain"}],
            )

            # Corrupt output file and verify --check fails non-zero
            out_json.write_text("{}", encoding="utf-8")
            self.assertNotEqual(
                gen.main(["--check", "--shared-cache", str(sc), "--output", str(out_json)]),
                0,
            )

    def test_checked_in_catalogue_matches_local_shared_cache_when_present(self) -> None:
        default_sc = gen.default_shared_cache_dir()
        try:
            gen.resolve_shared_cache_resfiles(default_sc)
        except FileNotFoundError:
            self.skipTest("Local V24 SharedCache not installed on this host")
        if not gen.DEFAULT_OUTPUT.is_file():
            self.fail(f"Missing checked-in catalogue at {gen.DEFAULT_OUTPUT}")
        self.assertEqual(gen.main(["--check"]), 0)


if __name__ == "__main__":
    unittest.main()
