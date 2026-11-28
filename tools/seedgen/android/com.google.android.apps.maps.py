"""Seed fixtures for com.google.android.apps.maps: da_destination_history and gmm_myplaces.db.

Columns after ALEAPP googlemaplocation.py (:38-40) and googleMapsGmm.py (:158-161).
Coordinates are inside the PII test rectangle (lat 0..1, lon 0..1), stored E6-scaled.
The sync_item protobuf is a short synthetic byte string, not a real Maps record.
All values synthetic.
"""

from _common import report, sqlite_fixture, unix_ms

PKG = "com.google.android.apps.maps"
BASE = "data/data/com.google.android.apps.maps/databases"

DEST_SCHEMA = """
CREATE TABLE android_metadata (locale TEXT);
CREATE TABLE destination_history (time INTEGER, dest_lat INTEGER, dest_lng INTEGER, dest_title TEXT,
  dest_address TEXT, dest_token TEXT, source_lat INTEGER, source_lng INTEGER);
"""

PLACES_SCHEMA = """
CREATE TABLE sync_item (corpus INTEGER, key_string TEXT, timestamp INTEGER, merge_key INTEGER,
  feature_fprint TEXT, latitude INTEGER, longitude INTEGER, is_local INTEGER, sync_item BLOB,
  PRIMARY KEY (corpus, key_string));
"""


def main() -> None:
    dest = [
        dict(time=unix_ms(6, 1, 8, 12), dest_lat=512345, dest_lng=623456, dest_title="Old Mill Bakery",
             dest_address="1 Flour Lane, Testtown", dest_token="tok1", source_lat=500100, source_lng=600200),
        dict(time=unix_ms(6, 3, 17, 30), dest_lat=534000, dest_lng=611000, dest_title="Harbour Library",
             dest_address="22 Quay Road, Testtown", dest_token="tok2", source_lat=512345, source_lng=623456),
        dict(time=unix_ms(6, 7, 9, 5), dest_lat=498765, dest_lng=587654, dest_title="Testtown Station",
             dest_address="Station Square, Testtown", dest_token="tok3", source_lat=534000, source_lng=611000),
    ]
    places = [
        dict(corpus=14, key_string="1:home", timestamp=unix_ms(2, 14, 10), latitude=512345, longitude=623456,
             is_local=0, sync_item=b"\x32\x0a\x3a\x04Home\x12\x02Q1"),
        dict(corpus=14, key_string="2:work", timestamp=unix_ms(2, 14, 10, 5), latitude=534000, longitude=611000,
             is_local=0, sync_item=b"\x32\x0a\x3a\x04Work\x12\x02Q2"),
        dict(corpus=11, key_string="3:saved", timestamp=unix_ms(4, 20, 19), latitude=498765, longitude=587654,
             is_local=1, sync_item=b"\x32\x0b\x3a\x05Kiosk\x12\x02Q3"),
    ]
    report([
        sqlite_fixture(PKG, f"{BASE}/da_destination_history", DEST_SCHEMA, {"destination_history": dest}),
        sqlite_fixture(PKG, f"{BASE}/gmm_myplaces.db", PLACES_SCHEMA, {"sync_item": places}),
    ])


if __name__ == "__main__":
    main()
