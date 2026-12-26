# ADR 0002 – Libraries for image access (`flown6-image`)

- **Number:** 0002
- **Date:** 2026-10-28
- **Status:** accepted

## Context

ADR 0000 (implementation guide, section 4) requires every dependency of `flown6-image` to be
documented with license and source before it is added. The code is under AGPL-3.0-or-later;
MIT, Apache-2.0, BSD (without advertising clause), zlib and comparable licenses are permitted.
LGPL libraries (libewf, libvmdk, libvhdi) would only be possible with dynamic linking and are
avoided as long as a pure-Rust path exists. The Sleuth Kit (IPL/CPL) is never linked.

For the container formats there are no Rust crates that meet all requirements (E01 *and* Ex01,
AFF4 with map, streamOptimized VMDK, VHDX, compressed QCOW2), and the formats are publicly
documented (libyal format descriptions for EWF, AFF4 standard v1.0, VMware "Virtual Disk Format
5.0", Microsoft VHD specification and [MS-VHDX], QEMU `docs/interop/qcow2.txt`). The libyal
documents were read only as format knowledge; no code was taken over.

## Decision

All container readers (raw/split raw, EWF1/EWF2, AFF4, VMDK, VHD, VHDX, QCOW2, MBR/GPT,
iTunes/Finder backup, adb backup) are our own pure-Rust implementations in
`crates/flown6-image/src/container/` and `src/partition.rs`. No FFI.

Dependencies (all pure Rust, statically linked):

| Crate | Version | License | Source | Purpose |
| --- | --- | --- | --- | --- |
| `tar` | 0.4 | MIT OR Apache-2.0 | https://github.com/composefs/tar-rs (crates.io/crates/tar) | tar archives, adb backup content |
| `zip` | 9.1 (only `deflate`) | MIT | https://github.com/zip-rs/zip2 | zip archives, AFF4 volumes |
| `flate2` | 1.1 | MIT OR Apache-2.0 | https://github.com/rust-lang/flate2-rs | gzip/zlib/deflate (tar.gz, E01 chunks, QCOW2 clusters, VMDK grains, AFF4) |
| `tempfile` | 3.27 | MIT OR Apache-2.0 | https://github.com/Stebalien/tempfile | unpacking tar.gz/adb into anonymous temp files |
| `sha2`, `md-5` | 0.11 | MIT OR Apache-2.0 | https://github.com/RustCrypto/hashes | hashes |
| `sha1` | 0.11 | MIT OR Apache-2.0 | https://github.com/RustCrypto/hashes | fileID in `Manifest.mbdb` backups (SHA-1 of `domain-path`) |
| `snap` | 1.1 | BSD-3-Clause (no advertising clause) | https://github.com/BurntSushi/rust-snappy | snappy chunks in AFF4 |
| `lz4_flex` | 0.11 (only `std`, `safe-decode`) | MIT | https://github.com/pseitz/lz4_flex | lz4 block chunks in AFF4; only the safe (unsafe-free) decoder |
| `rusqlite` | 0.41 (`bundled`) | MIT; bundled SQLite: public domain | https://github.com/rusqlite/rusqlite | `Manifest.db` in iTunes/Finder backups |
| `plist` | 1.10 | MIT | https://github.com/ebarnard/rust-plist | `Manifest.plist`, NSKeyedArchiver blobs in `Manifest.db` |
| `thiserror` | 2 | MIT OR Apache-2.0 | https://github.com/dtolnay/thiserror | error types |

License information checked in the `license` field of each crate's `Cargo.toml` for the version
used (crates.io source package) on 2026-10-28.

### Deliberately not used

- **libewf / libvmdk / libvhdi** (LGPL-3.0-or-later): not needed, own readers.
- **libaff4** (Apache-2.0, C++): would be possible license-wise, but C++ FFI; an own reader
  following the AFF4 standard is smaller.
- **AFFLIB / AFF1**: The AFFLIB license (`COPYING` in the AFFLIB repository) is BSD-like with advertising clauses in the style of the BSD 4-clause license
  ("All advertising materials mentioning features or use of this software must display the
  following acknowledgement …"). This clause is incompatible with the GPL/AGPL (the FSF lists
  the original BSD license as GPL-incompatible). Result: **not usable**.
  AFF1 is recognised by the signature `AFF10\r\n\0` and rejected with `ImageError::Unsupported` and a
  hint to `affconvert -r` (convert to raw).
- **The Sleuth Kit**: never linked (IPL/CPL).

### Tools for test data only

The test data in `crates/flown6-image/tests/data/` is generated in a Debian container with
`qemu-img` (GPL), `ewfacquire` (LGPL), `mkfs.vfat`, `mtools`, `sgdisk`, `sfdisk` and
python3 with `python3-snappy`/`python3-lz4` (`generate.sh`). These tools are only executed,
not linked or distributed; the generated files are synthetic.

## Consequences

- No FFI dependencies, no `THIRD_PARTY_LICENSES` obligations beyond the usual
  MIT/Apache/BSD notices (generated with `cargo about`).
- Maintenance of the format readers is ours; safeguarded by a byte-for-byte comparison of every
  container with the raw source image and by truncation/fault-injection tests.
- Not supported (clear error message instead of silent misreading): AFF1, EWF logical
  (L01/Lx01), EWF2 with bzip2 or encryption, differencing/snapshot disks (VMDK, VHD,
  VHDX, QCOW2 backing file), QCOW2 with encryption/zstd/external data file/extended L2,
  LVM2; encrypted volumes (LUKS, BitLocker, CoreStorage/FileVault, encrypted
  iTunes and adb backups) are rejected as `ImageError::Encrypted`. *Since ADR 0023,
  BitLocker and LUKS are decrypted when the key is known.*
- File system crates are added to this ADR as soon as they are adopted.

## File systems

- **Date:** 2026-10-28
- **Status:** accepted

### Context

The file system layer (`crates/flown6-image/src/fs/`) must open ext2/3/4, F2FS, APFS
(unencrypted), HFS+/HFSX, NTFS and FAT12/16/32/exFAT read-only, deliver per file the path,
size, mtime/ctime/atime/btime and inode/MFT/CNID number, and open files as
`Read + Seek`. Section 13 of ADR 0000 requires: no panic on broken input;
in addition, this layer must have no infinite loops (cycles in directory trees,
FAT chains, B-trees) and no unbounded allocations driven by length fields in the image.

Pure-Rust crates examined (license per `cargo info`, 2026-10-28):

| Crate | Version | License | Source |
| --- | --- | --- | --- |
| `ext4-view` | 1.0.0 | MIT OR Apache-2.0 | https://github.com/nicholasbishop/ext4-view-rs |
| `ext4` | 0.9.0 | MIT | https://github.com/FauxFaux/ext4-rs |
| `ntfs` | 0.4.0 | MIT OR Apache-2.0 | https://github.com/ColinFinck/ntfs |
| `fatfs` | 0.3.6 | MIT | https://github.com/rafalh/rust-fatfs |
| `exfat-fs` | 0.1.3 | MIT | https://github.com/hannahfluch/exfat-fs |
| `apfs` | 0.4.1 | MIT | https://github.com/Dil4rd/dpp |
| `hfsplus` | 0.4.0 | MIT | https://github.com/Dil4rd/dpp |

No reader crate was found for F2FS (`cargo search f2fs`).

### Decision

No file system crates; all seven readers are our own pure-Rust implementations without
new dependencies (only `thiserror`, plus `flate2`/`sha2` in the tests). Reasons: there is
no reader for F2FS; the licenses of the others would be compatible, but each crate has
its own API, its own error and panic semantics and covers only part of the
requirements (metadata such as crtime/MFT number, ADS, attribute lists, inline data,
multiple APFS volumes, rejection of encrypted volumes). A uniform set of
readers behind `FileSystem` can meet the same robustness contract and be safeguarded with
the same fuzz tests.

The basis is exclusively public specifications; no third-party code was taken over,
The Sleuth Kit was not used:

- ext2/3/4: Linux kernel `Documentation/filesystems/ext4/`
- F2FS: Linux kernel `Documentation/filesystems/f2fs.rst` and `include/linux/f2fs_fs.h` (layout)
- APFS: Apple, "Apple File System Reference"
- HFS+/HFSX: Apple Technical Note TN1150 "HFS Plus Volume Format"
- NTFS: libyal format description "New Technologies File System (NTFS)" (format knowledge only)
- FAT: Microsoft "FAT: General Overview of On-Disk Format"; exFAT: Microsoft "exFAT file
  system specification"

### Consequences

- No additional license obligations. Maintenance of the readers is ours.
- Robustness: all reads go through bounded helpers (`read_vec` ≤ 256 MiB and never
  past the end of the device, number readers return 0 instead of panicking), directory depth ≤ 256,
  visited directories/nodes are remembered, block/node lists have a budget of
  at most the file system's block count, file sizes > 64 PiB count as broken.
  Safeguarded by fuzz tests (truncation, bit flips, for APFS with recomputed
  checksum), most recently 50,000 mutations per image with overflow checks and no findings.
- Test images are created with third-party tools that are only executed, not linked or
  distributed: e2fsprogs, dosfstools, mtools, exfatprogs, exfat-fuse, ntfs-3g,
  f2fs-tools, hfsprogs, user-mode-linux (all GPL/LGPL, Debian/Ubuntu packages) and, for
  APFS, apfsprogs and linux-apfs-rw (GPL-2.0, https://github.com/linux-apfs) in a self-built
  UML kernel. Details: `crates/flown6-image/tests/data/fs/README.md`.
- Deliberately not supported (error or omission instead of misreading): APFS volumes without
  `APFS_FS_UNENCRYPTED` (→ `ImageError::Encrypted`), transparent compression
  (decmpfs, APFS and HFS+) with LZVN/LZFSE (→ `Unsupported` on open; zlib and
  uncompressed, inline as well as in the resource fork, are unpacked; later LZVN (ADR 0058)
  and LZFSE (November 2026, `fs/lzfse.rs`) are unpacked too), APFS snapshots (the latest checkpoint applies),
  NTFS EFS files (→ `Encrypted` on open), F2FS compression (→ `Unsupported` on
  open), fscrypt-encrypted ext4/F2FS directories and files (skipped),
  HFS+ resource forks as separate files, ext3/4 journal replay, deleted files.

## Addendum 2026-12-26: the log of a VHDX is applied for reading

A VHDX that was not closed cleanly holds changes to its block allocation table and metadata in a log.
Until now FLOW only warned about it. Now the log is applied as [MS-VHDX] 2.3 describes
(`container/vhdx/log.rs`):

- **Read only.** The changes go into an overlay in memory between the file and the reader; the image
  file is never written. The note says that the log was applied, with how many entries, and that the
  content therefore differs from the raw image file. Hashes of the image file are those of the
  unchanged file.
- **All or nothing.** Used is the active sequence: entries with the log GUID of the current header,
  valid CRC-32C, matching sequence numbers in header, descriptors and data sectors (a torn sector
  fails here), consecutive from the tail that the newest entry names, also around the end of the ring.
  If it is not complete, if the file is shorter than the log says, or if a change lies outside the
  file, nothing is applied and the earlier warning stays, with the reason.
- **Torn last entry.** An entry that was being written when the program stopped is not part of the
  sequence. It is left out, as the specification provides, and named in a note.
- **Limits.** Log up to 64 MiB (usual: 1 MiB); checksums over at most four times its length, so that a
  crafted log with overlapping entries ends in the warning instead of a long run. Zero ranges are kept
  as ranges, not as data.

Tests: synthetic logs in `log.rs` (valid, order, active sequence, wrap, torn, GUID, CRC, limits) and
`tests/container_damage.rs` (`vhdx_log_is_applied_for_reading`: a disk whose allocation table is only
in the log). Not checked against a VHDX left open by Hyper-V.
