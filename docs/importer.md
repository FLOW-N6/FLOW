# Own importers

FLOW reads data through **description files** (YAML): which files, in what structure, which
fields. The official catalog covers apps and systems. For data of your own organisation – a
time tracking export, a door access log, the call records of a phone system – you can add your
own description files without changing FLOW. They are called **own importers** here
(ADR 0089).

An importer is data, not a program: it never runs code, it only tells FLOW how to read a file.

## Where to put them

Every `*.yaml` (or `*.yml`) in these folders is loaded for every run, in FLOW Process and with
`flowN6 run`:

1. `importer/` next to the program (`flowN6.exe`) – for everyone who uses this installation, e.g.
   an organisation's portable package;
2. `importer/` in your configuration folder – only for you;
3. every folder in the environment variable `FLOWN6_IMPORTERS` (several separated like `PATH`).

Subfolders are allowed (up to four levels); a subfolder name becomes the package (see below).
`flowN6 importer list` shows the folders, what was loaded and why a file was not.

FLOW never loads importers from the evidence or the case folder: a prepared exhibit must not be
able to bring its own importer.

## The smallest importer

```yaml
title: "Zeiterfassung"
category: activity
source:
  kind: table
  path_glob: "**/zeiterfassung*.csv"
fields:
  timestamp: { from: Beginn, type: datetime, format: pattern, pattern: "%d.%m.%Y %H:%M", tz: utc }
  person:    { from: Mitarbeiter, type: string }
  projekt:   { from: Projekt, type: string, nullable: true }
```

That is all. FLOW fills in what the official catalog requires: `schema: 1`, `version: 1`,
`platform: windows`, `app: { package: custom.<subfolder or "importer"> }`, `fixtures: []`,
`ground_truth: []` and the `id` `<platform>/<package>/<file name>` – here
`windows/custom.importer/zeiterfassung`. If you set `app.package` yourself it must start with
`custom.`; an `id` you set must start with `<platform>/<package>/`. Own importers run on every
image (whatever operating system it contains) and never replace an official description.

## What can be read

| Data | `source.kind` | Notes |
|---|---|---|
| CSV, TSV, Excel (`.xlsx`) | `table` | header row names the columns; delimiter and encoding (UTF-8, Windows-1252) detected; `table: <sheet>` for a workbook; `rows: no_header` |
| JSON | `json` | `path: "$.events[*]"` – one row per element |
| XML | `xml` | `path: "$.calls.call[*]"`; attributes `@name`, text `#text`, child elements `child[0].#text` |
| SQLite databases | `sqlite` | `query: SELECT …` |
| Log and text files | `text` | `pattern:` regular expression with named groups |
| Property lists | `plist` | like `json` |
| E-mail (`.eml`, mbox, PST/OST/MSG) | `email` | fixed columns, see the description format |

All field types, time formats, value tables (`values:`) and views are described in
[description-format.md](description-format.md). Times in any text layout: `format: pattern` with
`pattern: "%d.%m.%Y %H:%M"` (directives `%Y %y %m %d %H %I %M %S %f %p %b %z`). Excel stores
dates as numbers: `format: ole_date`. Workbooks with the 1904 date system (older Excel for Mac) are
recognised and counted from 1904; the run report has a note.

The `category` decides where the records appear in the viewer (`messaging`, `calls`, `contacts`,
`calendar`, `email`, `location`, `activity`, `logs`, `documents`, `other` …). `views:` adds the
timeline, a map or a chat view.

## Try it before a run

```
flowN6 importer test zeiterfassung.yaml beispiel/zeiterfassung_2026-10.csv
```

shows the rows the importer yields, conversion errors per field and whether `path_glob` would
match the file in a run. A folder instead of a file is searched like an image.

## In the case

The case file keeps a full copy of every importer it used with its SHA-256 (as for every
description) and names it in `meta.local_descriptions` with status `custom`. The viewer marks
these records as "Own importer". Whoever reads the case can see exactly how a record was read.

## Examples

[`examples/importer/`](examples/importer/) contains four importers with example data:

- `zeiterfassung.yaml` – CSV from Excel (semicolon, Windows-1252, German dates),
- `rechnungen.yaml` – Excel workbook, sheet by name, dates as Excel numbers,
- `zutritt.yaml` – JSON events with a value table,
- `telefonanlage.yaml` – XML with attributes and child elements.

```
flowN6 importer test docs/examples/importer/rechnungen.yaml docs/examples/importer/data
```
