# License: AGPL-3.0-or-later (written for FLOW; meta.license below).
# Origin: written from publicly documented format facts of the Windows Recycle Bin metadata file
#   ($Recycle.Bin/<SID>/$I<id>.<ext>), format version 1 (Windows Vista to 8.1): 8-byte version (1),
#   8-byte original file size, 8-byte FILETIME of the deletion, then the original path as UTF-16LE in a
#   fixed field of 520 bytes (260 characters), NUL-padded. Cross-checked against Plaso
#   plaso/parsers/recycler.yaml and recycler.py (Apache-2.0).
# Engine limits (FLOW Kaitai subset): no `if`/`switch-on`, so each format version has its own file and
#   the description picks one via `source.variants`; the `contents` signature rejects the other version.
#   The path keeps its NUL padding (`pad-right`/`terminator` work on bytes and would cut UTF-16 text).
# Kaitai features used: meta.endian (le); contents; u8; `type: str` with literal `size` and
#   `encoding: UTF-16LE`.
meta:
  id: windows_recycle_bin_i_v1
  title: Windows Recycle Bin metadata file ($I), format version 1
  license: AGPL-3.0-or-later
  endian: le
seq:
  - id: version
    contents: [1, 0, 0, 0, 0, 0, 0, 0]
  - id: file_size
    type: u8
    doc: Size of the deleted file in bytes (for a folder the size of its content).
  - id: deletion_time
    type: u8
    doc: FILETIME (100 ns since 1601-01-01 UTC) of the deletion.
  - id: original_path
    type: str
    size: 520
    encoding: UTF-16LE
