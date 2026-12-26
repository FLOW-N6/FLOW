# Changelog

All notable changes. Format based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
versions follow SemVer. Catalog changes are in the Git history (`catalog(<package>): <artifact> v<n>`).

## [Unreleased]

### Fixed
- Catalog path tests no longer leave stray `x.ksy` files in crate directories on Windows.
- Images: a stale GPT no longer hides the current partitions; MBR tables counting in 4096-byte sectors
  and small FAT32 volumes are read; sparse files in tar archives and ZIP archives with more than
  65,535 entries without Zip64 are complete; truncated `.tar.gz`, `.ab` and gzip images keep their
  readable start; damaged E01 chunk tables fall back to their copy.
- Images: data that cannot be read is never shown as silent zeros. Lost block mappings, volumes that
  reach past the end of the image, missing extents and incomplete compressed files count as damage of
  the file concerned, for all file systems. Files whose folder is lost are listed under `[orphan]/`,
  and names containing `\` appear escaped instead of being left out.
- Acquisition: resuming checks that it is the same disk (size, serial number, model); reading stops
  when the source path leads to another medium; a RAM dump never overwrites another acquisition;
  areas an E01 records as unreadable reach the report; the write block is checked again after every
  reopening and at the end; the report says what an acquisition via the operating system leaves out.
- Engine: rows from a WAL that was not applied are no longer reported as deleted; damaged exports, ESE,
  EVTX, registry, LevelDB, FSEvents, git, Outlook and OneNote data keep what is readable and say how
  much is missing; ShimCache of Windows 8 and ShellBags names are read from their own structures.
- Cases with several exhibits: annotations move to a new case index only when it is taken over, also
  those made in the meantime, and an interrupted move is made up for. Merging keeps the comments of
  records with identical content apart and names annotations it cannot take over. Case files, search
  files and media archives are written through to the disk before anything is replaced or deleted.
- `flowN6 export --annotations`, `ai` and `lists` take over a waiting case index first, or stop with a
  message while FLOW Explore still shows the previous one.
- Reports and CSV: local times without a zone carry no `Z` and are marked; partial hashes, omitted
  images and missing conversations or records are named.
- FLOW Explore: a click on a row that is still loading opens the record once it is there; it was lost
  before.
- FLOW Explore: a tag key pressed right after a click acts on the new selection, not on the previous one.
- FLOW Explore: "Undo" of a tag takes back only what the change altered; a failed load shows an error
  with "Try again" instead of an empty result; "Open in data" from relations and agent answers filters
  to the record; double clicks no longer answer the next check; the text view reads UTF-16 and
  Windows-1252; notes are saved on leaving the field.
- FLOW and FLOW Identify: starting programs, cancelling and following jobs survive reloads and lost
  connections; the enrichment asks for consent to the services of the computer that does the work.
- `FLOWN6_NO_ISOLATION=0` (also `false`, `no`, `off`) no longer switches the separate process off.
- `flowN6 validate` gives no false alarms for databases at paths over 260 characters on Windows, and a
  file that cannot be scanned is a finding.
- Real files and folders called `[deleted]` are no longer taken for deleted files; they are shown as
  `[[deleted]]`. Older cases keep working and show it after the next run.
- Salvaged case files: records whose source file entry is lost are kept and marked instead of removed,
  also when merging and exporting.
- Map: "Stays near a place" counts stays from positions of the device; a gap in recording (60 min,
  adjustable) ends a stay, and single positions are listed separately.
- Tables: dates of xlsx workbooks with the 1904 date system are right.
- A cancelled query always ends, also if the cancellation falls between two database statements.
- Search: text typed right after a search is no longer replaced by the term just searched.
- CSV: composed columns (coordinates, dimensions, audio and file details) are filled, in FLOW Explore
  and in the HTML export. The tables of calls, contacts, mail and the other kinds with columns of their
  own export these columns too, as stored values (durations in seconds, sizes in bytes).
- FLOW Identify: a failed or cancelled round no longer discards the previous one.

### Security
- The access token of the local pages is exchanged through a one-time code when a browser is opened.
- Nodes: at most eight open pairing attempts per address; orchestrators can neither delete the saved
  model keys of a node nor test models without the role Identify.
- Crafted mail, property list, PDF, picture and UFS/YAFFS2/ReiserFS data can no longer crash or stall a
  run or freeze the page.
- Local AI models are checked against their SHA-256 when first loaded; local descriptions also register
  the hash of their format files.
- Search by meaning through a cloud service needs the consent of each case (on the command line
  `--approve-cloud`); an earlier consent for transcription or translation does not cover it.
- Orchestrators can no longer give cloud consent on a node, neither through a case nor with a
  submitted run.
- Redaction: replacements depend on a random secret per run and can no longer be recalculated from the
  output; coordinates keep no neighbourhood, and phone, SIM and device numbers stored as numbers
  are replaced as well (`redactor_version` 3).
- "Blur media" also covers PDF, Word and iWork previews.
- The check of test data for personal data reads files by content (compressed files, Office, databases,
  UTF-16, EXIF). Two web-shell test files are stored encoded and decoded only in memory.

### Changed
- Faster: conversation search ignores field names, annotation changes keep the caches of the lists,
  "Each file once" counts and time distribution match the list.
- ffmpeg has 120 s per file for all its calls together (before: 60 s per call).
- An empty result names the active search and filters and offers to remove them; positions and counts
  use thousands separators; "All hits" shows all rows ticked; the timeline range can be set as period
  from the keyboard.
- Malformed time ranges in API requests are refused (400) instead of being ignored.
- CASE export: only international phone numbers and e-mail addresses identify the same account across
  apps and exhibits; all other identifiers count per app and exhibit.
- Outlook and OneNote: a substituted or derived time names its source.
- Browser access: repeated refused changes are one audit entry with number and period.
- The report of a physical disk says that hidden areas (HPA, DCO) were not checked; videos over
  4 GiB inside an image get a preview if the temp folder has room to spare, otherwise the run report
  names them.

### Added
- VHDX that was not closed cleanly: the log is applied for reading, in memory only; an invalid log is
  reported and not applied.
- Logical acquisition of live folders includes alternate data streams (Windows) and empty folders,
  hashed and verified. Older FLOW versions report the empty folders as missing.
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
