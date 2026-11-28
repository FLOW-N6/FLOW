# License: AGPL-3.0-or-later (written for FLOW; meta.license below).
# Origin: written from publicly documented format facts of the Windows Recycle Bin metadata file
#   ($Recycle.Bin/<SID>/$I<id>.<ext>), format version 2 (Windows 10 and later): 8-byte version (2),
#   8-byte original file size, 8-byte FILETIME of the deletion, 4-byte length of the original path in
#   UTF-16 characters including the terminating NUL, then the path as UTF-16LE. Cross-checked against
#   Plaso plaso/parsers/recycler.yaml and recycler.py (Apache-2.0).
# Engine limits (FLOW Kaitai subset): no `if`/`switch-on`, so each format version has its own file and
#   the description picks one via `source.variants`; the `contents` signature rejects the other version.
#   The path keeps its terminating NUL character (a byte terminator cannot be used with UTF-16).
# Kaitai features used: meta.endian (le); contents; u8, u4; `type: str` with `size: <field> * <number>`
#   and `encoding: UTF-16LE`.
meta:
  id: windows_recycle_bin_i_v2
  title: Windows Recycle Bin metadata file ($I), format version 2
  license: AGPL-3.0-or-later
  endian: le
seq:
  - id: version
    contents: [2, 0, 0, 0, 0, 0, 0, 0]
  - id: file_size
    type: u8
    doc: Size of the deleted file in bytes (for a folder the size of its content).
  - id: deletion_time
    type: u8
    doc: FILETIME (100 ns since 1601-01-01 UTC) of the deletion.
  - id: path_length
    type: u4
    doc: Number of UTF-16 characters of the original path, including the terminating NUL.
  - id: original_path
    type: str
    size: path_length * 2
    encoding: UTF-16LE
