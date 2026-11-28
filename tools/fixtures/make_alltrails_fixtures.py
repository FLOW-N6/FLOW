#!/usr/bin/env python3
"""Generates synthetic AllTrails data (com.alltrails.alltrails, Android): databases/alltrails with the
tables maps, locations, trails, users, trackpoints and SearchHistoryItem in the columns observed on a real
device. trackpoints.lat/lng are microdegrees (integer), locations.lat/lng degrees;
maps.created_at occurs in the observed ISO variants (without seconds, with fractions, with
offset and zone name in square brackets).
Usage: make_alltrails_fixtures.py <catalog-dir>. All values made up (user quorvin), coordinates
in the test rectangle 0..1.
"""
import json, sqlite3, sys
from datetime import datetime, timezone
from pathlib import Path

PKG = "com.alltrails.alltrails"
DB = "data/data/com.alltrails.alltrails/databases/alltrails"

SCHEMA = """
CREATE TABLE android_metadata (locale TEXT);
CREATE TABLE maps (_id INTEGER PRIMARY KEY, remote_id INTEGER, created_at TEXT, updated_at TEXT, type STRING, slug STRING, name STRING, description STRING, user_id INTEGER, location_id INTEGER, bounds_id INTEGER, trail_id INTEGER, is_marked_for_deletion INTEGER, is_marked_for_modification INTEGER, original_map_remote_id INTEGER, is_private INTEGER, description_source STRING, photo_count INTEGER NOT NULL, privacy_level STRING, detail_level INTEGER, splits_json TEXT, rating INTEGER, activity_id INTEGER, review_comment TEXT, data_uid TEXT NOT NULL, summary_stats_json TEXT);
CREATE TABLE locations (_id INTEGER NOT NULL PRIMARY KEY, lat double precision, lng double precision, coslatrad double precision, coslngrad double precision, sinlatrad double precision, sinlngrad double precision, city TEXT, region TEXT, region_name TEXT, country_name TEXT, country TEXT, postal_code TEXT, addr1 TEXT, addr2 TEXT, map_id INTEGER, city_id NUMBER);
CREATE TABLE trails (_id INTEGER NOT NULL PRIMARY KEY, remote_id INTEGER NOT NULL, slug TEXT, created_at TEXT, updated_at TEXT, name TEXT NOT NULL, overview TEXT, popularity double precision, route_type_id INTEGER, location_id INTEGER, default_photo_id INTEGER, default_activity_id INTEGER, default_map_id INTEGER, json_comp TEXT, PARK_AREA_TYPE STRING, PARK_AREA_COUNTRY_ID INTEGER, PARK_AREA_STATE_ID INTEGER, PARK_AREA_CITY_ID INTEGER, PARK_AREA_AREA_ID INTEGER, PARK_AREA_AREA_NAME STRING, PARK_AREA_SLUG STRING, PARK_AREA_MAP_URL STRING, PARK_AREA_POPULARITY NUMBER, PARK_AREA_TRAIL_COUNT INTEGER, PARK_AREA_REVIEW_COUNT INTEGER, PARK_AREA_PHOTO_COUNT INTEGER, PARK_AREA_TRACK_COUNT INTEGER, PARK_AREA_LATITUDE NUMBER, PARK_AREA_LONGITUDE NUMBER, trail_details STRING, weather STRING, detail_level INTEGER, trail_counts STRING, ratings_breakdown STRING, default_map_remote_id INTEGER, retrieved_at STRING);
CREATE TABLE users (_id INTEGER PRIMARY KEY, remote_id INTEGER, created_at TEXT, updated_at TEXT, private INTEGER, pro INTEGER, user_name STRING, first_name STRING, last_name STRING, reputation_score INTEGER, review_count INTEGER, completed_count INTEGER, follower_count INTEGER, following_count INTEGER, track_count INTEGER, map_count INTEGER, list_count INTEGER, photo_count INTEGER, location_id INTEGER, metric INTEGER, isMarkedForSync INTEGER, slug TEXT, garmin_connected INTEGER, facebook_connected INTEGER, calorie_info TEXT, referral_link TEXT, trees_planted INTEGER, is_promo_eligible INTEGER);
CREATE TABLE trackpoints (_id INTEGER PRIMARY KEY, map_id INTEGER NOT NULL, track_id INTEGER NOT NULL, segment_id INTEGER NOT NULL, lat INTEGER, lng INTEGER, time INTEGER, systemtime INTEGER, elevation FLOAT, accuracy FLOAT, speed FLOAT, bearing FLOAT, connectivity TEXT);
CREATE TABLE SearchHistoryItem (id INTEGER NOT NULL PRIMARY KEY, name TEXT NOT NULL, subtext TEXT NOT NULL, type TEXT NOT NULL, algoliaId TEXT NOT NULL, created_at INTEGER NOT NULL);
"""


def ms(iso):
    return int(datetime.fromisoformat(iso).replace(tzinfo=timezone.utc).timestamp() * 1000)


def fresh(p):
    p.parent.mkdir(parents=True, exist_ok=True)
    for s in ("", "-wal", "-shm", "-journal"):
        q = Path(str(p) + s)
        if q.exists():
            q.unlink()
    return sqlite3.connect(p)


def ins(db, table, **vals):
    """Insert a row; NOT NULL columns without a value get 0 or ''."""
    for _, name, typ, notnull, _, pk in db.execute(f"PRAGMA table_info({table})"):
        if name not in vals and notnull and not pk:
            vals[name] = "" if any(t in typ.upper() for t in ("TEXT", "STRING", "CHAR")) else 0
    cols = list(vals)
    db.execute(f"INSERT INTO {table} ({', '.join(cols)}) VALUES ({', '.join('?' * len(cols))})", [vals[c] for c in cols])


def write_truth(cat, pkg, sub, truth):
    out = cat / "truth" / pkg / sub / "truth.jsonl"
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text("".join(json.dumps(dict(t, origin="seed"), ensure_ascii=False) + "\n" for t in truth), encoding="utf-8")


def main():
    cat = Path(sys.argv[1])
    db = fresh(cat / "fixtures" / PKG / "seed" / DB)
    db.executescript(SCHEMA + "INSERT INTO android_metadata VALUES ('en_US');")
    ins(db, "users", _id=1, remote_id=900001, user_name="quorvin", first_name="Quorvin", last_name="Test", slug="quorvin-test")
    ins(db, "users", _id=9, remote_id=900009, user_name="tidewatcher", first_name="Tide", last_name="Watcher")
    ins(db, "locations", _id=301, lat=0.512345, lng=0.256789, city="Lantern Bay", country="ZZ")
    ins(db, "locations", _id=302, lat=0.52, lng=0.26)
    ins(db, "locations", _id=303, lat=0.53, lng=0.27)
    ins(db, "trails", _id=1, remote_id=700001, name="Harbour Loop", slug="harbour-loop", location_id=301)
    ins(db, "maps", _id=1, remote_id=800001, created_at="2026-03-30T21:43Z", updated_at="2026-09-03T06:07:51Z", type="map",
        slug="harbour-loop-map", name="Harbour Loop", trail_id=700001, location_id=301, data_uid="00000000-0000-4000-8000-0000000000e1",
        summary_stats_json=json.dumps({"distanceTotal": 3869.56, "duration": 60, "elevationGain": 12.0, "elevationLoss": 12.0}))
    ins(db, "maps", _id=2, remote_id=800002, created_at="2026-10-12T21:14:51.40Z", type="track", slug="evening-run",
        name="Evening Run", user_id=9, trail_id=700001, activity_id=21, location_id=302, privacy_level="urn:alltrails:visibility:public",
        data_uid="00000000-0000-4000-8000-0000000000e2",
        summary_stats_json=json.dumps({"calories": 540.0, "distanceTotal": 6442.57, "duration": 39, "elevationGain": 49.0,
                                       "elevationLoss": 46.0, "timeMoving": 2338, "timeTotal": 2433}))
    ins(db, "maps", _id=3, remote_id=800003, created_at="2026-10-12T16:31:50-05:00[America/New_York]",
        updated_at="2026-10-13T05:51:22Z", type="track", slug="pier-walk", name="Pier Walk", user_id=1, trail_id=700001,
        activity_id=8, location_id=303, is_private=1, data_uid="00000000-0000-4000-8000-0000000000e3",
        summary_stats_json=json.dumps({"calories": 394.0, "distanceTotal": 3363.61, "duration": 45, "elevationGain": 29.0,
                                       "timeMoving": 2700, "timeTotal": 3170}))
    t0 = ms("2026-10-12T21:31:50")
    pts = [(501, 3, 0, 512000, 256000, t0, 20.5, 4.2), (502, 3, 0, 512100, 256150, t0 + 5000, 21.0, 3.8),
           (503, 3, 1, 512300, 256400, t0 + 65000, 21.7, 5.1), (504, 0, 0, 600000, 300000, t0 + 3600000, 30.2, 8.0)]
    for rid, map_id, seg, lat, lng, t, ele, acc in pts:
        ins(db, "trackpoints", _id=rid, map_id=map_id, track_id=9 if map_id else 10, segment_id=seg, lat=lat, lng=lng,
            time=t, systemtime=t + 120, elevation=ele, accuracy=acc, speed=1.25, bearing=0.0, connectivity="")
    ins(db, "SearchHistoryItem", id=1, name="Harbour Loop", subtext="Lantern Bay, Test Region", type="TRAIL",
        algoliaId="trail-700001", created_at=ms("2026-10-11T19:22:07.889"))
    db.commit(); db.close()
    write_truth(cat, PKG, "seed", [
        {"artifact": "android/com.alltrails.alltrails/track_points", "match": {"id": 501},
         "expect": {"latitude": 0.512, "longitude": 0.256, "timestamp": "2026-10-12T21:31:50Z", "map_name": "Pier Walk",
                    "track_id": 9, "elevation_m": 20.5, "connectivity": None}},
        {"artifact": "android/com.alltrails.alltrails/track_points", "match": {"id": 503},
         "expect": {"segment_id": 1, "latitude": 0.5123, "longitude": 0.2564, "system_time": "2026-10-12T21:32:55Z"}},
        {"artifact": "android/com.alltrails.alltrails/track_points", "match": {"id": 504},
         "expect": {"map_id": 0, "map_name": None, "latitude": 0.6, "longitude": 0.3}},
        {"artifact": "android/com.alltrails.alltrails/maps", "match": {"id": 1},
         "expect": {"type": "map", "name": "Harbour Loop", "created": "2026-03-30T21:43:00Z", "updated": "2026-09-03T06:07:51Z",
                    "latitude": 0.512345, "longitude": 0.256789, "trail_name": "Harbour Loop", "distance_m": 3869.56}},
        {"artifact": "android/com.alltrails.alltrails/maps", "match": {"id": 2},
         "expect": {"type": "track", "created": "2026-10-12T21:14:51Z", "user_name": "Tide Watcher", "time_total_s": 2433,
                    "calories": 540.0}},
        {"artifact": "android/com.alltrails.alltrails/maps", "match": {"id": 3},
         "expect": {"created": "2026-10-12T21:31:50Z", "user_name": "Quorvin Test", "private": True, "time_moving_s": 2700}},
        {"artifact": "android/com.alltrails.alltrails/searches", "match": {"id": 1},
         "expect": {"name": "Harbour Loop", "type": "TRAIL", "timestamp": "2026-10-11T19:22:07Z"}},
    ])


if __name__ == "__main__":
    main()
