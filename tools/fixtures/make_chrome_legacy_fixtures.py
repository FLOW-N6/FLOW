#!/usr/bin/env python3
"""Generates Chrome databases in the 2018 schema (History schema 38 with keyword_search_terms.lower_term,
History schema 32 without downloads.last_access_time,
Cookies schema 9 with secure/httponly/persistent) for the variants of the descriptions of Chrome, Edge and Brave (Windows, Linux, macOS)
(ADR 0056). Usage: make_chrome_legacy_fixtures.py <catalog-dir>. All values made up.
"""
import sqlite3, sys
from datetime import datetime, timezone
from pathlib import Path


def webkit(iso):
    dt = datetime.fromisoformat(iso).replace(tzinfo=timezone.utc)
    return int(dt.timestamp() * 1_000_000) + 11644473600 * 1_000_000


def fresh(p):
    p.parent.mkdir(parents=True, exist_ok=True)
    if p.exists():
        p.unlink()
    return sqlite3.connect(p)


# Profile folder per browser and platform (Chromium family).
PROFILES = {
    "com.google.Chrome": [
        "Users/quorvin/AppData/Local/Google/Chrome/User Data/Default",
        "home/quorvin/.config/google-chrome/Default",
        "Users/quorvin/Library/Application Support/Google/Chrome/Default",
        "home/.shadow/0a1b2c3d/mount/user",  # ChromeOS (ADR 0058)
    ],
    "com.microsoft.edge": [
        "Users/quorvin/AppData/Local/Microsoft/Edge/User Data/Default",
        "home/quorvin/.config/microsoft-edge/Default",
        "Users/quorvin/Library/Application Support/Microsoft Edge/Default",
    ],
    "com.brave.Browser": [
        "Users/quorvin/AppData/Local/BraveSoftware/Brave-Browser/User Data/Default",
        "home/quorvin/.config/BraveSoftware/Brave-Browser/Default",
        "Users/quorvin/Library/Application Support/BraveSoftware/Brave-Browser/Default",
    ],
}


def main():
    for pkg, profiles in PROFILES.items():
        for prof in profiles:
            write(Path(sys.argv[1]) / "fixtures" / pkg / "v2018" / prof,
                  Path(sys.argv[1]) / "fixtures" / pkg / "v2017" / prof)


def write(base, b17):
    db = fresh(base / "History")
    db.executescript("""
    CREATE TABLE meta(key LONGVARCHAR NOT NULL UNIQUE PRIMARY KEY, value LONGVARCHAR);
    INSERT INTO meta VALUES ('version', '38'), ('last_compatible_version', '16');
    CREATE TABLE urls(id INTEGER PRIMARY KEY AUTOINCREMENT,url LONGVARCHAR,title LONGVARCHAR,visit_count INTEGER DEFAULT 0 NOT NULL,typed_count INTEGER DEFAULT 0 NOT NULL,last_visit_time INTEGER NOT NULL,hidden INTEGER DEFAULT 0 NOT NULL);
    CREATE TABLE keyword_search_terms (keyword_id INTEGER NOT NULL,url_id INTEGER NOT NULL,lower_term LONGVARCHAR NOT NULL,term LONGVARCHAR NOT NULL);
    """)
    db.execute("INSERT INTO urls VALUES (1, 'https://www.example.org/search?q=Kite+Repair', 'Kite Repair - Search', 1, 0, ?, 0)",
               (webkit("2026-10-19T08:12:00"),))
    db.execute("INSERT INTO keyword_search_terms VALUES (2, 1, 'kite repair', 'Kite Repair')")
    db.commit(); db.close()
    db = fresh(base / "Cookies")
    db.executescript("""
    CREATE TABLE meta(key LONGVARCHAR NOT NULL UNIQUE PRIMARY KEY, value LONGVARCHAR);
    INSERT INTO meta VALUES ('version', '9');
    CREATE TABLE cookies (creation_utc INTEGER NOT NULL UNIQUE PRIMARY KEY,host_key TEXT NOT NULL,name TEXT NOT NULL,value TEXT NOT NULL,path TEXT NOT NULL,expires_utc INTEGER NOT NULL,secure INTEGER NOT NULL,httponly INTEGER NOT NULL,last_access_utc INTEGER NOT NULL, has_expires INTEGER NOT NULL DEFAULT 1, persistent INTEGER NOT NULL DEFAULT 1,priority INTEGER NOT NULL DEFAULT 1,encrypted_value BLOB DEFAULT '',firstpartyonly INTEGER NOT NULL DEFAULT 0);
    """)
    db.execute("INSERT INTO cookies VALUES (?, '.example.org', 'kite_session', 'k1', '/', ?, 1, 1, ?, 1, 1, 1, X'', 0)",
               (webkit("2026-10-19T08:11:00"), webkit("2027-10-19T08:11:00"), webkit("2026-10-19T08:12:00")))
    db.commit(); db.close()
    # Chrome 2017 (History schema 32): downloads without last_access_time.
    db = fresh(b17 / "History")
    db.executescript("""
    CREATE TABLE meta(key LONGVARCHAR NOT NULL UNIQUE PRIMARY KEY, value LONGVARCHAR);
    INSERT INTO meta VALUES ('version', '32'), ('last_compatible_version', '16');
    CREATE TABLE downloads (id INTEGER PRIMARY KEY,guid VARCHAR NOT NULL,current_path LONGVARCHAR NOT NULL,target_path LONGVARCHAR NOT NULL,start_time INTEGER NOT NULL,received_bytes INTEGER NOT NULL,total_bytes INTEGER NOT NULL,state INTEGER NOT NULL,danger_type INTEGER NOT NULL,interrupt_reason INTEGER NOT NULL,hash BLOB NOT NULL,end_time INTEGER NOT NULL,opened INTEGER NOT NULL,referrer VARCHAR NOT NULL,site_url VARCHAR NOT NULL,tab_url VARCHAR NOT NULL,tab_referrer_url VARCHAR NOT NULL,http_method VARCHAR NOT NULL,by_ext_id VARCHAR NOT NULL,by_ext_name VARCHAR NOT NULL,etag VARCHAR NOT NULL,last_modified VARCHAR NOT NULL,mime_type VARCHAR(255) NOT NULL,original_mime_type VARCHAR(255) NOT NULL);
    CREATE TABLE downloads_url_chains (id INTEGER NOT NULL,chain_index INTEGER NOT NULL,url LONGVARCHAR NOT NULL, PRIMARY KEY (id, chain_index));
    """)
    db.execute("""INSERT INTO downloads VALUES (1, '7d1f0c2a-0000-4000-8000-000000000001',
        'C:\\Users\\quorvin\\Downloads\\kite-plans.zip', 'C:\\Users\\quorvin\\Downloads\\kite-plans.zip',
        ?, 20480, 20480, 1, 0, 0, X'', ?, 1, 'https://www.example.org/', '', 'https://www.example.org/kites', '', 'GET', '', '', '', '',
        'application/zip', 'application/zip')""", (webkit("2026-10-19T08:13:00"), webkit("2026-10-19T08:13:05")))
    db.execute("INSERT INTO downloads_url_chains VALUES (1, 0, 'https://www.example.org/files/kite-plans.zip')")
    db.commit(); db.close()
    print("wrote", base, "and", b17)


if __name__ == "__main__":
    main()
