"""Waze (iOS) fixture: Documents/user.db (status: tested value checks in truth/com.waze.iphone/26.5).

Structure from `flowN6 inspect` of an iOS 26.5 app container: PLACES (address, coordinates as integer micro-degrees,
created/updated Unix seconds), FAVORITES and RECENTS pointing to PLACES via place_id (Unix seconds, 0 = never),
METADATA (key/value). Only tables the description reads plus SHARED_PLACES are created. All values are invented;
coordinates lie in the test rectangle (lat/lon 0..1).
"""

from seedlib import sqlite_db_v, t, unix, write_synth_truth

PACKAGES: list[str] = []          # value checks are written by generate()
PKG = "com.waze.iphone"
VER = "26.5"
APP = "private/var/mobile/Containers/Data/Application/00000000-0000-4000-8000-0000000000d1"

DDL = """
CREATE TABLE IF NOT EXISTS 'PLACES' (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT, street TEXT, city TEXT, state TEXT, country TEXT,
  house TEXT, longitude INTEGER, latitude INTEGER, venue_id TEXT, created_time INTEGER, updated_time INTEGER, routing_context TEXT,
  is_residential INTEGER DEFAULT NULL);
CREATE TABLE IF NOT EXISTS 'FAVORITES' (id INTEGER PRIMARY KEY AUTOINCREMENT, place_id INTEGER, name TEXT, created_time INTEGER,
  modified_time INTEGER, rank INTEGER, type INTEGER DEFAULT 0, server_id INTEGER DEFAULT -1, access_time INTEGER DEFAULT 0,
  waypoint_access_time INTEGER DEFAULT 0);
CREATE TABLE IF NOT EXISTS 'RECENTS' (id INTEGER PRIMARY KEY AUTOINCREMENT, place_id INTEGER, name TEXT, created_time INTEGER,
  access_time INTEGER, type INTEGER DEFAULT 0, string_context TEXT, image_id TEXT, waypoint_access_time INTEGER,
  should_confirm_location_update INTEGER DEFAULT 0);
CREATE TABLE IF NOT EXISTS 'SHARED_PLACES' (id INTEGER PRIMARY KEY AUTOINCREMENT, place_id INTEGER, type INTEGER, name TEXT, shared_id TEXT,
  owner_id TEXT, created_time INTEGER, access_time INTEGER, share_time INTEGER, modified_time INTEGER, server_id INTEGER DEFAULT -1,
  is_in_meeting INTEGER DEFAULT 0);
CREATE TABLE IF NOT EXISTS 'METADATA' (key TEXT PRIMARY KEY, value TEXT);
"""


def generate() -> None:
    home_t, cafe_t, cafe_used = unix(t(12, 18, 5, month=10)), unix(t(20, 9, 0, month=10)), unix(t(21, 17, 40, month=10))
    sqlite_db_v(PKG, VER, f"{APP}/Documents/user.db", DDL, {
        "PLACES": [
            {"id": 1, "name": "", "street": "Lantern Row", "city": "Port Ellery", "state": "ZZ", "country": "Nowhere", "house": "12",
             "longitude": 456789, "latitude": 123456, "venue_id": "venue.000000000.0001", "created_time": home_t, "updated_time": home_t,
             "routing_context": "", "is_residential": 1},
            {"id": 2, "name": "Driftwood Cafe", "street": "Harbour Lane", "city": "Port Ellery", "state": "ZZ", "country": "Nowhere",
             "house": "3", "longitude": 567890, "latitude": 234567, "venue_id": "venue.000000000.0002", "created_time": cafe_t,
             "updated_time": cafe_t, "routing_context": "", "is_residential": 0},
        ],
        "FAVORITES": [{"id": 1, "place_id": 1, "name": "Home", "created_time": home_t, "modified_time": home_t, "rank": 256, "type": 1,
                       "server_id": 900000000000000001, "access_time": 0, "waypoint_access_time": 0}],
        "RECENTS": [{"id": 1, "place_id": 2, "name": "Driftwood Cafe", "created_time": cafe_t, "access_time": cafe_used, "type": 0,
                     "string_context": "", "image_id": "", "waypoint_access_time": 0}],
        "METADATA": [{"key": "PLACES_DB_VERSION", "value": "23"}],
    })
    pl = "ios/com.waze.iphone/places"
    write_synth_truth(PKG, VER, [pl], [
        {"artifact": pl, "match": {"id": "1"}, "expect": {
            "name": None, "street": "Lantern Row", "house": "12", "city": "Port Ellery", "latitude": 0.123456, "longitude": 0.456789,
            "created": "2026-10-12T18:05:00Z", "favorite": "Home", "favorite_type": 1, "favorite_created": "2026-10-12T18:05:00Z",
            "favorite_used": None, "recent_used": None, "residential": True}},
        {"artifact": pl, "match": {"id": "2"}, "expect": {
            "name": "Driftwood Cafe", "favorite": None, "recent": "Driftwood Cafe", "recent_used": "2026-10-21T17:40:00Z",
            "latitude": 0.234567, "longitude": 0.567890, "residential": False}},
    ])


if __name__ == "__main__":
    generate()
