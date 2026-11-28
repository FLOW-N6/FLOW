# License: CC0-1.0 (meta.license below, unchanged from the source file).
# Origin: Kaitai Struct format gallery, https://github.com/kaitai-io/kaitai_struct_formats
#   path log/glibc_utmp.ksy, commit f38fd7de89aa6cc171624ba08a0647e06e2ade47, license CC0-1.0 (per-file meta.license).
# Modifications for FLOW (2026-10-28): added `pad-right: 0` to the four `str` fields so NUL padding is
#   stripped; added this comment block. Structure, sizes, types and enum are unchanged. Cross-checked against
#   Plaso plaso/parsers/utmp.yaml lines 43-83 (32-bit little-endian glibc layout, 384-byte records).
# Kaitai features used (the FLOW engine subset needed for this file):
#   meta.endian (le); top-level seq; repeat: eos; field `size` on a user-type field (sized substream,
#   0x180 bytes per record); nested user types (types.record, types.timeval); integer types s4 and u4;
#   `type: str` with `size`, `encoding: UTF-8` and `pad-right: 0`; raw bytes field with `size` and no type;
#   `enum` on an integer field (enums.entry_type); `doc`, `xref`, `tags`, `title` are documentation only.
#   Not used: instances, process, if, switch-on, expressions other than literal sizes.
meta:
  id: glibc_utmp
  title: utmp log file, Linux/glibc version
  xref:
    wikidata: Q3570128
  tags:
    - linux
    - log
  license: CC0-1.0
  endian: le
seq:
  - id: records
    size: 0x180
    type: record
    repeat: eos
types:
  record:
    seq:
      - id: ut_type
        type: s4
        doc: Type of login
        enum: entry_type
      - id: pid
        type: s4
        doc: Process ID of login process
      - id: line
        type: str
        encoding: UTF-8
        pad-right: 0
        size: 32
        doc: Devicename
      - id: id
        type: str
        encoding: UTF-8
        pad-right: 0
        size: 4
        doc: Inittab ID
      - id: user
        type: str
        encoding: UTF-8
        pad-right: 0
        size: 32
        doc: Username
      - id: host
        type: str
        encoding: UTF-8
        pad-right: 0
        size: 256
        doc: Hostname for remote login
      - id: exit
        type: u4
        doc: Exit status of a process marked as DEAD_PROCESS
      - id: session
        type: s4
        doc: Session ID, used for windowing
      - id: tv
        type: timeval
        doc: Time entry was made
      - id: addr_v6
        size: 16
        doc: Internet address of remote host
      - id: reserved
        size: 20
  timeval:
    seq:
      - id: sec
        type: u4
        doc: Seconds
      - id: usec
        type: s4
        doc: Microseconds
enums:
  entry_type:
    0: empty
    1: run_lvl
    2: boot_time
    3: new_time
    4: old_time
    5: init_process
    6: login_process
    7: user_process
    8: dead_process
    9: accounting
