# Test data for `flown6-image`

All files are **synthetic** (fixed texts, pseudo-random data with a fixed seed); there is
no real personal data. To regenerate:

```sh
./generate.sh      # starts debian:trixie-slim via Docker and writes the files here
```

`generate.sh` installs `dosfstools mtools gdisk fdisk qemu-utils ewf-tools
python3-snappy python3-lz4` in the container and calls `gen_aff4.py`, `gen_files.py` and `gen_ex01.sh`.
Tools such as ewfacquire write timestamps/GUIDs; a rerun therefore produces different
bytes but the same check results. Large files are stored gzip-compressed; the tests
unpack them into a temp directory. `fs/` belongs to the file system tests
(`tests/fs_images.rs`) and is not touched by `generate.sh`.

## Source images (`raw/`)

| File | Content |
| --- | --- |
| `fat.img.gz` | 1 MiB FAT12 without partition table (`mkfs.vfat -C -n WOMBYTE -i 12345678`), files: `readme.txt`, `data/com.example.app/databases/notes.txt` ("hallo wombyte"), `media/noise.bin` (64 KiB random, seed 42), `media/zeros.bin` |
| `disk_gpt.img.gz` | 3200 sectors, GPT (`sgdisk -a 1`): p1 `userdata` LBA 64–2111 (FAT, content as above), p2 `system` LBA 2112–3135 (FAT). **Source of all block containers.** |
| `disk_mbr.img.gz` | 3300 sectors, MBR (`sfdisk`): p1 primary LBA 64 (+1024), extended partition LBA 1100 with logical p5 LBA 1164 (+1024) and p6 LBA 2252 (+900), all FAT |

## Block containers (source: `raw/disk_gpt.img.gz`)

Check: container → bytes must match the raw image byte for byte (`tests/containers.rs`).

| File | Created with |
| --- | --- |
| `e01/e01_deflate.E01` | `ewfacquire -u -f encase6 -c deflate:best -b 64` |
| `e01/e01_multi.E01.gz`, `.E02.gz` | `ewfacquire -u -f encase6 -c none -S 1MiB -b 64` (two segments) |
| `e01/s01_smart.s01` | `ewfacquire -u -f smart -c deflate:fast -b 64` |
| `e01/ex01_deflate.Ex01` | `ewfacquire -u -f encase7-v2 -c deflate:best -b 64` from libewf-experimental-20260924 (`gen_ex01.sh`, built in the container; Debian's ewfacquire cannot write EWF2) |
| `vm/vmdk_sparse.vmdk.gz` | `qemu-img convert -O vmdk` (monolithicSparse) |
| `vm/vmdk_stream.vmdk.gz` | `qemu-img convert -O vmdk -o subformat=streamOptimized` |
| `vm/vmdk_flat.vmdk` | `qemu-img convert -O vmdk -o subformat=monolithicFlat` – descriptor only; the test creates `vmdk_flat-flat.vmdk` from the raw image |
| `vm/vmdk_split.vmdk`, `vm/vmdk_split-s001.vmdk.gz` | `qemu-img convert -O vmdk -o subformat=twoGbMaxExtentSparse` |
| `vm/vhd_dynamic.vhd.gz` | `qemu-img convert -O vpc -o subformat=dynamic` (size rounded to CHS; the rest must be zero) |
| `vm/vhd_fixed.vhd.gz` | `qemu-img convert -O vpc -o subformat=fixed,force_size=on` |
| `vm/vhdx_dynamic.vhdx.gz` | `qemu-img convert -O vhdx -o subformat=dynamic,block_size=1M` |
| `vm/qcow2_plain.qcow2.gz` | `qemu-img convert -O qcow2` |
| `vm/qcow2_compressed.qcow2.gz` | `qemu-img convert -O qcow2 -c -o compression_type=zlib` |
| `vm/qcow2_v2.qcow2.gz` | `qemu-img convert -O qcow2 -o compat=0.10` |
| `vm/vdi_dynamic.vdi.gz`, `vm/vdi_static.vdi.gz` | `qemu-img convert -O vdi` (dynamic or `-o static=on`), `gen_nested.sh` |
| `nested/nested_outer.img.gz` | FAT image with `VMs/alpha/alpha.vdi` (dynamic VDI), `VMs/beta/disk.vmdk` + `disk-s001.vmdk` (split VMDK) and `images/usb.img` (raw FAT image), `gen_nested.sh` (ADR 0038) |
| `aff4/aff4_*.aff4` | `gen_aff4.py` – own minimal writer following the AFF4 standard v1.0 (zip volume, `information.turtle`, `aff4:Map` + `aff4:ImageStream`, bevies with 12-byte index): `snappy` (map over everything), `lz4_map` (zero blocks → `aff4:Zero`), `deflate` (16 chunks per bevy), `zlib` (sparse map), `none` (only the first 256 KiB) |
| `aff4/pyaff4_logical.aff4` | pyaff4 0.34 (Python 3.12, `Container.createURN` + `writeLogicalStream`): logical image (AFF4-L) with `Ordner/grüsse.txt`, `eins.txt` (zip segments) and `Ordner/gross.bin` (1 500 000 bytes `i % 251`, ImageStream snappy); ADR 0061 |

## Archives and backups (`gen_files.py`)

| File | Content / purpose |
| --- | --- |
| `archive/ffs.tar`, `ffs.tar.gz` | PAX tar: file with pax mtime/atime/ctime, `./data/x.txt`, `../evil.txt` (must be missing), symlink (missing), hardlink inside (`hl.txt`, present) and to the outside (missing), duplicate entry `dup.txt` (last one wins), `big.bin` |
| `archive/ffs.zip` | deflate entry with DOS time, stored entry with extended timestamp, `../evil.txt`, directory, symlink (both missing) |
| `backup/itunes_db/` | iOS ≥ 10: `Manifest.plist` (not encrypted), `Manifest.db` with NSKeyedArchiver `MBFile` blobs, files under `<xx>/<sha1>`; 10 domains including unknown ones, plus directory, symlink, missing and `../` entries (all skipped) |
| `backup/itunes_mbdb/` | iOS < 10: `Manifest.mbdb` (version 5) with 3 files + directory, files flat as `<sha1>` |
| `backup/itunes_encrypted/` | `Manifest.plist` with `IsEncrypted = true` → `ImageError::Encrypted` |
| `backup/adb_compressed.ab` | `ANDROID BACKUP` v5, zlib-compressed tar with `apps/<pkg>/{_manifest,db,sp,f,r,c,ef,k}` and `shared/0/…` |
| `backup/adb_plain.ab` | the same uncompressed (v1) |
| `backup/adb_encrypted.ab` | header with `AES-256` → `ImageError::Encrypted` |

Negative cases (truncation at ~50 positions, bit errors in the header and randomly distributed) are
generated at run time from these files in `tests/containers.rs`; they must never lead to a
panic. Special cases for encryption, LVM and partition tables (EBR loops,
boot sector ≠ MBR) are unit tests with hand-built bytes in `src/partition.rs` and
`src/container/volume.rs`.

## Encrypted volumes (`crypt/`, ADR 0023)

Created with `crypt/generate.sh`: Docker (`--privileged`), `cryptsetup` 2.7 and dm-crypt write
the volume, i.e. an implementation independent of FLOW. Content of every volume: 256 KiB FAT12
(label `BUDDLER`) with `readme.txt` ("hallo buddler luks"), password `buddler-test`. Unused
LUKS1 key slots are zeroed so that the files stay small.

| File | Method |
| --- | --- |
| `crypt/luks1.img.gz` | LUKS1, `aes-xts-plain64` 256 bit, PBKDF2-SHA256 |
| `crypt/luks1-essiv.img.gz` | LUKS1, `aes-cbc-essiv:sha256` 256 bit, PBKDF2-SHA1 |
| `crypt/luks2.img.gz` | LUKS2, `aes-xts-plain64` 512 bit, Argon2id, 4096-byte sectors |

BitLocker cannot be created under Linux. The BitLocker tests build a volume in the test
itself (`crypt::bitlocker::tests::build`). A real image is checked with
`FLOWN6_TEST_BITLOCKER=<image> FLOWN6_TEST_BITLOCKER_KEY=password:… cargo test -p flown6-image
--test crypt -- --ignored`.
