# License: AGPL-3.0-or-later (written for FLOW; meta.license below).
# Origin: written from publicly documented format facts of Apple's Cookies.binarycookies (CFNetwork):
#   file = "cook" magic, big-endian page count and page sizes, then the pages; a page = header
#   00 00 01 00, little-endian cookie count and cookie offsets, 4 zero bytes, then the cookie records;
#   a cookie record = little-endian size, flags, offsets of domain/name/path/value/comment strings,
#   expiry and creation as little-endian doubles in Cocoa seconds (since 2001-01-01), then the
#   NUL-terminated strings domain, name, path, value. The checksum, footer and trailing plist after the
#   pages are not parsed.
# Engine limits (FLOW Kaitai subset, no `instances`/`pos`/`if`): pages and cookies are read in
#   sequence instead of via the offset tables, so this assumes the usual layout (cookies stored
#   back-to-back after the offset table, strings in the order domain, name, path, value, no port field).
# Kaitai features used: meta.endian (le); contents; u4be/u4/f8; repeat: expr with a field name;
#   user types; `size: <field> - <number>` substream; strz with encoding.
meta:
  id: apple_binarycookies
  title: Apple Cookies.binarycookies (CFNetwork cookie store)
  license: AGPL-3.0-or-later
  endian: le
  encoding: UTF-8
seq:
  - id: magic
    contents: [0x63, 0x6f, 0x6f, 0x6b]
  - id: num_pages
    type: u4be
  - id: page_sizes
    type: u4be
    repeat: expr
    repeat-expr: num_pages
  - id: pages
    type: page
    repeat: expr
    repeat-expr: num_pages
types:
  page:
    seq:
      - id: page_header
        contents: [0x00, 0x00, 0x01, 0x00]
      - id: num_cookies
        type: u4
      - id: cookie_offsets
        type: u4
        repeat: expr
        repeat-expr: num_cookies
      - id: page_footer
        type: u4
      - id: cookies
        type: cookie_record
        repeat: expr
        repeat-expr: num_cookies
  cookie_record:
    seq:
      - id: size
        type: u4
      - id: body
        type: cookie
        size: size - 4
  cookie:
    seq:
      - id: version
        type: u4
      - id: flags
        type: u4
      - id: has_port
        type: u4
      - id: domain_offset
        type: u4
      - id: name_offset
        type: u4
      - id: path_offset
        type: u4
      - id: value_offset
        type: u4
      - id: comment_offset
        type: u4
      - id: comment_url_offset
        type: u4
      - id: expiry
        type: f8
      - id: creation
        type: f8
      - id: domain
        type: strz
      - id: name
        type: strz
      - id: path
        type: strz
      - id: value
        type: strz
