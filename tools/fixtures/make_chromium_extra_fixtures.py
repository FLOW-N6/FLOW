#!/usr/bin/env python3
"""Generates Chromium profiles (Chrome, Edge, Brave; Windows, Linux, macOS, ChromeOS) with `Login Data`,
`Top Sites` and a `History` with Google Maps URLs for the descriptions login_data, top_sites and
maps_queries (ADR 0058). Usage: make_chromium_extra_fixtures.py <catalog-dir>. Values made up.
"""
import sqlite3, sys
from datetime import datetime, timezone
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent))
from make_chrome_legacy_fixtures import PROFILES, fresh, webkit  # noqa: E402

MAPS = [
    "https://www.google.com/maps/dir/Lantern+Bay/Harbour+Point+Lighthouse,+1+Quay+Rd/@0.1234567,0.6543210,12z/data=!4m2",
    "https://www.google.com/maps/search/kite+shop/@0.2000000,0.7000000,14z",
    "https://www.google.com/maps/place/Harbour+Point+Lighthouse/@0.1300000,0.6600000,17z",
    "https://www.example.org/not-a-map",
]


def write(base):
    db = fresh(base / "History")
    db.executescript("""
    CREATE TABLE urls(id INTEGER PRIMARY KEY AUTOINCREMENT,url LONGVARCHAR,title LONGVARCHAR,visit_count INTEGER DEFAULT 0 NOT NULL,typed_count INTEGER DEFAULT 0 NOT NULL,last_visit_time INTEGER NOT NULL,hidden INTEGER DEFAULT 0 NOT NULL);
    """)
    for i, u in enumerate(MAPS, 1):
        db.execute("INSERT INTO urls VALUES (?,?,?,?,0,?,0)", (i, u, f"Map {i} - Google Maps", i, webkit(f"2026-10-19T08:{10 + i}:00")))
    db.commit(); db.close()
    db = fresh(base / "Login Data")
    db.executescript("""
    CREATE TABLE logins (origin_url VARCHAR NOT NULL, action_url VARCHAR, username_element VARCHAR, username_value VARCHAR, password_element VARCHAR, password_value BLOB, submit_element VARCHAR, signon_realm VARCHAR NOT NULL, preferred INTEGER NOT NULL, date_created INTEGER NOT NULL, blacklisted_by_user INTEGER NOT NULL, scheme INTEGER NOT NULL, password_type INTEGER, times_used INTEGER, form_data BLOB, date_synced INTEGER, display_name VARCHAR, icon_url VARCHAR, federation_url VARCHAR, skip_zero_click INTEGER, generation_upload_status INTEGER, possible_username_pairs BLOB, id INTEGER, PRIMARY KEY (id));
    """)
    db.execute("""INSERT INTO logins (origin_url, action_url, username_value, password_value, signon_realm, preferred,
        date_created, blacklisted_by_user, scheme, times_used, date_synced, id)
        VALUES ('https://mail.example.org/login', 'https://mail.example.org/session', 'quorvin@example.org', X'763130',
        'https://mail.example.org/', 1, ?, 0, 0, 7, 0, 1)""", (webkit("2026-10-18T09:30:00"),))
    db.commit(); db.close()
    db = fresh(base / "Top Sites")
    db.execute("CREATE TABLE top_sites (url LONGVARCHAR PRIMARY KEY,url_rank INTEGER,title LONGVARCHAR,redirects LONGVARCHAR)")
    db.executemany("INSERT INTO top_sites VALUES (?,?,?,?)", [
        ("https://mail.example.org/", 0, "Harbour Mail", "https://mail.example.org/"),
        ("https://kites.example.org/", 1, "Kites", "https://kites.example.org/")])
    db.commit(); db.close()


def write_2025(base):
    """Chrome 2025: logins with date_last_used/date_password_modified (without date_synced), top_sites without redirects."""
    db = fresh(base / "Login Data")
    db.executescript("""
    CREATE TABLE logins (origin_url VARCHAR NOT NULL, action_url VARCHAR, username_element VARCHAR, username_value VARCHAR, password_element VARCHAR, password_value BLOB, submit_element VARCHAR, signon_realm VARCHAR NOT NULL, date_created INTEGER NOT NULL, blacklisted_by_user INTEGER NOT NULL, scheme INTEGER NOT NULL, password_type INTEGER, times_used INTEGER, form_data BLOB, display_name VARCHAR, icon_url VARCHAR, federation_url VARCHAR, skip_zero_click INTEGER, generation_upload_status INTEGER, possible_username_pairs BLOB, id INTEGER PRIMARY KEY AUTOINCREMENT, date_last_used INTEGER NOT NULL DEFAULT 0, moving_blocked_for BLOB, date_password_modified INTEGER NOT NULL DEFAULT 0);
    """)
    db.execute("""INSERT INTO logins (origin_url, username_value, password_value, signon_realm, date_created,
        blacklisted_by_user, scheme, times_used, id, date_last_used, date_password_modified)
        VALUES ('https://shop.example.org/', 'kitefan', X'7631', 'https://shop.example.org/', ?, 0, 0, 2, 5, ?, ?)""",
        (webkit("2026-10-17T10:00:00"), webkit("2026-10-19T08:30:00"), webkit("2026-10-17T10:00:00")))
    db.commit(); db.close()
    db = fresh(base / "Top Sites")
    db.execute("CREATE TABLE top_sites(url TEXT NOT NULL PRIMARY KEY,url_rank INTEGER NOT NULL,title TEXT NOT NULL)")
    db.execute("INSERT INTO top_sites VALUES ('https://shop.example.org/', 0, 'Kite Shop')")
    db.commit(); db.close()


def main():
    for pkg, profiles in PROFILES.items():
        for prof in profiles:
            write(Path(sys.argv[1]) / "fixtures" / pkg / "v2021" / prof)
            write_2025(Path(sys.argv[1]) / "fixtures" / pkg / "v2025" / prof)
    print("ok")


if __name__ == "__main__":
    main()
