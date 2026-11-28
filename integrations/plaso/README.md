# Plaso plugin for FLOW JSONL

JSON-L parser plugin for [Plaso](https://github.com/log2timeline/plaso) (Apache-2.0) that
yields FLOW exports (`flowN6 export case.db --format jsonl --out flown6.jsonl`) as events.
Written against Plaso's plugin interface `plaso/parsers/jsonl_plugins/interface.py`
(as of Plaso commit `ee5a0ab4`, October 2026); no Plaso code taken over.
License: AGPL-3.0-or-later like FLOW.

## Events

- Per artifact, one event per datetime field from `timeline` of the JSONL line (= `views.timeline` of the
  description file, or all datetime fields), timestamp in nanoseconds
  (`dfdatetime.PosixTimeInNanoseconds`); `time_field` names the field.
- Without a timeline value: one event from `ts` (`time_field = ts`); with no time at all, a
  placeholder event ("Not a time").
- The data type is fixed to `flown6:artifact`; the `description_id` is in the attribute of the same name and
  at the start of the message (`[android/com.example.chat/messages] timestamp: {…}`). One data type
  per description file would not work: Plaso's timeliner maps time attributes via the static
  `timeliner.yaml`, and the catalog grows independently of Plaso. So filter in psort/Timesketch
  by `description_id`.
- Further attributes: `data` (all fields as JSON), `source_path`, `source_ref`, `source_sha256`,
  `description_status`, `error`, `artifact_id`.

## Installing into Plaso

```sh
cp integrations/plaso/plaso_plugin/flown6.py  <plaso>/plaso/parsers/jsonl_plugins/flown6.py
echo "from plaso.parsers.jsonl_plugins import flown6" >> <plaso>/plaso/parsers/jsonl_plugins/__init__.py
cat integrations/plaso/plaso_plugin/timeliner.yaml  >> <plaso>/plaso/data/timeliner.yaml
cat integrations/plaso/plaso_plugin/formatters.yaml >> <plaso>/plaso/data/formatters/generic.yaml
log2timeline.py --parsers jsonl/flown6 --storage-file flown6.plaso flown6.jsonl
psort.py -o dynamic flown6.plaso
```

## Tests

No Plaso installation needed; `tests/plaso_shim.py` mimics the interface used:

```sh
python3 -m unittest discover -s integrations/plaso/tests -t integrations/plaso
```
