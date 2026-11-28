# 0050 – Thunderbird/mbox, images in data streams, stricter extension check

Date: 2026-11-12 · Status: accepted · extends: 0037 (hidden data, wrong extension), 0038 (images within images), 0040, 0049

## Context

Further gaps on Windows systems:

- **mbox**: Thunderbird IMAP mailboxes (`ImapMail/<server>/INBOX`) are in mbox format. FLOW's source
  kind `email` read only single `.eml/.emlx`; the mailbox stayed invisible.
- **Images in data streams**: A disk image (e.g. a BitLocker-encrypted VHDX) can be hidden as an
  NTFS data stream (`<file>:<stream>.vhdx`). The detection of images within images
  (ADR 0038) skipped all data streams – no hint, not even of the encryption.
- **Renamed text files**: A password stored in plain text can be disguised as an image
  (a `.txt` file renamed to `.bmp`). "Wrong file extension" (ADR 0037) did not check `.bmp`,
  because BMP has only a weak signature (`BM`); `.doc` and `.rtf` were missing as well.
- The OpenPGP reader (ADR 0040) took an 8-bit text file (legacy code page) for a
  symmetrically encrypted message.

## Decision

- **mbox** in the source kind `email`: if a file starts with a separator line `From …`, it is read as mbox
  (RFC 4155) – one row per message (separator line at the start of the file or after an empty line).
  Additional columns `mbox_offset`, `mozilla_status` and `deleted` (Thunderbird marks deleted,
  not yet compacted messages with bit 0x0008 in `X-Mozilla-Status`). Companion files in
  mailbox folders (`.msf`, `.dat`, `.html` …) yield no row instead of an error.
  New description `windows/org.mozilla.thunderbird/messages` (`ImapMail/**` and `Mail/**`, folder
  from the file name, account from the folder).
- **Images in data streams**: The detection of images within images also checks named NTFS data streams;
  extension (`.vhdx`, `.vmdk`, `.img` …) and minimum size keep `Zone.Identifier` & co. out. An
  encrypted image in a data stream now appears as a warning with a hint to `--unlock`.
- **Extension check**: `.bmp`, `.doc` (OLE2 or RTF) and `.rtf` must carry their signature. A
  weak signature (BMP `BM`, MP3 frames) clears a file with a matching extension, but does not accuse
  one – real BMPs stay inconspicuous.
- **OpenPGP binary** only under `.gpg/.pgp/.sig/.kbx` and only with a plausible first packet (version,
  algorithm, complete length); text files must have ASCII armor.

## Consequences

- Thunderbird mailboxes (also POP3 under `Mail/`) and every other mbox file that matches a description
  of the source kind `email` yield messages incl. deleted ones.
- Disguised disk images in data streams are found; cases with WSL/VM disks in data streams
  yield their files.
- Somewhat more hits in "Wrong file extension" for renamed text files.

## Checked

- Unit tests: mbox splitting incl. `>From` line and `X-Mozilla-Status`; extension check (text as
  `.bmp/.doc/.rtf`, real BMP, RTF and OLE2 under `.doc`); OpenPGP (8-bit text no hit, valid
  SKESK in `.gpg` is recognised). Descriptions pass `flowN6 validate`.
- On real Windows images: Thunderbird mailboxes incl. the *Deleted* folder; a VHDX in a data
  stream is reported as BitLocker-encrypted; among all `.bmp/.doc/.rtf` only disguised text
  files are newly flagged.
- Not covered: mbox above 512 MiB (read only up to that point), Thunderbird's new format
  "maildir" (one file per message, readable via the `.eml` logic, but without a description), Outlook PST/OST.
