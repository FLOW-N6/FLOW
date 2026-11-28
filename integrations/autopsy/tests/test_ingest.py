# Copyright the FLOW contributors. SPDX-License-Identifier: AGPL-3.0-or-later
"""Ingest module against the mocked Autopsy API."""

import io
import os
import sys
import unittest

from . import DATA, autopsy_mock

autopsy_mock.install()
sys.modules.pop("FlowN6JsonlIngest", None)
import FlowN6JsonlIngest as ingest  # noqa: E402

REC = autopsy_mock.REC


def run_module(files):
    REC.reset()
    REC.files = files
    factory = ingest.FlowN6JsonlIngestModuleFactory()
    assert factory.isDataSourceIngestModuleFactory()
    module = factory.createDataSourceIngestModule(None)
    module.startUp(autopsy_mock.FakeContext())
    return module.process(REC.data_source, autopsy_mock.FakeProgress())


class IngestTest(unittest.TestCase):
    def setUp(self):
        with io.open(os.path.join(DATA, "sample.jsonl"), "rb") as f:
            self.content = f.read()

    def test_imports_sample(self):
        export = autopsy_mock.FakeFile("/exports/flown6.jsonl", self.content)
        msgstore = autopsy_mock.FakeFile("/data/data/com.example.chat/databases/msgstore.db")
        other = autopsy_mock.FakeFile("/exports/other.jsonl", b'{"foo": 1}\n')
        result = run_module([export, msgstore, other])
        self.assertEqual(result, "OK")
        self.assertEqual(len(REC.posted), 11)
        self.assertEqual(REC.artifact_types["FLOWN6_ANDROID_COM_EXAMPLE_CHAT_MESSAGES"], "FLOW: android/com.example.chat/messages")
        self.assertEqual(len(REC.artifact_types), 7)
        first = REC.posted[0]
        self.assertEqual(first.art_type, ("ART", "FLOWN6_ANDROID_COM_EXAMPLE_CHAT_MESSAGES"))
        # Source file is in the data source → artifact is attached there, not to the JSONL file.
        self.assertIs(first.parent, msgstore)
        self.assertEqual(first.attr("FLOWN6_TIMESTAMP_DATETIME"), autopsy_mock.Long(1792504992))
        self.assertEqual(first.attr("TSK_DATETIME"), autopsy_mock.Long(1792504992))
        self.assertEqual(first.attr("FLOWN6_BODY_STRING"), "hallo")
        self.assertIs(REC.attribute_types["FLOWN6_TIMESTAMP_DATETIME"].value_type, autopsy_mock.BlackboardAttribute.TSK_BLACKBOARD_ATTRIBUTE_VALUE_TYPE.DATETIME)
        # Source files of other description files are missing → artifact on the JSONL file.
        self.assertIs(REC.posted[-1].parent, export)
        for art in REC.posted:
            for a in art.attrs:
                self.assertEqual(a.module, "FLOW JSONL Import")
        self.assertIn("11 artifacts imported from 1 FLOW JSONL file(s)", REC.messages[0][2])

    def test_bad_lines_are_logged_and_skipped(self):
        content = self.content + b"broken\n"
        run_module([autopsy_mock.FakeFile("/x/a.jsonl", content)])
        self.assertEqual(len(REC.posted), 11)
        self.assertTrue(any("a.jsonl:12" in m for _, m in REC.logs))
        self.assertIn("1 lines skipped", REC.messages[0][2])

    def test_hostile_jsonl_does_not_abort_the_module(self):
        hostile = (
            b'{"description_id":5,"data":{},"provenance":{}}\n'
            b'{"description_id":"a/b/c","ts":1e999,"data":{"n":1e999,"x":1},"fields":{"n":"integer","x":["t"]},"provenance":{"path":7}}\n'
        )
        export = autopsy_mock.FakeFile("/x/a.jsonl", hostile)
        self.assertEqual(run_module([export]), "OK")
        self.assertEqual(len(REC.posted), 1)
        self.assertIs(REC.posted[0].parent, export)
        self.assertEqual(REC.posted[0].attr("FLOWN6_X_INTEGER"), autopsy_mock.Long(1))
        self.assertIn("1 lines skipped", REC.messages[0][2])

    def test_cancel(self):
        REC.reset()
        REC.files = [autopsy_mock.FakeFile("/x/a.jsonl", self.content)]
        module = ingest.FlowN6JsonlIngestModuleFactory().createDataSourceIngestModule(None)
        ctx = autopsy_mock.FakeContext()
        module.startUp(ctx)
        REC.cancelled = True
        self.assertEqual(module.process(REC.data_source, autopsy_mock.FakeProgress()), "OK")
        self.assertEqual(REC.posted, [])


if __name__ == "__main__":
    unittest.main()
