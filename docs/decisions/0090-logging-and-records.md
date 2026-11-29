# 0090 – Logging and records

Date: 2026-11-29 · Status: proposed · relates to: 0021 (creating disk images), 0065 (hardening
against broken data)

## Context

FLOW writes several kinds of records today, each built for its own purpose: the acquisition report
next to the image, the activity log in the case, the run report, the crash journal of the
supervisor and around 190 `eprintln!` calls that end up nowhere in the desktop programs. There is
no common model, no data classification and no way to tell a user or a developer *why* something
went wrong without access to the case.

A forensic tool has requirements that ordinary application logging does not:

- Some records are **part of the evidence** (what was acquired, with which hash; who did what with
  the case). They must be complete, unaltered and explainable in court.
- Everything else must **never contain case data**: paths with case names, device serials,
  examiner names, and above all contents of the evidence. A diagnostic log is a second place where
  case data could end up, and it is the one most likely to be shared.
- Users must be able to report problems (crashes, failed runs) without exposing case data.

This ADR describes the target state from first principles. Aligning the existing records with it
and the order of migration are a separate decision.

## Decision

### 1. One event model, several records

Every event is created once, typed, and routed to the records that may and need to hold it. There
are not several logging systems, but one model with sinks that offer different guarantees.

- Every event has a **stable code**, the name of an enum variant, e.g. `acquire.read_error`,
  `run.artifact_failed`. Codes are never reused or renamed; they are the key for documentation,
  for finding duplicate issues and for diagnostic reports.
- Every event has a **message in English**. No translation: records are read by examiners,
  developers and courts, not by the UI.
- Every event has **structured fields**; the message never carries data that is not also a field.
  Free-text logging (`println!`, `eprintln!`, `format!` into a message) is not possible in library
  crates (lint).

### 2. Data classes per field

| Class | Examples |
|---|---|
| `public` | tool version, event code, duration, operating system, counts |
| `technical` | description id, file type, schema hash, own error variant, foreign error *kind* |
| `case` | paths, file names, case number, examiner, device serials and models, volume labels |
| `content` | any value read from the evidence: messages, names, numbers, keys |

The class is part of the field's **type**. A field without a class does not compile, and a sink
only accepts fields up to its maximum class; this is checked by the compiler, not by review.
`content` is accepted by **no** record.

### 3. The records

| Record | Location | Max. class | Levels | On write failure |
|---|---|---|---|---|
| **Evidence record** | next to the image | `case` | none, everything is written | the action fails |
| **Audit log** | in the case | `case` | none, everything is written | the action fails |
| **Diagnostic log** | app data folder | `technical` | `info` by default | ignored, the run continues |
| **Crash journal** | app data folder | `technical` | none | ignored, the run continues |

**Evidence record.** One per acquisition, next to the image. Source (device data), target, hashes,
verification, unreadable ranges, stage changes with reason, times, examiner. Entries form a hash
chain; at the end the record is sealed with the hash of the whole record and optionally signed.
Deterministic order, rendered both human-readable and as JSON from the same events.

**Audit log.** Append-only, in the case, hash-chained. Records **every** action on the case,
including viewing and exporting contents (who saw what, when). It answers "what was done with this
case", not "why did something fail".

**Diagnostic log.** For finding errors. Only `public` and `technical`, never `case`, not even
transformed (see Rejected). Rotating, size-capped, entries expire after 30 days. `debug` only on
explicit request and time-limited (24 h). An in-memory ring buffer keeps the last events for the
diagnostic report.

**Crash journal.** Survives the death of the process: written before the activity starts and
flushed to disk (`fsync`). The supervising process reads it after a crash and knows which
activities were running.

### 4. Correlation without case data

- Every event carries `run_id`, `case_id` (a random UUID, never the case name) and its position in
  the span tree (run → volume → artifact → file).
- Files and other case-class objects appear in the diagnostic log and crash journal only as
  **run-local sequence numbers**: "file #17 of run `R`, artifact `ios/…/accounts`, type `plist`".
  Which real file #17 is, is recorded only in the case. Whoever has the case can look it up; the
  diagnostic log does not contain it.
- Every run records tool version, catalog version and the hashes of the description files used.

### 5. Time

UTC in RFC 3339 plus a monotonic clock for durations. At the start of every program the system
time is recorded; during acquisition also the offset of the device clock, where readable.

### 6. Preventing leaks

The risk is not the deliberate field but data that slips in. Measures:

1. **Default deny.** Unclassified fields do not compile; the diagnostic sink accepts no arbitrary
   `Debug` or `Display` values.
2. **Foreign errors only as kind or code** (`io::ErrorKind`, SQLite result code), never their text:
   messages of `std::io`, `rusqlite` and others contain paths and values.
3. **Panics** are recorded with source location and code only, not with their message.
4. **Canary test in CI.** Fixtures carry marker strings (e.g. `CANARY-7f3a`) in paths, file names,
   volume labels and contents. A test runs every program over them, including failing and crashing
   paths, and fails as soon as a marker appears in the diagnostic log or the crash journal. This is
   the measure that also finds the leaks nobody thought of.
5. **PII gate** over every diagnostic report before it is shown, as a second net.

### 7. Diagnostic report

After a crash or a failed run, FLOW offers a diagnostic report built from the ring buffer and the
crash journal: version, operating system, program, event codes, span path, description id, file
type, schema hash, durations. It is shown **in full** before anything else happens. The user can
copy it, save it as a file (offline labs) or open a prefilled GitHub issue in the browser
(`issues/new?template=bug_report.yml&…`). FLOW itself sends nothing; submitting is done by the
user on GitHub. Always opt-in, every time.

Sample data is not part of the report. Sharing data stays with `contribute`/`share` (redacted,
PII gate, pull request), a separate, deliberate flow.

### 8. Network mode

Diagnostic logs stay on the node that wrote them. Audit events of distributed work are merged into
the case's audit log with the node id; each node keeps its own hash chain.

## Rejected

- **Pseudonymising case data in the diagnostic log** (keyed hashes of paths and ids). It means case
  data is allowed in the log as long as it is transformed; every place where the transformation is
  missing becomes a leak. Short values (phone numbers) can be brute-forced once the key is known,
  and the key needs management. Run-local sequence numbers give the same correlation without any
  case data.
- **Translated messages.** Records are not UI; English is enough and keeps codes and messages
  searchable.
- **Diagnostic logs in the case folder.** They would travel with the evidence; evidence record and
  audit log are the only records that belong there.
- **Automatic issues with logs and sample data, confirmed by one click.** Confirmation fatigue turns
  one click into a data breach, structure alone can identify a case, an issue from an examiner's
  account discloses who works on which app, and many labs are offline.

## Consequences

- Adding an event means adding a code; tooling (a macro that generates code, fields and the
  documentation entry) must make this cheaper than working around it.
- A new dependency for spans and sinks (likely `tracing` with own layers), to be added to ADR 0004.
- Existing records do not meet this yet; among others, activity keys of the crash journal contain
  paths (`job:<description>:<path>`, ADR 0065), which this ADR puts outside the crash journal.
  Migration: separate ADR.

## Open

- **Anchoring the hash chains.** Without an external anchor, a chain only detects naive tampering;
  whoever recomputes everything goes unnoticed. Options: signing key per installation or examiner,
  the seal hash in the case file or a paper record, trusted timestamps where online.
- **Recording who viewed what** protects the people in the evidence but also records the examiners;
  in some organisations this requires the works council or staff council. Possibly configurable per
  organisation, with a documented default.
- Defaults for retention (30 days) and the `debug` time limit (24 h).
