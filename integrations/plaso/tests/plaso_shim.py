# Copyright the FLOW contributors. SPDX-License-Identifier: AGPL-3.0-or-later
"""Small stand-in for the parts of Plaso and dfDateTime that the plugin uses.

Only the interface is mimicked (names and signatures of EventData, JSONLPlugin,
JSONLParser.RegisterPlugin, ParserMediator.ProduceEventData/ProduceWarning,
PosixTimeInNanoseconds); no Plaso code. ``install()`` registers the modules in ``sys.modules``.
"""

import io
import json
import sys
import types


def _module(name, **attrs):
    m = sys.modules.get(name) or types.ModuleType(name)
    for k, v in attrs.items():
        setattr(m, k, v)
    sys.modules[name] = m
    return m


class PosixTimeInNanoseconds(object):
    def __init__(self, timestamp=None):
        self.timestamp = timestamp


class EventData(object):
    def __init__(self, data_type=None):
        self.data_type = data_type


class JSONLPlugin(object):
    NAME = "jsonl_plugin"

    def _GetJSONValue(self, json_dict, name, default_value=None):
        value = json_dict.get(name, default_value)
        return default_value if value == "" else value

    def Process(self, parser_mediator, file_object=None, **kwargs):
        """Like Plaso: line by line, JSON objects to _ParseRecord, errors as warnings."""
        text = io.TextIOWrapper(file_object, encoding="utf-8")
        for number, line in enumerate(text, 1):
            line = line.strip()
            if not line:
                continue
            try:
                json_dict = json.loads(line)
            except ValueError:
                parser_mediator.ProduceWarning("unable to parse log line: %d" % number)
                continue
            if not isinstance(json_dict, dict):
                parser_mediator.ProduceWarning("unable to parse log line: %d" % number)
                continue
            self._ParseRecord(parser_mediator, json_dict)


class JSONLParser(object):
    plugins = {}

    @classmethod
    def RegisterPlugin(cls, plugin_class):
        cls.plugins[plugin_class.NAME] = plugin_class


class ParserMediator(object):
    def __init__(self):
        self.event_data = []
        self.warnings = []

    def ProduceEventData(self, event_data, corrupted=False, recovered=False):
        self.event_data.append(event_data)

    def ProduceWarning(self, message):
        self.warnings.append(message)


def install():
    _module("dfdatetime")
    _module("dfdatetime.posix_time", PosixTimeInNanoseconds=PosixTimeInNanoseconds)
    _module("plaso")
    _module("plaso.containers")
    _module("plaso.containers.events", EventData=EventData)
    _module("plaso.parsers")
    _module("plaso.parsers.jsonl_parser", JSONLParser=JSONLParser)
    _module("plaso.parsers.jsonl_plugins")
    _module("plaso.parsers.jsonl_plugins.interface", JSONLPlugin=JSONLPlugin)
    sys.modules["plaso.containers"].events = sys.modules["plaso.containers.events"]
    sys.modules["plaso.parsers"].jsonl_parser = sys.modules["plaso.parsers.jsonl_parser"]
    sys.modules["plaso.parsers.jsonl_plugins"].interface = sys.modules["plaso.parsers.jsonl_plugins.interface"]
    sys.modules["dfdatetime"].posix_time = sys.modules["dfdatetime.posix_time"]
