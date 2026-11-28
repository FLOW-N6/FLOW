# Copyright the FLOW contributors. SPDX-License-Identifier: AGPL-3.0-or-later
import io
import json
import os
import sys
import unittest

from . import DATA, plaso_shim

plaso_shim.install()
sys.modules.pop("flown6", None)
import flown6  # noqa: E402


def parse(content):
    mediator = plaso_shim.ParserMediator()
    plugin = flown6.FlowN6JSONLPlugin()
    plugin.Process(mediator, file_object=io.BytesIO(content))
    return mediator


class PluginTest(unittest.TestCase):
    def setUp(self):
        with open(os.path.join(DATA, "sample.jsonl"), "rb") as f:
            self.content = f.read()
        self.lines = [json.loads(l) for l in self.content.decode("utf-8").splitlines() if l.strip()]

    def test_registered(self):
        self.assertIs(plaso_shim.JSONLParser.plugins["flown6"], flown6.FlowN6JSONLPlugin)

    def test_check_required_format(self):
        p = flown6.FlowN6JSONLPlugin()
        self.assertTrue(p.CheckRequiredFormat(self.lines[0]))
        self.assertFalse(p.CheckRequiredFormat({"timeStamp": "x", "type": "access"}))
        self.assertFalse(p.CheckRequiredFormat({"description_id": "a", "data": {}}))

    def test_iso_to_ns(self):
        self.assertEqual(flown6.iso_to_ns("2026-10-20T14:05:12.500Z"), 1792505112500000000)
        self.assertEqual(flown6.iso_to_ns("2026-10-20T16:03:12+02:00"), 1792504992000000000)
        self.assertIsNone(flown6.iso_to_ns("gestern"))

    def test_events_per_timeline_field(self):
        m = parse(self.content)
        self.assertEqual(m.warnings, [])
        by_desc = {}
        for e in m.event_data:
            self.assertEqual(e.data_type, "flown6:artifact")
            by_desc.setdefault(e.description_id, []).append(e)
        chat = by_desc["android/com.example.chat/messages"]
        self.assertEqual(len(chat), 5)
        self.assertEqual(chat[2].time_field, "timestamp")
        self.assertEqual(chat[2].artifact_time.timestamp, 1792505112500000000)
        self.assertEqual(chat[0].source_path, "data/data/com.example.chat/databases/msgstore.db")
        self.assertEqual(chat[0].source_ref, "rowid:101")
        self.assertEqual(json.loads(chat[0].data)["body"], "hallo")
        # timeline [start, end] → two events; `created` is not in the timeline.
        kc = by_desc["macos/com.apple.knowledge-agent/events"]
        self.assertEqual(sorted(e.time_field for e in kc), ["end", "start"])
        # without timeline and without ts → exactly one placeholder without time
        acc = by_desc["android/android/accounts_ce"]
        self.assertEqual(len(acc), 1)
        self.assertIsNone(acc[0].artifact_time)

    def test_ts_fallback_and_bad_lines(self):
        rec = dict(self.lines[0])
        rec["timeline"] = []
        content = (json.dumps(rec) + "\nkaputt\n").encode("utf-8")
        m = parse(content)
        self.assertEqual(len(m.event_data), 1)
        self.assertEqual(m.event_data[0].time_field, "ts")
        self.assertEqual(m.event_data[0].artifact_time.timestamp, rec["ts"])
        self.assertEqual(len(m.warnings), 1)

    def test_unparsable_time_warns(self):
        rec = dict(self.lines[0])
        rec["data"] = dict(rec["data"], timestamp="irgendwann")
        m = parse(json.dumps(rec).encode("utf-8"))
        self.assertEqual(len(m.warnings), 1)
        self.assertEqual(m.event_data[0].time_field, "ts")

    def test_hostile_lines_do_not_raise(self):
        base = {"description_id": "a/b/c", "data": {"t": "2026-10-20T14:03:12Z"}, "provenance": {"source_ref": "x"}}
        lines = [
            dict(base, timeline=5),
            dict(base, timeline=[["t"], {"a": 1}, 7]),
            dict(base, timeline="t", ts=True),
            dict(base, ts=2 ** 80),
            dict(base, id={"x": 1}, error=["e"], provenance={"source_ref": {"a": 1}, "path": 7}),
        ]
        m = parse("\n".join(json.dumps(l) for l in lines).encode("utf-8"))
        self.assertEqual(len(m.event_data), 5)
        for e in m.event_data:
            self.assertIsNone(e.artifact_time)  # no usable time → placeholder
            self.assertIsNone(e.artifact_id)
            for name in ("description_id", "description_status", "error", "source_path", "source_ref", "source_sha256"):
                self.assertIsInstance(getattr(e, name), (str, type(None)), name)
        self.assertEqual(m.event_data[4].source_ref, '{"a": 1}')
        self.assertEqual(m.event_data[4].source_path, "7")


if __name__ == "__main__":
    unittest.main()
