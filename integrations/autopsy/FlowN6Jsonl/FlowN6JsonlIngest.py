# -*- coding: utf-8 -*-
# Copyright the FLOW contributors. SPDX-License-Identifier: AGPL-3.0-or-later
"""Autopsy ingest module (Jython 2.7, Autopsy Python module API): reads FLOW JSONL exports
(`flowN6 export --format jsonl`) from the data source and creates blackboard artifacts.

Written independently against the public Autopsy API (data source ingest module,
`Blackboard.getOrAddArtifactType`/`getOrAddAttributeType`, `AbstractFile.newDataArtifact`,
`Blackboard.postArtifacts`); no code taken from Autopsy. The mapping lives in
`flown6_jsonl.py`.

Flow per data source:
1. find all `*.jsonl` files whose first line is a FLOW JSONL line
2. one data artifact `FLOWN6_<DESCRIPTION_ID>` per line, with one attribute per field
3. the artifact is attached to the source file from `provenance.path` if it is in the same data source
   (e.g. because the image is in the case too), otherwise to the JSONL file itself
"""

from __future__ import absolute_import, division, print_function, unicode_literals

import os
import sys

# Autopsy does not always put the module directory on sys.path.
_HERE = os.path.dirname(os.path.abspath(__file__))
if _HERE not in sys.path:
    sys.path.insert(0, _HERE)

import flown6_jsonl  # noqa: E402

from java.io import BufferedReader, InputStreamReader  # noqa: E402
from java.util import ArrayList  # noqa: E402
from java.util.logging import Level  # noqa: E402
from org.sleuthkit.autopsy.casemodule import Case  # noqa: E402
from org.sleuthkit.autopsy.coreutils import Logger  # noqa: E402
from org.sleuthkit.autopsy.ingest import (  # noqa: E402
    DataSourceIngestModule,
    IngestMessage,
    IngestModule,
    IngestModuleFactoryAdapter,
    IngestServices,
)
from org.sleuthkit.datamodel import BlackboardArtifact, BlackboardAttribute, ReadContentInputStream  # noqa: E402


class FlowN6JsonlIngestModuleFactory(IngestModuleFactoryAdapter):
    moduleName = flown6_jsonl.MODULE_NAME

    def getModuleDisplayName(self):
        return self.moduleName

    def getModuleDescription(self):
        return "Imports artifacts from FLOW JSONL exports (flowN6 export --format jsonl) as blackboard artifacts."

    def getModuleVersionNumber(self):
        return flown6_jsonl.MODULE_VERSION

    def isDataSourceIngestModuleFactory(self):
        return True

    def createDataSourceIngestModule(self, ingestOptions):
        return FlowN6JsonlIngestModule()


class FlowN6JsonlIngestModule(DataSourceIngestModule):
    _logger = Logger.getLogger(flown6_jsonl.MODULE_NAME)

    def log(self, level, msg):
        self._logger.logp(level, self.__class__.__name__, "process", msg)

    def __init__(self):
        self.context = None
        self._artifact_types = {}
        self._attribute_types = {}

    def startUp(self, context):
        self.context = context

    def _value_type(self, name):
        return getattr(BlackboardAttribute.TSK_BLACKBOARD_ATTRIBUTE_VALUE_TYPE, name)

    def _artifact_type(self, blackboard, description_id):
        name = flown6_jsonl.artifact_type_name(description_id)
        if name not in self._artifact_types:
            self._artifact_types[name] = blackboard.getOrAddArtifactType(
                name, flown6_jsonl.artifact_display_name(description_id), BlackboardArtifact.Category.DATA_ARTIFACT
            )
        return self._artifact_types[name]

    def _attribute_type(self, blackboard, spec):
        name = spec["type"]
        if name not in self._attribute_types:
            if spec["standard"]:
                attr_type = BlackboardAttribute.Type(getattr(BlackboardAttribute.ATTRIBUTE_TYPE, name))
            else:
                attr_type = blackboard.getOrAddAttributeType(name, self._value_type(spec["value_type"]), spec["display"])
            self._attribute_types[name] = attr_type
        return self._attribute_types[name]

    def _make_attribute(self, attr_type, spec):
        value = spec["value"]
        vt = spec["value_type"]
        if vt in ("DATETIME", "LONG"):
            from java.lang import Long

            value = Long(value)
        elif vt == "INTEGER":
            from java.lang import Integer

            value = Integer(value)
        elif vt == "DOUBLE":
            from java.lang import Double

            value = Double(value)
        return BlackboardAttribute(attr_type, flown6_jsonl.MODULE_NAME, value)

    def _read_lines(self, abstract_file):
        reader = BufferedReader(InputStreamReader(ReadContentInputStream(abstract_file), "UTF-8"))
        try:
            while True:
                line = reader.readLine()
                if line is None:
                    break
                yield line
        finally:
            reader.close()

    def _target_file(self, file_manager, data_source, rec, fallback, cache):
        path = (rec.get("provenance") or {}).get("path")
        if not path or not hasattr(path, "rsplit"):
            return fallback
        if path in cache:
            return cache[path] or fallback
        name = path.rsplit("/", 1)[-1]
        parent = path.rsplit("/", 1)[0] if "/" in path else ""
        found = None
        for f in file_manager.findFiles(data_source, name, parent):
            unique = "%s%s" % (f.getParentPath() or "", f.getName())
            if unique.rstrip("/").endswith("/" + path) or unique.lstrip("/") == path:
                found = f
                break
        cache[path] = found
        return found or fallback

    def process(self, dataSource, progressBar):
        progressBar.switchToIndeterminate()
        case = Case.getCurrentCase()
        blackboard = case.getSleuthkitCase().getBlackboard()
        file_manager = case.getServices().getFileManager()
        candidates = [f for f in file_manager.findFiles(dataSource, "%.jsonl") if not f.isDir()]
        job_id = self.context.getJobId() if self.context is not None else None
        total = 0
        bad = 0
        files = 0
        for jsonl_file in candidates:
            if self.context is not None and self.context.dataSourceIngestIsCancelled():
                return IngestModule.ProcessResult.OK
            records, errors = flown6_jsonl.parse_lines(self._read_lines(jsonl_file))
            if not records:
                continue
            files += 1
            bad += len(errors)
            for number, reason in errors[:20]:
                self.log(Level.WARNING, "%s:%d: %s" % (jsonl_file.getName(), number, reason))
            cache = {}
            batch = ArrayList()
            for rec in records:
                art_type = self._artifact_type(blackboard, rec["description_id"])
                attrs = ArrayList()
                for spec in flown6_jsonl.attributes(rec):
                    attrs.add(self._make_attribute(self._attribute_type(blackboard, spec), spec))
                target = self._target_file(file_manager, dataSource, rec, jsonl_file, cache)
                batch.add(target.newDataArtifact(art_type, attrs))
                total += 1
                if batch.size() >= 1000:
                    blackboard.postArtifacts(batch, flown6_jsonl.MODULE_NAME, job_id)
                    batch = ArrayList()
            if batch.size() > 0:
                blackboard.postArtifacts(batch, flown6_jsonl.MODULE_NAME, job_id)
        text = "%d artifacts imported from %d FLOW JSONL file(s), %d lines skipped" % (total, files, bad)
        IngestServices.getInstance().postMessage(
            IngestMessage.createMessage(IngestMessage.MessageType.DATA, flown6_jsonl.MODULE_NAME, text)
        )
        return IngestModule.ProcessResult.OK
