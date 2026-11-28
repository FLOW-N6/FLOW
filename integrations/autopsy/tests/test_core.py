# Copyright the FLOW contributors. SPDX-License-Identifier: AGPL-3.0-or-later
import io
import os
import unittest

from . import DATA

import flown6_jsonl as w


def sample():
    with io.open(os.path.join(DATA, "sample.jsonl"), encoding="utf-8") as f:
        return w.parse_lines(f.readlines())


class CoreTest(unittest.TestCase):
    def test_names(self):
        self.assertEqual(w.artifact_type_name("android/com.example.chat/messages"), "FLOWN6_ANDROID_COM_EXAMPLE_CHAT_MESSAGES")
        self.assertEqual(w.artifact_display_name("ios/x/y"), "FLOW: ios/x/y")
        self.assertEqual(w.attribute_type_name("timestamp", "datetime"), "FLOWN6_TIMESTAMP_DATETIME")
        self.assertEqual(w.attribute_type_name("media", "media_ref"), "FLOWN6_MEDIA_MEDIA_REF")

    def test_iso(self):
        self.assertEqual(w.iso_to_epoch_seconds("2026-10-20T14:03:12Z"), 1792504992)
        self.assertEqual(w.iso_to_epoch_seconds("2026-10-20T14:05:12.500Z"), 1792505112)
        self.assertEqual(w.iso_to_epoch_seconds("2026-10-20T16:03:12+02:00"), 1792504992)
        self.assertIsNone(w.iso_to_epoch_seconds("2026-10-20 14:03"))
        self.assertIsNone(w.iso_to_epoch_seconds(12))
        self.assertEqual(w.ns_to_epoch_seconds(1792505112500000000), 1792505112)
        self.assertIsNone(w.ns_to_epoch_seconds(None))

    def test_parse_lines_reports_bad_lines(self):
        recs, errs = w.parse_lines(['{"description_id":"a","data":{},"provenance":{}}', "", "nope", '{"x":1}'])
        self.assertEqual(len(recs), 1)
        self.assertEqual([n for n, _ in errs], [3, 4])

    def test_sample_attributes_typed(self):
        recs, errs = sample()
        self.assertEqual(errs, [])
        self.assertEqual(len(recs), 11)
        attrs = {a["type"]: a for a in w.attributes(recs[0])}
        self.assertEqual(attrs["FLOWN6_TIMESTAMP_DATETIME"]["value_type"], "DATETIME")
        self.assertEqual(attrs["FLOWN6_TIMESTAMP_DATETIME"]["value"], 1792504992)
        self.assertEqual(attrs["FLOWN6_BODY_STRING"]["value"], "hallo")
        self.assertNotIn("FLOWN6_MEDIA_MEDIA_REF", attrs)  # null → no attribute
        self.assertEqual(attrs["FLOWN6_SOURCE_PATH"]["value"], "data/data/com.example.chat/databases/msgstore.db")
        self.assertEqual(attrs["FLOWN6_SOURCE_REF"]["value"], "rowid:101")
        self.assertEqual(attrs["FLOWN6_DESCRIPTION_STATUS"]["value"], "tested")
        self.assertTrue(attrs["TSK_DATETIME"]["standard"])
        self.assertEqual(attrs["TSK_DATETIME"]["value"], 1792504992)
        self.assertNotIn("FLOWN6_ERROR", attrs)

    def test_all_field_types(self):
        recs, _ = sample()
        by_type = {}
        for r in recs:
            for field, ftype in r["fields"].items():
                for a in w.attributes(r):
                    if a["type"] == w.attribute_type_name(field, ftype):
                        by_type.setdefault(ftype, a)
        self.assertEqual(sorted(by_type), ["blob", "boolean", "datetime", "float", "integer", "json", "media_ref", "string"])
        self.assertEqual(by_type["boolean"]["value_type"], "INTEGER")
        self.assertIn(by_type["boolean"]["value"], (0, 1))
        self.assertIsInstance(by_type["float"]["value"], float)
        self.assertEqual(by_type["integer"]["value_type"], "LONG")
        self.assertIn('"sha256"', by_type["blob"]["value"])
        self.assertTrue(by_type["json"]["value"][:1] in ("[", "{"))

    def test_convert_rejects_mismatches(self):
        self.assertIsNone(w.convert_value("integer", "x"))
        self.assertIsNone(w.convert_value("integer", True))
        self.assertIsNone(w.convert_value("boolean", 5))
        self.assertIsNone(w.convert_value("datetime", "yesterday"))
        self.assertEqual(w.convert_value("string", 5), "5")

    def test_hostile_lines_do_not_raise(self):
        # Lines with matching keys but wrong types are not FLOW lines.
        recs, errs = w.parse_lines([
            '{"description_id":5,"data":{},"provenance":{}}',
            '{"description_id":["a"],"data":{},"provenance":{}}',
            '{"description_id":"","data":{},"provenance":{}}',
            "[" * 100000,
        ])
        self.assertEqual(recs, [])
        self.assertEqual([n for n, _ in errs], [1, 2, 3, 4])
        # Infinity, too-large numbers and broken `fields` yield no attribute instead of an exception.
        line = (
            '{"description_id":"a/b/c","ts":1e999,"provenance":{"path":7},'
            '"data":{"n":1e999,"big":123456789012345678901234567890,"f":1e999,"x":1,"y":2},'
            '"fields":{"n":"integer","big":"integer","f":"float","x":{"t":1},"y":5}}'
        )
        recs, errs = w.parse_lines([line])
        self.assertEqual(errs, [])
        attrs = {a["type"]: a for a in w.attributes(recs[0])}
        self.assertNotIn("FLOWN6_N_INTEGER", attrs)
        self.assertNotIn("FLOWN6_BIG_INTEGER", attrs)
        self.assertNotIn("TSK_DATETIME", attrs)
        self.assertEqual(attrs["FLOWN6_X_INTEGER"]["value"], 1)  # type guessed from the value
        self.assertEqual(attrs["FLOWN6_Y_INTEGER"]["value"], 2)
        for fields in ('["x"]', '"x"', "7"):
            recs, _ = w.parse_lines(['{"description_id":"a","data":{"x":1},"provenance":{},"fields":%s}' % fields])
            self.assertEqual([a["type"] for a in w.attributes(recs[0])][0], "FLOWN6_X_INTEGER")
        self.assertIsNone(w.convert_value("float", 10 ** 400))
        self.assertIsNone(w.ns_to_epoch_seconds(float("inf")))
        self.assertIsNone(w.ns_to_epoch_seconds(2 ** 64))


if __name__ == "__main__":
    unittest.main()
