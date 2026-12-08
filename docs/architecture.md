# Architecture: what lives where

FLOW reads images, extracts artifacts using declarative **description files**, writes them with
full provenance into a SQLite **case file** and makes them accessible through an embedded
viewer and exporter. Every artifact is traceable down to the row in the source file; the same
input and the same catalog and engine version produce a byte-identical case file.

| Path | Contents |
| --- | --- |
| `crates/flown6-cli` | Binary `flowN6`: argument parsing only |
| `crates/flown6-image` | Containers (directory, archives, raw, E01, AFF4, AD1 (logical image), VMDK, VHD/VHDX, QCOW2, raw CD formats cue/bin, nrg, mds/mdf, cdi, ccd, backups), partitions (GPT, MBR, APM, BSD disklabel), volume managers (LVM2, MD-RAID, LDM), encryption (BitLocker, LUKS), file systems (ext2/3/4, XFS, btrfs, F2FS, APFS, HFS, HFS+, NTFS, FAT/exFAT, ISO 9660/Joliet/Rock Ridge, UDF, SquashFS, EROFS, YAFFS2, UFS, JFS, ReiserFS) including deleted files under `[deleted]/…` |
| `crates/flown6-onenote` | OneNote sections and tables of contents (MS-ONESTORE, MS-ONE): pages, text, times, authors, embedded files, earlier versions ([ADR 0092](decisions/0092-onenote.md)) |
| `crates/flown6-catalog` | Description file schema v1, loader, static checks, glob, SELECT-only, PII gate |
| `crates/flown6-engine` | Extractors, typing, runner, validation, redactor, synthesizer |
| `crates/flown6-case` | Case file: schema, migrations, writer, thumbnails, media store, notes sidecar |
| `crates/flown6-export` | JSONL, Parquet, CASE/UCO |
| `crates/flown6-view` | Viewer server (axum) with embedded frontend; FLOW, FLOW Acquire, FLOW Process, FLOW Explore and FLOW Identify as features; run status files, HTML export. The read API is in `src/api/` (one module per area; typed records in `api/dto.rs`, ADR 0081) |
| `crates/flown6-query` | Query layer of the viewer: filters, sort and paging as SQL over the case file, case catalog, derived structures, carving index, content hits, folder filter, the relations analysis; no HTTP (ADR 0081). The HTML export mirrors it in `web/src/adapter/sql.ts` |
| `crates/flown6-log` | Typed events with data classes: diagnostic log, ring buffer, panic recording, diagnostic projection of errors, diagnostic report ([ADR 0090](decisions/0090-logging-and-records.md), [ADR 0091](decisions/0091-logging-migration.md)) |
| `crates/flown6-guard` | Hardening against broken data: time/memory budgets, supervised child process with restart, `errors.jsonl` ([ADR 0065](decisions/0065-hardening-against-broken-data.md)) |
| `crates/flown6-acquire` | Create and verify disk images, logical acquisition, volatile data (`flowN6 image`, `flowN6 live`) |
| `crates/flown6-contrib` | Contribution layer: MCP server, `contribute`, `share`, `verify`, `truth extract`, `pr`, analysis rounds in a case; the only crate with an HTTP client |
| `crates/flown6-net`, `crates/flown6-hub` | Network mode (nodes, pairing, TLS) and central database for on-device verification |
| `crates/flown6-ai` | AI services: transcription of voice messages and translation of texts via existing services, an AI machine in the network or locally (Whisper, MADLAD-400 with candle); off by default ([ADR 0071](decisions/0071-ai-transcription-and-translation.md)) |
| `crates/flown6-pdfthumb` | Helper program: renders the first PDF page via pdfium in a separate process |
| `desktop/` | Desktop programs (Tauri, own workspace): UI in its own window, no port, portable |
| `web/` | Frontend (Preact, TypeScript) |
| `catalog/` | Schema, description files, synthetic fixtures, ground truth, findings, verification packages, `.ksy` formats |
| `agent/` | Prompts, tool definitions, skill, guided mode (TypeScript) |
| `integrations/` | Autopsy ingest module, Plaso parser |
| `docs/` | Format reference, CLI reference, decisions (ADRs) |

## Security rules enforced by tests

Viewer only on 127.0.0.1 unless browser access is switched on in network mode (then: sign-in,
TLS, rights per case; ADR 0079); the local listener answers only with its per-start access token
(`?t=` in the printed URL, then an `HttpOnly` cookie `flow_t_<port>`, or `Authorization: Bearer`;
ADR 0086), so other users of the machine cannot use it; requests with side effects (opening an
image, starting runs) are never `GET`; redaction before any model, synthetic fixtures, diff before push,
SELECT only, no execution from the catalog, hash set hits blocked, secrets stay with the user.
