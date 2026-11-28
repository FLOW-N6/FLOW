# 0035 – Software write blocking in the Imager

Date: 2026-11-11 · Status: accepted · extends: 0021 (Creating disk images)

## Context

The Imager opens sources read-only (ADR 0021). That protects against writes by FLOW itself, not
against writes by the operating system:

- Windows mounts a connected disk immediately and may write to it while doing so (NTFS markers,
  `System Volume Information`, indexing service).
- Linux may replay the journal (ext4, NTFS) when auto-mounting.

This often happens before an acquisition even starts. Until now the Imager only showed whether the
operating system reports write protection, and recommended a hardware write blocker.

Requirement (2026-11-11): optional software write blocking, off by default.

## Decision

Two parts in `flown6-acquire::writeblock`, both optional and off by default.

### 1. During the acquisition (`Options::write_block`)

Before the source is opened, the **whole disk** is blocked; for a partition this means the disk and
all other partitions as well:

| System | Means | Scope |
|---|---|---|
| Linux | `ioctl(BLKROSET)` | Disk and all partitions |
| Windows | `IOCTL_DISK_SET_DISK_ATTRIBUTES` with `DISK_ATTRIBUTE_READ_ONLY`, `Persist = false` | Disk (`\\.\PhysicalDriveN`; for `\\.\E:` determined via the volume extents) |

- Afterwards FLOW checks whether the operating system reports the protection (Linux `BLKROGET`,
  Windows `IOCTL_DISK_IS_WRITABLE`). Only an explicit "write-protected" answer counts as
  confirmation (Windows: `ERROR_WRITE_PROTECT`); a disk that cannot be opened or queried is never
  reported as protected (fixed 2026-11-25: such an error used to count as confirmed). If the
  confirmation is missing, everything is reset and the acquisition does not start.
- If setting it fails (missing privileges, system disk), the acquisition does not start. Whoever
  explicitly chooses the protection should not end up acquiring without it unnoticed.
- System disks are refused: a write-protected system disk paralyses the running system.
- If a device is mounted read-write (Linux `/proc/self/mounts`), the report notes this. The file
  system may already have been changed in that case.
- After the acquisition, also on error or cancellation, the previous state is restored (`Guard`,
  also via `Drop`). Whatever was already write-protected before (e.g. by a hardware write blocker)
  stays unchanged.
- Files and existing images: nothing to block, they are only read (note, not an error).
- Report: `writeBlock` in `<image>.acquire.json` (set, means, devices, confirmed, already protected
  before, released, protection for new disks active, notes); in the text report the line
  "Software write blocking". The decrypted image (ADR 0023) gets the same entry.

### 2. For newly connected disks (`set_policy`)

Protection during the acquisition comes too late for what happens on connecting. For that there is a
system-wide switch that is turned on **before connecting** the exhibit:

- **Windows:**
  - `HKLM\SYSTEM\CurrentControlSet\Control\StorageDevicePolicies\WriteProtect = 1`: USB mass storage
    devices connected afterwards are write-protected.
  - Automatic mounting off (`IOCTL_MOUNTMGR_SET_AUTO_MOUNT`, like `mountvol /N`).
  - The previous state is kept under `HKLM\SOFTWARE\FLOW\WriteBlock` and restored when the switch is
    turned off.
  - Stays active across a reboot until it is turned off.
- **Linux:**
  - The udev rule `/run/udev/rules.d/00-flown6-writeblock.rules` sets new USB and SD/MMC block
    devices write-protected on `add` with `blockdev --setro`.
  - `UDISKS_IGNORE`/`UDISKS_AUTO=0` prevent automatic mounting.
  - The rule lives under `/run` and is gone after a reboot. That way a forgotten switch cannot block
    a system disk at boot.
- Applies only to devices connected after turning it on. The **target medium** must therefore be
  connected beforehand, otherwise it is write-protected as well (note in the Imager).

### Operation

- **Imager:** Under options there is the field "Software write blocking". In it:
  - the checkbox "Write-protect the source during acquisition" (off),
  - the line "Newly connected disks" with an on/off switch (off; only usable with administrator
    privileges).

  The summary shows the protection, the result view shows the report entry.
- **CLI:**
  - `flowN6 image create … --write-block`
  - `flowN6 image writeblock [status|on|off]` (with `--json`)
- **API:** `GET/POST /api/launcher/image/writeblock` (`{ "active": bool }`), `writeBlock` in the
  start job.

## Consequences

- Both need root or administrator privileges. Under Windows, FLOW already restarts as administrator
  for this today ("Restart as administrator"). Under Linux FLOW otherwise mostly runs without root;
  without root there is a clear error message.
- A hardware write blocker remains the recommended solution. The software protection only reduces
  the risk:
  - It depends on the operating system and its drivers.
  - It does not act retroactively.
  - Under Windows, `WriteProtect` only affects USB mass storage.
- macOS and other systems: not implemented (error message, status "not supported").
- New `windows-sys` features in `flown6-acquire`: `Win32_System_Registry`, `Win32_Security`.

## Tests

- Unit tests: content of the udev rule, file as source (not applicable, no error), summary.
- The Windows part compiles for `x86_64-pc-windows-gnu`. Real tests are still pending:
  - Linux with root: loop device or USB stick.
  - Windows as administrator: USB stick; check with `diskpart` → `attributes disk`.
