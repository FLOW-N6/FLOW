# License: AGPL-3.0-or-later (written for FLOW; meta.license below).
# Origin: written from format facts. Record layout from Plaso (Apache-2.0)
#   https://github.com/log2timeline/plaso commit ee5a0ab4f7af07f61b0554ba8edc0700514efc5a,
#   plaso/parsers/utmp.yaml lines 171-203 (macosx_utmpx_entry, little-endian, 628 bytes) and
#   plaso/parsers/utmpx.py lines 54-57, 97-144, 159 (first record is a signature record with user
#   "utmpx-1.00" and type 10; supported types 0-11; strings are NUL-terminated).
#   Type names follow the public <utmpx.h> constants of macOS (facts only).
# Kaitai features used (FLOW engine subset): meta.endian (le); top-level seq; repeat: eos; field `size`
#   on a user-type field (sized substream, 628 bytes per record); nested user types; integer types s2, s4,
#   u4; `type: str` with `size`, `encoding: UTF-8` and `pad-right: 0`; raw bytes with `size`; `enum` on an
#   integer field. Not used: instances, process, if, switch-on, expressions other than literal sizes.
meta:
  id: macos_utmpx
  title: utmpx login record file, macOS
  license: AGPL-3.0-or-later
  endian: le
seq:
  - id: records
    size: 628
    type: record
    repeat: eos
types:
  record:
    seq:
      - id: user
        type: str
        size: 256
        encoding: UTF-8
        pad-right: 0
      - id: terminal_id
        type: u4
      - id: line
        type: str
        size: 32
        encoding: UTF-8
        pad-right: 0
      - id: pid
        type: u4
      - id: ut_type
        type: s2
        enum: entry_type
      - id: padding1
        type: s2
      - id: tv
        type: timeval
      - id: host
        type: str
        size: 256
        encoding: UTF-8
        pad-right: 0
      - id: padding2
        size: 64
  timeval:
    seq:
      - id: sec
        type: s4
      - id: usec
        type: s4
enums:
  entry_type:
    0: empty
    1: run_lvl
    2: boot_time
    3: old_time
    4: new_time
    5: init_process
    6: login_process
    7: user_process
    8: dead_process
    9: accounting
    10: signature
    11: shutdown_time
