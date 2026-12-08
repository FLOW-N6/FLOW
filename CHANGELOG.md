# Changelog

All notable changes. Format based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
versions follow SemVer. Catalog changes are in the Git history (`catalog(<package>): <artifact> v<n>`).

## [Unreleased]

### Added
- Packed catalog: the catalog can be one file `catalog.zip` in place of the folder, read without
  unpacking; the portable packages for Windows and Linux ship it that way, without fixtures and
  ground truth, so no path is too long for Windows any more (ADR 0093).
- OneNote: `.one` sections and `.onetoc2` tables of contents are identified, carved and read
  (pages, text, times, authors, earlier versions); embedded files appear under `[onenote]/…`;
  catalog descriptions `com.microsoft.OneNote` and an Explorer tab "OneNote" (ADR 0092).

## [0.1.0] – first public release (early preview)

FLOW as a suite of standalone forensic programs that work together, plus the command line `flowN6`.

### Programs
- **FLOW**: dashboard for cases and running jobs, starts the other programs; optional network
  mode to spread processing over several computers in the lab.
- **FLOW Acquire**: create and verify disk images (E01, AFF4, raw) with automatic repair of
  unreadable ranges, logical and live acquisition, optional software write blocking.
- **FLOW Process**: runs the catalog over an image and builds the case file with full provenance;
  several exhibits per case.
- **FLOW Explore**: search, filters, timeline, conversations, media gallery, map, relations,
  duplicate groups, tags and comments, reports, list matching, exports (JSONL, Parquet,
  CASE/UCO, static HTML), portable cases for handing over.
- **FLOW Identify**: agentic analysis of unknown artifacts; proposes new description files and
  checks them against ground truth before they are shared.

### Images and file systems
- Directories, phone extractions, raw/dd, E01, AFF4 (incl. AFF4-L), AD1, VMDK/VHD/VHDX/VDI/QCOW2,
  iTunes and adb backups, optical media.
- Common partition schemes, volume managers and file systems, deleted files and file carving;
  BitLocker and LUKS with a known key.

### Catalog
- 921 description files for Android, iOS, Windows, macOS, Linux and ChromeOS in a readable YAML
  format, with fixtures and ground truth where available; `flowN6 validate` checks them.
- Catalog level (`requires`): an older FLOW skips descriptions written for a newer one instead of
  failing.

### Other
- Deterministic, byte-identical case files; no network access during case work.
- Opt-in AI features: agent search in FLOW Explore, transcription and translation via a local
  model or a chosen service.
- User interface in 25 languages with in-app help.
- Portable packages for Windows and Linux; no installation, no open port.
