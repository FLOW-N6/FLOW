"""Google Maps (iOS) fixture: SemanticLocation/odlh-storage.db (semantic_segment_table) as read by
iLEAPP scripts/artifacts/googleMaps.py (MIT). semantic_segment is a minimal protobuf with E7 coordinates
at field path 3.1.4.5 (fields 1 and 2 of the innermost message), inside the test rectangle."""

from seedlib import COORDS, UUID1, sqlite_db, t, unix, unix_ms

PACKAGES = ["com.google.Maps"]

DDL = """
CREATE TABLE semantic_segment_table (segment_id TEXT, start_timestamp_seconds INTEGER, end_timestamp_seconds INTEGER,
  timestamp_millis INTEGER, segment_type INTEGER, semantic_segment BLOB, shown_in_timeline INTEGER, is_finalized INTEGER,
  hierarchy_level INTEGER, obfuscated_gaia_id TEXT);
"""


def varint(n: int) -> bytes:
    out = b""
    while True:
        b = n & 0x7F
        n >>= 7
        if n:
            out += bytes([b | 0x80])
        else:
            return out + bytes([b])


def ld(field: int, payload: bytes) -> bytes:
    return varint((field << 3) | 2) + varint(len(payload)) + payload


def segment(lat: float, lon: float) -> bytes:
    point = varint(1 << 3) + varint(int(lat * 1e7)) + varint(2 << 3) + varint(int(lon * 1e7))
    return ld(3, ld(1, ld(4, ld(5, point))))


def generate() -> None:
    rows = []
    for i, (s, e, ty) in enumerate([(t(11, 8, month=4), t(11, 9, month=4), 1), (t(11, 9, month=4), t(11, 9, 40, month=4), 2),
                                    (t(11, 9, 40, month=4), t(11, 17, month=4), 1)]):
        rows.append({"segment_id": f"0000000000000{i + 1:03d}", "start_timestamp_seconds": unix(s), "end_timestamp_seconds": unix(e),
                     "timestamp_millis": unix_ms(e) + 1000, "segment_type": ty,
                     "semantic_segment": segment(*COORDS[i]) if ty == 1 else ld(3, b""), "shown_in_timeline": 1, "is_finalized": 1,
                     "hierarchy_level": 0, "obfuscated_gaia_id": "000000000000000000001"})
    sqlite_db("com.google.Maps", f"private/var/mobile/Containers/Data/Application/{UUID1}/Library/Application Support/SemanticLocation/odlh-storage.db",
              DDL, {"semantic_segment_table": rows})
