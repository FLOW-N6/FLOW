# Autopsy ingest module for FLOW JSONL

Python ingest module (Jython 2.7, Autopsy Python module API, tested against the API from Autopsy 4.19)
that imports FLOW JSONL exports as blackboard artifacts into an Autopsy case. Own code
against the public API, no Autopsy code taken over. License: AGPL-3.0-or-later like FLOW.

## Installation

1. Create the export: `flowN6 export case.db --format jsonl --out flown6.jsonl`
2. Copy the directory `FlowN6Jsonl/` (both `.py` files) to
   *Tools → Python Plugins* (Linux: `~/.autopsy/dev/python_modules/`,
   Windows: `%AppData%\autopsy\python_modules\`), restart Autopsy.
3. Add `flown6.jsonl` as *Logical Files* to the data source (or put it into an existing
   data source) and enable the module **FLOW JSONL Import** during ingest.

## Mapping

- One data artifact type per description file: `FLOWN6_<DESCRIPTION_ID>`
  (e.g. `FLOWN6_ANDROID_COM_EXAMPLE_CHAT_MESSAGES`, displayed as `FLOW: android/com.example.chat/messages`).
- One attribute per field, typed from `fields` of the JSONL line: string → STRING, integer → LONG,
  float → DOUBLE, boolean → INTEGER (0/1), **datetime → DATETIME** (Unix seconds UTC),
  blob/json/media_ref → STRING (JSON or path). Attribute name `FLOWN6_<FIELD>_<TYPE>`, because
  attribute types are global in Autopsy.
- Provenance as attributes: description file, version, status (`seed` = not verified against real data),
  SHA-256 of the YAML, source path, SHA-256/MD5 of the source file, `source_ref`,
  engine and catalog version, conversion errors. `ts` additionally as `TSK_DATETIME` for the
  Autopsy timeline.
- The artifact is attached to the source file (`provenance.path`) if it is in the same data source
  (image also in the case), otherwise to the JSONL file.
- Lines that are not JSON or not FLOW lines are skipped and logged; the
  ingest message reports the count.

## Tests

Without Autopsy, with CPython 3 (the Java/Autopsy API is mimicked in `tests/autopsy_mock.py`):

```sh
python3 -m unittest discover -s integrations/autopsy/tests -t integrations/autopsy
```

`tests/data/sample.jsonl` follows the current JSONL export format for the synthetic catalog fixtures
(reference example `com.example.chat` plus one line each with integer/float/boolean/blob/json);
its `record_key` values are computed like the engine does, the `time_raw` values are hand-made
raw encodings.
`flown6_jsonl.py` sticks to Python 2.7 syntax (Jython); please no f-strings.
