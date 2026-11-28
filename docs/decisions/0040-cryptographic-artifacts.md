# 0040 – Cryptographic artifacts: encrypted containers, keys and messages

Date: 2026-11-12 · Status: accepted · extends: 0038 (ESE, WOF), 0039 (Windows traces), 0023 (Volume decryption)

## Context

FLOW unlocks encrypted **volumes** (BitLocker/LUKS, ADR 0023), but did not make encrypted **files
and keys** visible. On Windows systems where encryption is used for anti-forensics, typical traces
sit side by side:

- files encrypted with **AESCrypt** (`*.aes`),
- BitLocker VHD containers (sometimes decoys) plus the **BitLocker recovery key TXT**,
- a **GnuPG keyring** (`pubring.kbx`) with the public keys of several parties including encryption
  subkeys, the (password-protected) private keys in `private-keys-v1.d/`, and **OpenPGP messages**
  encrypted to these subkeys.

For the sequence of events (who can decrypt what, which containers exist, to whom a message went)
manual work with `gpg`, a hex editor and AESCrypt was needed. FLOW showed none of it.

Scope: close the gaps where sensible; special cases that will remain manual work are excluded.

## Decision

A new source kind `crypto` with its own reader in `flown6-engine` (own implementation based on the
public format descriptions, no third-party code) and five descriptions in the catalog under
`windows/Crypto/`. The reader **decrypts nothing**; it makes visible *what* is encrypted and *with
which key*. The actual decryption remains `--unlock` (volumes, ADR 0023) or manual work (passwords,
private keys).

### `kind: crypto` (`crypto.rs`)

One reader assigns a file to a format by its content and returns one record per object. Covered:

- **AESCrypt** (`.aes`, magic `AES\x01`/`\x02`): version and creating tool from the `CREATED_BY`
  extension.
- **OpenPGP** (RFC 4880/9580), ASCII armor *and* binary, also several armor blocks per file (a
  `Keys.txt` can contain keys **and** a message):
  - public and secret keys → one record per key and user ID with key ID, **v4 fingerprint**
    (SHA-1 over the public key packet), algorithm and curve (Ed25519, Curve25519, NIST P-256/384/521,
    RSA, DSA, ECDH/ECDSA/EdDSA), user ID and e-mail, creation and – from the self-signature – expiry;
  - encrypted messages → one record per recipient (public-key session key, tag 1: key ID and
    algorithm; a hidden key ID `00..0` is marked as such) or one symmetric record.
- **GnuPG keybox** (`pubring.kbx`): the embedded OpenPGP keyblock of each blob.
- **GnuPG private key** (`private-keys-v1.d/*.key`, S-expression): keygrip (file name), algorithm and
  curve, whether password-protected and with which protection scheme (e.g. `openpgp-s2k3-ocb-aes`),
  without decrypting the key material.
- **BitLocker recovery key** (`.TXT`, UTF-16): identifier (GUID) and the 48-digit key – directly
  usable for `run --unlock recovery:<key>`.

A file can produce several records; the row column `item_id` (`<file name>:<nr>`) is unique per file.
Empty files or files consisting only of zeros produce no row.

### Descriptions (`windows/Crypto/`)

- `openpgp_keys` (`**/*.{asc,gpg,pgp,kbx,txt}`, `where format=openpgp_(public|secret)_key`),
- `openpgp_messages` (`**/*.{asc,gpg,pgp,txt}`, `where format=openpgp_message`),
- `gnupg_private_keys` (`**/private-keys-v1.d/*.key`),
- `aescrypt_files` (`**/*.aes`),
- `bitlocker_recovery_keys` (`**/BitLocker*.{TXT,txt}`).

Category: `credentials` (keys, messages, recovery keys) or `device_info` (AESCrypt containers). The
`.txt` globs do read all text files, but the reader discards non-crypto files after a few string
checks; the run over a real Windows image stayed fast.

### Fixtures

Synthetic, with an own writer `tools/fixtures/make_crypto_fixtures.py`: AESCrypt file, OpenPGP keys
(with computed fingerprint and expiry from the self-signature), OpenPGP message (PKESK), GnuPG keybox,
GnuPG private key and a BitLocker key (UTF-16). The generator computes the fingerprints and writes
them into the ground truth, so the reader has to reproduce them. Values invented (user quorvin,
`example.invalid`, documentation addresses).

## Consequences

- Windows images (and every system with GnuPG/AESCrypt/BitLocker) now show encrypted files, keys and
  messages as an artifact kind of their own. An investigator sees without third-party tools who can
  decrypt which message and which containers need keys.
- Compatible with the canonical data layer: only existing categories (`credentials`, `device_info`).
- Limit: the reader does not decrypt. Passwords (AESCrypt, GnuPG passphrase) and actually opening
  asymmetrically encrypted messages remain manual work, or `--unlock` for volumes.

## Checked

- Unit tests for AESCrypt, BitLocker text and GnuPG S-expression; all five descriptions pass
  `flowN6 validate` (schema, fixture, ground truth, determinism, PII, CASE). Whole catalog: 462
  descriptions green.
- Against a real Windows 10 image with encryption traces: the reader found GnuPG keyrings with
  public keys and encryption subkeys, password-protected private keys, AESCrypt files with the
  creating tool, BitLocker recovery key files and OpenPGP messages with their recipient key IDs. The fingerprints and recipient key IDs match
  `gpg --list-packets` / `gpg --list-keys` (comparison tool, not shipped).
- Not covered (still manual work): decryption of password-protected containers and keys,
  VeraCrypt/TrueCrypt (no magic, only an entropy heuristic), PGP v3 keys (RSA, old), S/MIME and
  PKCS#12 containers, keys in browsers/keychains.
