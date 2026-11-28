# License: AGPL-3.0-or-later (written for FLOW; meta.license below).
# Origin: format knowledge from ALEAPP scripts/artifacts/googleMapsSearches.py (MIT,
#   commit ffd4b191810fcb4c41e8568ef16dc682f0a2d336): Google Maps keeps its recent search history in
#   files/new_recent_history_cache_search.cs as an 8-byte header followed by one protobuf message
#   (googleMapsSearches.py:20-21, `pb = arreglo[8:]`). The protobuf itself is decoded by the
#   description (`decode: { body: protobuf }`), not here.
# Kaitai features used: fixed-size byte field, size-eos byte field.
meta:
  id: gmm_recent_history_cache
  title: Google Maps recent history cache (.cs)
  license: AGPL-3.0-or-later
  endian: be
seq:
  - id: header
    size: 8
    doc: Header as stored; its meaning is not documented (ALEAPP skips it).
  - id: body
    size-eos: true
    doc: Protobuf message; field 1 repeats once per remembered search.
