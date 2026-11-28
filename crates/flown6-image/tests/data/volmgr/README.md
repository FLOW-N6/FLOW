# Test data for volume managers (`tests/volmgr.rs`)

Created with `generate.sh` in Docker (`debian:trixie`, `--privileged`, loop devices, device
mapper and MD of the host kernel): lvm2 2.03.31, thin-provisioning-tools 1.1.0, mdadm 4.4,
cryptsetup 2.7.5, e2fsprogs 1.47.2, dosfstools 4.2. Standard content of every file system:
`hello.txt` ("Hello, Wombyte!"), `big.bin` (pattern from `fs/scripts/make_tree.py`),
`dir1/dir2/nested.txt`. Extent size 64 KiB, metadata area 1 MiB (LUKS: 128 KiB).

| File | Content |
| --- | --- |
| `lvm-single.img.gz` | 12 MiB, one PV, VG `vg0`: `root` (ext4, changed after the snapshot: `hello.txt`/`new.txt` = "changed"), `data` (FAT, two segments, `tmp` in between), `stripe` (FAT, two stripes of 4 KiB on the same PV, via `vgcfgrestore`), thin pool `pool` + thin LV `thin` (FAT), old COW snapshot `snap` of `root` (state before the change), deleted LV `gone` (FAT, `gone.txt`) only in older metadata |
| `lvm-raid1-a.img.gz`, `lvm-raid1-b.img.gz` | 4 MiB each, the two PVs of VG `vgr`: `mir` (raid1), `oldmir` (mirror, log in memory), `onb` (linear only on PV b → warning on a) |
| `luks-lvm.img.gz` | 3 MiB LUKS2 (password `buddler-test`, PBKDF2) → PV → VG `vgc` → `root` (ext4 without `big.bin`) |
| `md-raid1-090/-10/-11/-12.img.gz` | one member each of a RAID 1 of 2 × 3 MiB, superblock 0.90/1.0/1.1/1.2 (name `data`, 1.0 with ext4, otherwise FAT) |
| `md-raid10-n2.img.gz` | one member of a RAID 10 `n2` of 2 members (complete copy) |
| `md-raid0.img.gz` | one member of a RAID 0 of 2 members (warning "1 missing") |

The LDM disk is built in the test according to the specification (`ldm_sample` in `tests/volmgr.rs`,
FAT from `raw/fat.img.gz`).
