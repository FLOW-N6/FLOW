# 0052 – QCOW2 overlays (backing files)

Date: 2026-11-12 · Status: accepted · extends: 0038 (images within images, VM disks)

## Context

Windows machines used for development often contain an Android emulator (Android Studio, AVD). Its disks come as a pair: base `userdata-qemu.img`
(raw) and overlay `userdata-qemu.img.qcow2` with all changes since the first start (likewise for
`cache`, `sdcard`, `encryptionkey`). The QCOW2 reader rejected every overlay – the current state
of the emulator was missing; only the base state was visible.

## Decision

- QCOW2 with a backing file is read: unallocated clusters (L1 or L2 entry 0) come from the
  base disk, zero clusters (v3) stay zeros, allocated ones come from the overlay.
- The base disk is looked up **first by its file name in the same folder**, then under the name
  as stored (relative). Emulators and hypervisors mostly store the creator's absolute path
  (`C:\Users\…`), which does not fit inside the image.
- The base may be raw or QCOW2 again; chains of up to eight levels. The base file counts among the
  image files (hash of a host image).
- Applies to QCOW2 as host image and as image within an image.
- If the base disk is missing, the message "not supported" with the stored name remains.

## Consequences

- AVD disks appear twice: base (old state) and overlay (current state). Files with identical content
  are merged by "each file once"; differing ones show what changed since creation.

## Checked

- Integration test with a hand-built overlay (own clusters, zero clusters, unallocated ones from the
  base; absolute Windows path as base name; chain over two levels; missing base).
- Real images: Android emulator (AVD) overlays from a Windows host open (ext4, GPT+ext4, FAT32).
- Not covered: external data files, extended L2, zstd (still rejected), snapshots in the
  QCOW2 file (the active state is read).
