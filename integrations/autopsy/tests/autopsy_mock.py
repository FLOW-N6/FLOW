# -*- coding: utf-8 -*-
# Copyright the FLOW contributors. SPDX-License-Identifier: AGPL-3.0-or-later
"""Minimal stand-in for the Java/Autopsy API for tests under CPython.

Mimics only what FlowN6JsonlIngest.py uses and records all calls. Registered in ``sys.modules``
before the module is imported (``install()``).
"""

import sys
import types


class Recorder(object):
    def __init__(self):
        self.reset()

    def reset(self):
        self.artifact_types = {}
        self.attribute_types = {}
        self.posted = []
        self.messages = []
        self.logs = []
        self.files = []
        self.data_source = object()
        self.cancelled = False


REC = Recorder()


def _module(name, **attrs):
    m = types.ModuleType(name)
    for k, v in attrs.items():
        setattr(m, k, v)
    sys.modules[name] = m
    return m


# --- java.* -----------------------------------------------------------------------------------


class ArrayList(list):
    def add(self, x):
        self.append(x)

    def size(self):
        return len(self)


class _Boxed(object):
    def __init__(self, value):
        self.value = value

    def __eq__(self, other):
        return type(self) is type(other) and self.value == other.value

    def __repr__(self):
        return "%s(%r)" % (type(self).__name__, self.value)


class Long(_Boxed):
    pass


class Integer(_Boxed):
    pass


class Double(_Boxed):
    pass


class Level(object):
    INFO = "INFO"
    WARNING = "WARNING"
    SEVERE = "SEVERE"


class InputStreamReader(object):
    def __init__(self, stream, charset):
        assert charset == "UTF-8"
        self.stream = stream


class BufferedReader(object):
    def __init__(self, reader):
        self._lines = reader.stream.file.content.decode("utf-8").splitlines()
        self.closed = False

    def readLine(self):
        return self._lines.pop(0) if self._lines else None

    def close(self):
        self.closed = True


# --- org.sleuthkit.datamodel ------------------------------------------------------------------


class ReadContentInputStream(object):
    def __init__(self, abstract_file):
        self.file = abstract_file


class _Enum(object):
    def __init__(self, name):
        self.name = name

    def __repr__(self):
        return self.name


class _ValueTypes(object):
    pass


for _n in ("STRING", "LONG", "INTEGER", "DOUBLE", "DATETIME", "JSON", "BYTE"):
    setattr(_ValueTypes, _n, _Enum(_n))


class _AttributeTypes(object):
    TSK_DATETIME = _Enum("TSK_DATETIME")


class AttributeType(object):
    def __init__(self, name, value_type, display):
        self.name = name
        self.value_type = value_type
        self.display = display


class BlackboardAttribute(object):
    TSK_BLACKBOARD_ATTRIBUTE_VALUE_TYPE = _ValueTypes
    ATTRIBUTE_TYPE = _AttributeTypes

    @staticmethod
    def Type(standard):
        return AttributeType(standard.name, _ValueTypes.DATETIME, "Date/Time")

    def __init__(self, attr_type, module, value):
        self.attr_type = attr_type
        self.module = module
        self.value = value


class _Category(object):
    DATA_ARTIFACT = _Enum("DATA_ARTIFACT")
    ANALYSIS_RESULT = _Enum("ANALYSIS_RESULT")


class BlackboardArtifact(object):
    Category = _Category

    def __init__(self, art_type, attrs, parent):
        self.art_type = art_type
        self.attrs = list(attrs)
        self.parent = parent

    def attr(self, name):
        for a in self.attrs:
            if a.attr_type.name == name:
                return a.value
        return None


class FakeFile(object):
    def __init__(self, path, content=b""):
        self.path = path
        self.content = content

    def getName(self):
        return self.path.rsplit("/", 1)[-1]

    def getParentPath(self):
        return self.path.rsplit("/", 1)[0] + "/"

    def isDir(self):
        return False

    def newDataArtifact(self, art_type, attrs):
        return BlackboardArtifact(art_type, attrs, self)


class FakeBlackboard(object):
    def getOrAddArtifactType(self, name, display, category):
        assert category is _Category.DATA_ARTIFACT
        REC.artifact_types.setdefault(name, display)
        return ("ART", name)

    def getOrAddAttributeType(self, name, value_type, display):
        prev = REC.attribute_types.get(name)
        assert prev is None or prev.value_type is value_type, "attribute type with a different value type: " + name
        REC.attribute_types[name] = AttributeType(name, value_type, display)
        return REC.attribute_types[name]

    def postArtifacts(self, artifacts, module, job_id):
        REC.posted.extend(artifacts)


class FakeFileManager(object):
    def findFiles(self, data_source, name, parent=None):
        assert data_source is REC.data_source
        if name.startswith("%"):
            suffix = name[1:]
            return [f for f in REC.files if f.getName().endswith(suffix)]
        return [f for f in REC.files if f.getName() == name and (parent is None or parent in f.getParentPath())]


class _Services(object):
    def getFileManager(self):
        return FakeFileManager()


class _SleuthkitCase(object):
    def getBlackboard(self):
        return FakeBlackboard()


class _Case(object):
    def getSleuthkitCase(self):
        return _SleuthkitCase()

    def getServices(self):
        return _Services()


class Case(object):
    @staticmethod
    def getCurrentCase():
        return _Case()


# --- org.sleuthkit.autopsy.ingest / coreutils -------------------------------------------------


class IngestModuleFactoryAdapter(object):
    pass


class DataSourceIngestModule(object):
    pass


class _ProcessResult(object):
    OK = "OK"
    ERROR = "ERROR"


class IngestModule(object):
    ProcessResult = _ProcessResult


class _MessageType(object):
    DATA = "DATA"
    INFO = "INFO"


class IngestMessage(object):
    MessageType = _MessageType

    @staticmethod
    def createMessage(kind, module, text):
        return (kind, module, text)


class _IngestServices(object):
    def postMessage(self, msg):
        REC.messages.append(msg)


class IngestServices(object):
    @staticmethod
    def getInstance():
        return _IngestServices()


class _Logger(object):
    def logp(self, level, cls, method, msg):
        REC.logs.append((level, msg))


class Logger(object):
    @staticmethod
    def getLogger(name):
        return _Logger()


class FakeContext(object):
    def getJobId(self):
        return 7

    def dataSourceIngestIsCancelled(self):
        return REC.cancelled


class FakeProgress(object):
    def switchToIndeterminate(self):
        pass


def install():
    _module("java")
    _module("java.io", BufferedReader=BufferedReader, InputStreamReader=InputStreamReader)
    _module("java.util", ArrayList=ArrayList)
    _module("java.util.logging", Level=Level)
    _module("java.lang", Long=Long, Integer=Integer, Double=Double)
    _module("org")
    _module("org.sleuthkit")
    _module("org.sleuthkit.autopsy")
    _module("org.sleuthkit.autopsy.casemodule", Case=Case)
    _module("org.sleuthkit.autopsy.coreutils", Logger=Logger)
    _module(
        "org.sleuthkit.autopsy.ingest",
        DataSourceIngestModule=DataSourceIngestModule,
        IngestMessage=IngestMessage,
        IngestModule=IngestModule,
        IngestModuleFactoryAdapter=IngestModuleFactoryAdapter,
        IngestServices=IngestServices,
    )
    _module(
        "org.sleuthkit.datamodel",
        BlackboardArtifact=BlackboardArtifact,
        BlackboardAttribute=BlackboardAttribute,
        ReadContentInputStream=ReadContentInputStream,
    )
