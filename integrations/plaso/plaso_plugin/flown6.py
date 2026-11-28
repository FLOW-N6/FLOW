# -*- coding: utf-8 -*-
# Copyright the FLOW contributors. SPDX-License-Identifier: AGPL-3.0-or-later
"""Plaso JSON-L parser plugin for FLOW exports (`flowN6 export --format jsonl`).

Written against Plaso's public JSON-L plugin interface (plaso/parsers/jsonl_plugins/interface.py,
Apache-2.0); no Plaso code is copied. Install: copy this file to
``plaso/parsers/jsonl_plugins/flown6.py``, import it in ``jsonl_plugins/__init__.py`` and add
``timeliner.yaml``/``formatters.yaml`` from this directory (see README.md).

One event data container is produced per datetime field listed in the line's ``timeline``
(the description's ``views.timeline``, first = primary time); without timeline values, the
primary ``ts`` is used; without any time a single place-holder event is produced. Plaso's
timeliner maps data types statically, so the data type is the fixed ``flown6:artifact`` and
the description id travels in the ``description_id`` attribute (shown in the message).
"""

import calendar
import json
import re

from dfdatetime import posix_time as dfdatetime_posix_time

from plaso.containers import events
from plaso.parsers import jsonl_parser
from plaso.parsers.jsonl_plugins import interface

_ISO = re.compile(r"^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2}):(\d{2})(?:\.(\d{1,9}))?(Z|[+-]\d{2}:\d{2})$")


def iso_to_ns(text):
    """ISO 8601 with zone, as written by FLOW (``2026-10-20T14:03:12.5Z``) → POSIX ns, else None."""
    if not isinstance(text, str):
        return None
    m = _ISO.match(text)
    if not m:
        return None
    y, mo, d, h, mi, s = (int(x) for x in m.groups()[:6])
    if not (1 <= mo <= 12 and 1 <= d <= 31 and h <= 23 and mi <= 59 and s <= 60):
        return None
    try:
        secs = calendar.timegm((y, mo, d, h, mi, s, 0, 0, 0))
    except (ValueError, OverflowError):
        return None
    zone = m.group(8)
    if zone != "Z":
        sign = -1 if zone[0] == "-" else 1
        secs -= sign * (int(zone[1:3]) * 3600 + int(zone[4:6]) * 60)
    frac = (m.group(7) or "").ljust(9, "0")
    return secs * 1_000_000_000 + int(frac or 0)


_INT64_MIN = -(2 ** 63)
_INT64_MAX = 2 ** 63 - 1


def _text(value):
    """Event attributes must be scalars: strings stay, other JSON values become JSON text."""
    if value is None or isinstance(value, str):
        return value
    return json.dumps(value, ensure_ascii=False, sort_keys=True)


def _int64(value):
    """An integer within the signed 64-bit range (not bool), else None."""
    if isinstance(value, bool) or not isinstance(value, int):
        return None
    return value if _INT64_MIN <= value <= _INT64_MAX else None


class FlowN6ArtifactEventData(events.EventData):
    """FLOW artifact event data.

    Attributes:
      artifact_id (int): artifact id in the FLOW case file.
      artifact_time (dfdatetime.DateTimeValues): value of the datetime field ``time_field``.
      data (str): all typed fields of the artifact as JSON.
      description_id (str): FLOW description file, e.g. android/com.example.chat/messages.
      description_status (str): seed, tested, verified or draft.
      error (str): conversion error of the artifact, if any.
      source_path (str): path of the source file in the image.
      source_ref (str): row/key/offset within the source file.
      source_sha256 (str): SHA-256 of the source file.
      time_field (str): name of the datetime field (``ts`` = primary time).
    """

    DATA_TYPE = "flown6:artifact"

    def __init__(self):
        super().__init__(data_type=self.DATA_TYPE)
        self.artifact_id = None
        self.artifact_time = None
        self.data = None
        self.description_id = None
        self.description_status = None
        self.error = None
        self.source_path = None
        self.source_ref = None
        self.source_sha256 = None
        self.time_field = None


class FlowN6JSONLPlugin(interface.JSONLPlugin):
    """JSON-L parser plugin for FLOW JSONL exports."""

    NAME = "flown6"
    DATA_FORMAT = "FLOW artifact export (JSONL)"

    def _EventData(self, json_dict):
        # The export is untrusted input (any JSON-L file in the image may look like one): keep
        # every attribute a scalar of the documented type.
        provenance = self._GetJSONValue(json_dict, "provenance")
        if not isinstance(provenance, dict):
            provenance = {}
        event_data = FlowN6ArtifactEventData()
        event_data.artifact_id = _int64(self._GetJSONValue(json_dict, "id"))
        event_data.description_id = _text(self._GetJSONValue(json_dict, "description_id"))
        event_data.description_status = _text(provenance.get("description_status"))
        event_data.error = _text(self._GetJSONValue(json_dict, "error"))
        event_data.source_path = _text(provenance.get("path"))
        event_data.source_ref = _text(provenance.get("source_ref"))
        event_data.source_sha256 = _text(provenance.get("sha256"))
        event_data.data = json.dumps(json_dict.get("data"), ensure_ascii=False, sort_keys=True)
        return event_data

    def _ParseRecord(self, parser_mediator, json_dict):
        data = json_dict.get("data")
        if not isinstance(data, dict):
            data = {}
        times = []
        timeline = json_dict.get("timeline")
        if not isinstance(timeline, list):
            timeline = []
        for field in timeline:
            if not isinstance(field, str):
                continue
            ns = iso_to_ns(data.get(field))
            if ns is not None:
                times.append((field, ns))
            elif data.get(field) is not None:
                parser_mediator.ProduceWarning(
                    f"artifact {json_dict.get('id')}: unparsable datetime in field {field}"
                )
        if not times and _int64(json_dict.get("ts")) is not None:
            times.append(("ts", json_dict["ts"]))
        if not times:
            parser_mediator.ProduceEventData(self._EventData(json_dict))
            return
        for field, ns in times:
            event_data = self._EventData(json_dict)
            event_data.time_field = field
            event_data.artifact_time = dfdatetime_posix_time.PosixTimeInNanoseconds(timestamp=ns)
            parser_mediator.ProduceEventData(event_data)

    def CheckRequiredFormat(self, json_dict):
        provenance = json_dict.get("provenance")
        return (
            isinstance(json_dict.get("description_id"), str)
            and "data" in json_dict
            and isinstance(provenance, dict)
            and "source_ref" in provenance
        )


jsonl_parser.JSONLParser.RegisterPlugin(FlowN6JSONLPlugin)
