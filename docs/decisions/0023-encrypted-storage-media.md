# 0023 – Detect encrypted storage media and decrypt them with a known key

Date: 2026-11-09 · Status: accepted · changes: 0002 (encrypted volumes were rejected) ·
extends: 0021 (Imager)

## Context

Until now `flown6-image` rejected encrypted volumes (`ImageError::Encrypted`, ADR 0002). In
practice, however, a key is often available: a password from the interview, a recovery key from the
Microsoft account or AD, a startup key on a USB stick, a volume key from a RAM dump.
Wanted: detect encryption automatically, in the Imager and in Processing, and decrypt with a known
key. In the Imager one should be able to choose whether the encrypted image, the decrypted image or
both are created.

## Decision

**New module `flown6_image::crypt`**, pure Rust (ADR 0002), read-only. It decrypts while
reading; a decrypted copy on disk is never created.

| Scheme | Detection | Decryption | Key |
| --- | --- | --- | --- |
| BitLocker (Windows 7+, also To Go) | boot sector `-FVE-FS-` or `MSWIN4.1` + BitLocker GUID | AES-CBC 128/256 with and without Elephant diffuser, XTS-AES 128/256 | password, recovery key (48 digits), startup key `.BEK`, FVEK (hex); suspended protection (clear key) without input |
| LUKS1 | `LUKS\xba\xbe`, version 1 | AES with `xts-plain64`, `xts-plain`, `cbc-essiv:<hash>`, `cbc-plain64`, `cbc-plain`, `ecb`; PBKDF2 with SHA-1/256/512 | password, key file, master key (hex) |
| LUKS2 | as LUKS1, version 2 (JSON metadata) | as LUKS1, Argon2i/Argon2id or PBKDF2, sector sizes up to 4096 | as LUKS1 |
| Apple CoreStorage (FileVault before APFS) | signature, partition type | no, reported | – |
| BitLocker under Vista (metadata version 1) | yes | no, reported | – |

Not decrypted are VeraCrypt/TrueCrypt (out of scope; not detectable without a signature),
FileVault on APFS (separate stage, later), Opal hardware encryption, other LUKS ciphers (Serpent,
Twofish) and BitLocker protection by TPM alone, because that requires the device itself.

- **Key specification** (same in CLI and UI): `[TARGET=]KIND:VALUE` with `password`, `recovery`,
  `bek`/`keyfile` (file path), `key` (hex). The target is optional, e.g. `p2`, `whole` or the
  volume ID. Every specification without a target is tried on all encrypted volumes.
- **Keys are never stored and never output.** They are absent from reports
  (`*.acquire.json/txt`, `run.json`), from status files (ADR 0014), from the log and from the
  response to the UI. `Credential` prints itself in `Debug` format as `password:***`. The
  report only records the scheme, identifier, existing protector types and *with what* it was
  unlocked. For a new run the key must be entered again. If explicitly wanted, passing it as a
  CLI argument is allowed; it then only ends up in the shell history.
- **Read layer:** `VolumeSource` unlocks encrypted volumes before file system detection;
  `kind()` shows the scheme in the chain, e.g. `e01+mbr+bitlocker+ntfs`. If a partition stays
  locked without a matching key, only it is skipped and reported (`warnings()`). If nothing at all
  is readable, the result is `Encrypted` (no key) or `KeyRejected` (key does not match).
  `ImageSource::encrypted()` returns the volumes with their status for the report and the UI.
- **Processing** (CLI `--unlock` on every command that opens an image – addendum 2026-11-26: no longer
  global, so the other commands neither list it nor read keys from `FLOWN6_UNLOCK`; UI "Encryption" below the
  image): Detection reports encrypted volumes and asks for the key. The run opens
  the image with the key; `run.json` contains the volumes with status under `image.encrypted`.
  FLOW Explore opens a case whose image is locked without a key without the image and reports this.
- **Imager** (`flowN6 image create --unlock … --decrypt none|only|both`, `flowN6 image scan`;
  UI: section "Encryption" after choosing the source):
  - `none` (default): the image as on the storage medium. Detected encryption is noted in the
    report.
  - `only`: only the decrypted image, read directly from the source; automatic repair
    (ADR 0021) works as for any source.
  - `both`: first the image as on the storage medium, then `<name>-decrypted` **from that
    image**. This is faster and spares a damaged storage medium. Both images have their own
    hashes and verification; the reports reference each other (`related`).
  - **The decrypted image is the whole storage medium** with the same partition table and
    size; only the unlocked volumes are replaced by their plaintext. If a LUKS volume is
    smaller than its partition, zeros follow. With BitLocker the metadata areas read as
    zeros, and the relocated first sectors are back at the start. The hashes apply to this
    decrypted view, not to the storage medium; the report says so.
  - Pipelines (Processing, FLOW Identify) run on the decrypted image if there is one.
- **Already unlocked drives:** Under Windows the device list shows the drives
  (`\\.\D:`) below their storage medium. An unlocked BitLocker drive is marked because it
  delivers plaintext. Under Linux, unlocked dm-crypt volumes (`/dev/mapper/…`) appear. A
  hint explains that an image of it is the decrypted volume and not the storage medium.

## Verified

- **BitLocker To Go**: real USB stick, encrypted with Windows 11 (AES-128-CBC,
  password + recovery key). The raw image was acquired with `flowN6 image create` under Windows as
  administrator. Checked: the password unlocks, NTFS is read, file contents match
  (image signatures), a wrong password is rejected. `--decrypt both` produces the encrypted
  image with the same hash as the Windows acquisition and a decrypted E01 (`ewfverify`:
  SUCCESS). Processing on the decrypted image yields a case. The test
  `real_bitlocker_image` runs against such an image when `FLOWN6_TEST_BITLOCKER` is set.
- **BitLocker synthetic**: CBC and XTS with password and recovery key, relocated header,
  hidden metadata, reads across sector boundaries, whole storage medium with partition. The
  Elephant diffuser is only checked as a round trip.
- **LUKS**: three images, written with `cryptsetup` 2.7 through real dm-crypt
  (`tests/data/crypt/generate.sh`): LUKS1 XTS/PBKDF2-SHA256, LUKS1 CBC-ESSIV/PBKDF2-SHA1, LUKS2
  XTS-512/Argon2id with 4096-byte sectors. Each with password, key file, wrong key and
  missing key. This showed that dm-crypt counts the IV in 512-byte units even with 4096-byte
  sectors.
- **Building blocks:** XTS against IEEE P1619 vector 2, AES-CCM against OpenSSL.
- **UI:** Imager (locked, wrong password, unlocked, choice encrypted/decrypted/
  both) and Processing (locked → unlocked) in the browser; server test for detection, unlocking
  and a run, checking that the key is in no file.

Not yet verified: BitLocker recovery key, `.BEK` startup key and XTS on real storage media
(only checked synthetically so far), BitLocker with 4096-byte sectors, the drive list under
Windows in operation.

## Consequences

- New dependency `argon2` (RustCrypto, MIT OR Apache-2.0) for LUKS2. `aes`, `pbkdf2`, `sha1`,
  `sha2`, `serde_json` were already in the workspace.
- The crypto crates are optimised in the debug profile as well, because 2^20 SHA-256 rounds
  (BitLocker) would otherwise make tests take minutes.
- `ImageError` has the new variant `KeyRejected`; the text of `Encrypted` now points to
  `--unlock` instead of "not a goal of FLOW".
- FLOW Identify does not yet open encrypted images with a key. After an Imager pipeline
  it gets the decrypted image.
