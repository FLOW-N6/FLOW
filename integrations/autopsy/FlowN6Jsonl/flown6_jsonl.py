# -*- coding: utf-8 -*-
# Copyright the FLOW contributors. SPDX-License-Identifier: AGPL-3.0-or-later
"""Pure logic of the Autopsy ingest module: reads the JSONL export of `flowN6 export --format jsonl`
and describes which blackboard artifacts and attributes it turns into.

No dependency on Autopsy or Java, so that it runs the same under Jython 2.7 (Autopsy) and CPython 3
(tests). Hence: no f-strings, no type annotations, standard library only.

Mapping:

* one artifact type per description file: ``FLOWN6_<DESCRIPTION_ID>`` (upper case, everything
  except A-Z0-9 becomes ``_``), display name ``FLOW: <description_id>``
* one attribute per field, type from ``fields`` of the JSONL line:

  ===========  ==================  ==========================================
  Field type   Autopsy value type  Value
  ===========  ==================  ==========================================
  string       STRING              text
  integer      LONG                number
  float        DOUBLE              number
  boolean      INTEGER             0/1
  datetime     DATETIME            Unix seconds (UTC)
  blob         STRING              JSON ``{"len", "sha256"}``
  media_ref    STRING              path (or JSON for embedded bytes)
  json         STRING              JSON text
  ===========  ==================  ==========================================

  Attribute types are global in Autopsy; the name therefore contains the value type
  (``FLOWN6_TIMESTAMP_DATETIME``) so that same-named fields of different types do not
  collide.
* Provenance as separate attributes (source path, SHA-256, MD5, source_ref, description file,
  version, status, engine and catalog version, conversion error) and ``ts`` additionally as the
  standard attribute ``TSK_DATETIME`` so that the Autopsy timeline shows the artifact.
"""

from __future__ import absolute_import, division, print_function, unicode_literals

import calendar
import json
import re

MODULE_NAME = "FLOW JSONL Import"
MODULE_VERSION = "0.1.0"

# Field type → Autopsy value type (names from TSK_BLACKBOARD_ATTRIBUTE_VALUE_TYPE)
VALUE_TYPES = {
    "string": "STRING",
    "integer": "LONG",
    "float": "DOUBLE",
    "boolean": "INTEGER",
    "datetime": "DATETIME",
    "blob": "STRING",
    "media_ref": "STRING",
    "json": "STRING",
}

# Provenance attributes: (attribute type, display name, path in the JSONL line)
PROVENANCE_ATTRIBUTES = [
    ("FLOWN6_DESCRIPTION_ID", "FLOW description", ("description_id",)),
    ("FLOWN6_DESCRIPTION_VERSION", "FLOW description version", ("provenance", "description_version")),
    ("FLOWN6_DESCRIPTION_STATUS", "FLOW description status", ("provenance", "description_status")),
    ("FLOWN6_DESCRIPTION_SHA256", "FLOW description SHA-256", ("provenance", "description_sha256")),
    ("FLOWN6_SOURCE_PATH", "FLOW source path", ("provenance", "path")),
    ("FLOWN6_SOURCE_SHA256", "FLOW source SHA-256", ("provenance", "sha256")),
    ("FLOWN6_SOURCE_MD5", "FLOW source MD5", ("provenance", "md5")),
    ("FLOWN6_SOURCE_REF", "FLOW source ref", ("provenance", "source_ref")),
    ("FLOWN6_ENGINE_VERSION", "FLOW engine version", ("provenance", "engine_version")),
    ("FLOWN6_CATALOG_COMMIT", "FLOW catalog version", ("provenance", "catalog_commit")),
    ("FLOWN6_ERROR", "FLOW conversion error", ("error",)),
]

_ISO = re.compile(r"^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2}):(\d{2})(?:\.(\d{1,9}))?(Z|[+-]\d{2}:\d{2})$")

try:  # Python 2 (Jython)
    _TEXT = unicode  # noqa: F821
except NameError:  # Python 3
    _TEXT = str


def type_token(text):
    """``android/com.example.chat/messages`` → ``ANDROID_COM_EXAMPLE_CHAT_MESSAGES``."""
    return re.sub(r"[^A-Z0-9]+", "_", text.upper()).strip("_")


def artifact_type_name(description_id):
    return "FLOWN6_" + type_token(description_id)


def artifact_display_name(description_id):
    return "FLOW: " + description_id


def attribute_type_name(field, field_type):
    return "FLOWN6_" + type_token(field) + "_" + type_token(field_type)


def iso_to_epoch_seconds(text):
    """ISO 8601 with zone (``2026-10-20T14:03:12.5Z``) → Unix seconds (rounded down); otherwise None."""
    if not isinstance(text, (str, _TEXT)):
        return None
    m = _ISO.match(text)
    if not m:
        return None
    y, mo, d, h, mi, s = [int(x) for x in m.groups()[:6]]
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
    return secs


# Value range of Java ``long`` (Autopsy value types LONG and DATETIME).
_INT64_MIN = -(2 ** 63)
_INT64_MAX = 2 ** 63 - 1


def _int64(value):
    """Integer within the range of Java ``long``, otherwise None (also for ``1e999`` = infinity)."""
    try:
        n = int(value)
    except (TypeError, ValueError, OverflowError):
        return None
    return n if _INT64_MIN <= n <= _INT64_MAX else None


def ns_to_epoch_seconds(ns):
    if ns is None or isinstance(ns, bool):
        return None
    n = _int64(ns)
    return None if n is None else n // 1000000000


def is_flown6_record(rec):
    # JSONL files in a data source are arbitrary input: only lines with the expected
    # types count as FLOW lines (otherwise the module would fail e.g. on ``description_id: 5``).
    return (
        isinstance(rec, dict)
        and isinstance(rec.get("description_id"), (str, _TEXT))
        and rec.get("description_id") != ""
        and "data" in rec
        and isinstance(rec.get("provenance"), dict)
    )


def parse_lines(lines):
    """Reads JSONL lines. Returns (records, errors) – errors as a list of (line number, reason)."""
    records = []
    errors = []
    for number, line in enumerate(lines, 1):
        if isinstance(line, bytes):
            line = line.decode("utf-8")
        line = line.strip()
        if not line:
            continue
        try:
            rec = json.loads(line)
        except ValueError as e:
            errors.append((number, "not JSON: %s" % e))
            continue
        except RuntimeError:  # nested too deeply (RecursionError)
            errors.append((number, "not JSON: nested too deeply"))
            continue
        if not is_flown6_record(rec):
            errors.append((number, "not a FLOW JSONL line"))
            continue
        records.append(rec)
    return records, errors


def _get(rec, path):
    cur = rec
    for key in path:
        if not isinstance(cur, dict):
            return None
        cur = cur.get(key)
    return cur


def _json_text(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=False)


def convert_value(field_type, value):
    """Converts a value from ``data`` into the Autopsy attribute value; None = omit."""
    if value is None:
        return None
    if field_type == "datetime":
        return iso_to_epoch_seconds(value)
    if field_type == "integer":
        if isinstance(value, bool):
            return None
        return _int64(value)
    if field_type == "float":
        if isinstance(value, bool):
            return None
        try:
            return float(value)
        except (TypeError, ValueError, OverflowError):
            return None
    if field_type == "boolean":
        if isinstance(value, bool):
            return 1 if value else 0
        if value in (0, 1):
            return int(value)
        return None
    if isinstance(value, (dict, list)):
        return _json_text(value)
    if isinstance(value, bool):
        return "true" if value else "false"
    return _TEXT(value)


def field_type_of(rec, field, value):
    """Field type from ``fields``; if absent, guessed from the JSON value."""
    types = rec.get("fields")
    if isinstance(types, dict) and isinstance(types.get(field), (str, _TEXT)):
        return types[field]
    if isinstance(value, bool):
        return "boolean"
    if isinstance(value, int):
        return "integer"
    if isinstance(value, float):
        return "float"
    if isinstance(value, (dict, list)):
        return "json"
    return "string"


def attributes(rec):
    """All attributes of a record as a list of dicts:
    ``{"type": <attribute type>, "value_type": <value type>, "display": <display name>, "value": <value>,
    "standard": <bool>}``. Order: fields in data order, then provenance, then TSK_DATETIME.
    """
    out = []
    data = rec.get("data")
    if isinstance(data, dict):
        for field in data:
            value = data[field]
            ftype = field_type_of(rec, field, value)
            converted = convert_value(ftype, value)
            if converted is None:
                continue
            out.append({
                "type": attribute_type_name(field, ftype),
                "value_type": VALUE_TYPES.get(ftype, "STRING"),
                "display": field,
                "value": converted,
                "standard": False,
            })
    elif data is not None:
        out.append({"type": "FLOWN6_DATA_STRING", "value_type": "STRING", "display": "data", "value": _TEXT(data), "standard": False})
    for type_name, display, path in PROVENANCE_ATTRIBUTES:
        value = _get(rec, path)
        if value is None or value == "":
            continue
        out.append({"type": type_name, "value_type": "STRING", "display": display, "value": _TEXT(value), "standard": False})
    ts = ns_to_epoch_seconds(rec.get("ts"))
    if ts is not None:
        out.append({"type": "TSK_DATETIME", "value_type": "DATETIME", "display": "Date/Time", "value": ts, "standard": True})
    return out
