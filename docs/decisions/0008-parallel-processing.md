# ADR 0008 – Parallel processing with a byte-identical case file

- **Date:** 2026-10-29
- **Status:** accepted

## Context

Fast parsing is one of the main reasons for FLOW. Until now the runner was fully serial:
one core hashed each file, ran the extractor, typed the values, generated thumbnails and wrote.
For directory images each file was also read twice (image hash and file hash). At the same time
guiding principle 3 applies: the same input with the same catalog and engine version yields a
byte-identical case file. Row IDs depend on the order of the write calls.

## Decision

- **Jobs** are pairs (description file, file) in the order of the serial run.
- **Workers** (`std::thread::scope`, no additional crate) prepare jobs: file hash
  (shared cache, each file at most once), extraction, typing, JSON, media hashes and
  thumbnails. They write nothing.
- **A single writer** writes the prepared jobs strictly in job order. The case file
  therefore depends neither on the thread count nor on the buffer size (test
  `flown6-engine/tests/parallel.rs`, `tests/determinism.sh`).
- **Resources** (`flown6-engine/src/resources.rs`): the run uses about 90 % of the machine.
  - Threads: 90 % of the cores, at least 1. Up to 9 cores this leaves one core free for the UI.
  - Storage media: at most 2 workers if the image is on a hard disk (Linux:
    `queue/rotational`, Windows: `StorageDeviceSeekPenaltyProperty`), at most 8 on
    network drives.
  - Memory: workers run ahead of the writer as far as a result buffer, measured in bytes, allows. It
    grows as long as more than 10 % of RAM is free and is readjusted every 250 ms.
    The job the writer is waiting for is never throttled; in the worst case the run uses
    as much as the serial one plus the buffer. A huge file does not hold up the other workers.
  - The case file's SQLite cache is one eighth of usable memory (16 MiB–1 GiB).
- **SQLite write path**: the indexes on `artifacts` and `artifact_media` are created after loading,
  foreign keys are checked once at the end (`foreign_key_check`) instead of on every insert.
- **SQLite sources**: if more than one description file matches the same DB, it is copied out of
  the image only once and its WAL applied once; the copy is deleted after the last job.
- **Hashes**: selectable and combinable (`--hash sha256,md5,sha1`), SHA-256 always. All algorithms
  in one read pass, from 64 MiB one thread per algorithm. The image as a whole is no longer
  hashed; that belongs to the acquisition. Files of 1 GiB or more without allocated clusters (NTFS `$BadClus:$Bad`
  has the size of the volume) are not hashed and are reported as file errors.
- **Large files**: from 64 MiB several threads read the file ahead in chunks (4 MiB) through their own handles; the hash consumes them in order. With E01 a single reader is limited by latency and decompression to about 110–130 MB/s. 16 readers, 8 on network drives, 1 on hard disks.
- **Container caches**: 256 slots for metadata (E01 tables, VMDK grain tables, QCOW2 L2, AFF4 indexes), the whole FAT in memory – otherwise parallel readers evict each other's tables.
- **Platform filter**: description files with `app.package: filesystem` and glob `**/*` run only for the platforms
  detected in the image (otherwise four identical timestamp artifacts would be created per file).
- **Crashes**: a panic while processing a file becomes a file error; the run continues.
- Glob matching and grouping of untouched files also run in parallel (`par::map`, ordered).

## Consequences

- Hashing, extractors and thumbnails scale with the cores; the serial remainder is writing to
  SQLite plus indexes, FTS build and `VACUUM` at the end.
- Case files have schema version 2 (`sha1` columns, `meta.hash_algos`). Older readers reject them;
  version 1 files remain readable.
- `--threads` / `FLOWN6_THREADS` fixes the worker count and overrides the automatic setting.
