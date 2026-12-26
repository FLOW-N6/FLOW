# ADR 0005 – CASE/UCO export and SHACL check

- **Date:** 2026-10-28
- **Status:** accepted

## Context

Section 8 requires a CASE/UCO JSON-LD export (class from `maps_to.case`, `uco-observable:File`
for the source file, `uco-core:Relationship` in between, bundle with tool and catalog version,
`verified_by` as provenance), and section 6 requires checking the export "against the SHACL shapes
of the recorded CASE version". There is no production-ready SHACL processor in Rust.

## Decision

**Pinned version: CASE 1.5.0 / UCO 1.5.0** (each the newest tag on 2026-10-28).

| Source | Tag | Commit | License | Use |
| --- | --- | --- | --- | --- |
| https://github.com/ucoProject/UCO | `1.5.0` | `7ebb3957e9e9a2e1bb9c66cd1ede8c912a726344` | Apache-2.0 | ontology/shapes (`ontology/**/*.ttl`) vendored unchanged to `crates/flown6-export/case/shapes/uco-1.5.0/` with `LICENSE` |
| https://github.com/casework/CASE | `1.5.0` | `8073d5a0a4f8741799adfe0c494d58fd6472acaa` | Apache-2.0 | likewise to `case/shapes/case-1.5.0/` |
| https://github.com/casework/CASE-Utilities-Python (`case-utils` on PyPI) | `0.18.0` | `20edf56e36b6d940abba9f4809b9f837b9983863` | Apache-2.0 | CI/tooling only: `case_validate` (pyshacl, Apache-2.0); ships CASE 1.5.0 built in |

Apache-2.0 is compatible with AGPL-3.0 (code); only data (Turtle) is vendored, unchanged, with
license text and provenance (`case/shapes/PROVENANCE.md`). Python tools are not shipped.

**Two check levels:**

1. **Built-in (Rust), `flown6_export::validate_case_light`.** `tools/case/shapes_light.py` extracts
   a compact table from the vendored shapes (`case/shapes-light.json`: class hierarchy, defined
   properties, property shapes of the classes produced by the exporter with `datatype`, `class`,
   `nodeKind`, `minCount`, `maxCount`, `in`, severity Violation). Against it, Rust checks context,
   IRI form and uniqueness, no blank nodes, known classes/properties, cardinalities,
   datatypes and lexical forms (`xsd:dateTime`, `integer`, `decimal`, `hexBinary`, …), reference targets and
   bundle completeness. `flowN6 validate` attaches this as check `case` to the determinism run
   (export of the fixture case file). Unknown `maps_to.case` classes are a finding there.
2. **Full (pyshacl), `tools/case-validate.sh`.** Exports the fixture runs and calls
   `case_validate --built-version case-1.5.0` as well as `case_validate --built-version none` with the
   vendored Turtle files; warnings and infos count as errors. Runs in `ci.yml` (job
   `rules`, reference example) and in `catalog-validate.yml` (changed description files, weekly
   all of them).

**Mapping.** Data, not code: `crates/flown6-export/case/mapping.json` names, per class, the facets
and which fields (via `views:` or field names) fill which property; aliases for classes that
do not exist in UCO 1.5.0 (`uco-observable:Event` → `EventRecord`,
`uco-configuration:ConfigurationEntry` → `ObservableObject`), fallback `uco-observable:ObservableObject`.
`data` is placed in full as `uco-core:description` on the object so that nothing is lost. Source
files as `uco-observable:File` with `FileFacet` and `ContentDataFacet` (SHA-256, MD5 as
`uco-types:Hash`), relationship "Contained_Within" (`uco-observable:ObservableRelationship`; for
non-observables such as `uco-location:Location`, `uco-core:Relationship`), media as
`uco-observable:ContentData` with "Attached_To". Per description file one
`case-investigation:ProvenanceRecord` (version, SHA-256, status – `seed` = "not verified against real
data" –, `verified_by`, `derived_from` as `uco-core:ExternalReference`), one
`case-investigation:InvestigativeAction` "flowN6 run" with two `uco-tool:Tool` (flowN6 +
engine version, catalog + `catalog_commit`) and one `uco-core:Bundle` with all objects.
IRIs: `kb:<class>-<uuid>` (`kb:` = `urn:flown6:kb:`), UUID from SHA-256 over the identifying
values, so that exports are byte-deterministic and UCO's recommendation "ends with a UUID" is met.
The only timestamp is `meta.created_at` of the case file.

## Consequences

- Evidence on 2026-10-28: the export of the reference example and of the whole catalog (308
  description files across all fixtures, 1742 artifacts) passes `case_validate` 0.18.0 / pyshacl
  0.40.1 against CASE 1.5.0 without violations, warnings or infos; all 308 pass the built-in
  check in `flowN6 validate`.
- The built-in check does not replace SHACL (no SPARQL constraints, no OWL disjointness,
  no vocabularies with severity Info); the pyshacl run in CI is authoritative.
- Version change: re-vendor the tags, update `case_version`/`uco_version` in `mapping.json`,
  run `shapes_light.py`, update `CASE_VERSION`/`UCO_VERSION` in the crate and the versions in
  `tools/case-validate.sh` and here. The test `mapping_is_consistent_with_shapes`
  fails if the mapping uses a class or property that does not exist in the shapes.
- Parquet/JSONL need no further crates (`arrow`/`parquet` are already fixed).

## Addendum 2026-11-25: evidence integrity

- Every record carries `uco-core:tag` `record_key:<key>` (ADR 0012) and `deleted` if it was recovered
  from an earlier state of the source (`source_ref` starts with `recovered:`); `time_raw` (raw time
  values before the UTC conversion) is added to `uco-core:description`.
- The bundle's description names the SHA-256 of the exported case file (`case_file_sha256: …`). The
  output stays byte-deterministic.
- `flowN6 export` writes a checksum file next to every export (`<file>.sha256`, or `SHA256SUMS.txt`
  for Parquet); JSONL and Parquet carry `deleted` explicitly, Parquet the case file's SHA-256 in its
  file metadata (`flown6.case_sha256`).

## Addendum 2026-11-27: examiner annotations on request, exports in the activity log

- The bundle holds no examiner opinion by default. `flowN6 export --format case --annotations`
  adds, after each annotated record, a `uco-core:Annotation` (IRI from the record key) with
  `uco-core:object` = the record, `uco-core:tag` = the names of its tags, `uco-core:statement` = its
  comments (`<text> — <author>, <time> (tag <name>)`) and `uco-core:objectCreatedTime` = the earliest
  assignment or comment. The sidecar is read read-only (`<case>.notes.db`, for a case folder the
  case's). Annotations on threads and on records not in the case file are counted
  (`annotations.notExported`) and named in a warning. The option applies only to `case`.
- Every finished CLI export (`jsonl`, `parquet`, `case`, `html`) writes the activity entry
  `export.<format>` in the sidecar: target the output path; detail the output path, its SHA-256 (of
  the file, or of `SHA256SUMS.txt` for a directory), the case file's SHA-256 and whether tags and
  comments were included. A read-only sidecar only prints a warning; the export stays valid.

Tests: CLI `export::{case_annotations_only_on_request, exports_are_logged_in_the_sidecar}`.

## Addendum 2026-12-26: which identifiers are the same account

Until now, equal identifier text was one account in the whole export: the user ID `4711` in two
apps, or on two devices, became one identity. That claims a link the evidence does not show.

- **Only a phone number in international form and an e-mail address** identify the same account across
  apps, exhibits and devices. They are one node, whichever kind of record names them (a phone number
  always a `uco-observable:PhoneAccount`, an address always a `uco-observable:ApplicationAccount`).
- **Every other identifier** (user name, numeric ID, national phone number, messenger address such as
  `…@s.whatsapp.net`) is one node per app (`<platform>/<package>`) and exhibit. Its
  `uco-core:description` names both.
- Normalisation is conservative (`case/identity.rs`): the domain of an address in lower case, the local
  part unchanged; of `Name <address>` the address; of a phone number the `+` and the digits. A number
  without `+` is not international: `00` is a dialling prefix that depends on the country, and no country
  is ever guessed. `+49 (0)…` is not normalised either. A recipient list in one text is split only if
  every part is an address or an international number. The original text stays in `data`.
- IRIs stay deterministic. The exhibit is its image hash if there is one (the same exhibit gives the
  same accounts alone and in a case), otherwise its name in the case and the time of its run. The IRIs
  of accounts differ from those of earlier exports, except for values already in normal form.

Tests: `flown6-export` `case_accounts_are_identical_only_by_phone_number_or_address`, `case::identity`.
