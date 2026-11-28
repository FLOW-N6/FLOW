"""Seed fixtures for com.android.chrome (Chrome on Android), profile app_chrome/Default.

History, Cookies, Bookmarks via _chromium.py; Web Data, Login Data, Top Sites and Media History here.
Web Data autofill schema after Plaso chrome_autofill.py; addresses/address_type_tokens after ALEAPP
chromeAutofill.py:190-194; logins after ALEAPP chromeLoginData.py:134-141; top_sites after
ALEAPP chromeTopSites.py:61-68; playbackSession after ALEAPP chromeMediaHistory.py:105-116.
All values synthetic; password_value holds no secret (empty blob).
"""

import _chromium
from _common import report, sqlite_fixture, unix_s, webkit_us

PKG = "com.android.chrome"
BASE = "data/data/com.android.chrome/app_chrome/Default"

WEB_DATA_SCHEMA = """
CREATE TABLE meta(key LONGVARCHAR NOT NULL UNIQUE PRIMARY KEY, value LONGVARCHAR);
CREATE TABLE autofill (name VARCHAR, value VARCHAR, value_lower VARCHAR, date_created INTEGER DEFAULT 0,
  date_last_used INTEGER DEFAULT 0, count INTEGER DEFAULT 1, PRIMARY KEY (name, value));
CREATE TABLE addresses (guid VARCHAR PRIMARY KEY, use_count INTEGER NOT NULL DEFAULT 0,
  use_date INTEGER NOT NULL DEFAULT 0, date_modified INTEGER NOT NULL DEFAULT 0, language_code VARCHAR,
  label VARCHAR, initial_creator_id INTEGER DEFAULT 0, last_modifier_id INTEGER DEFAULT 0,
  record_type INTEGER);
CREATE TABLE address_type_tokens (guid VARCHAR, type INTEGER, value VARCHAR, verification_status INTEGER DEFAULT 0,
  observations BLOB, PRIMARY KEY (guid, type));
"""

LOGIN_SCHEMA = """
CREATE TABLE meta(key LONGVARCHAR NOT NULL UNIQUE PRIMARY KEY, value LONGVARCHAR);
CREATE TABLE logins (origin_url VARCHAR NOT NULL, action_url VARCHAR, username_element VARCHAR,
  username_value VARCHAR, password_element VARCHAR, password_value BLOB, submit_element VARCHAR,
  signon_realm VARCHAR NOT NULL, date_created INTEGER NOT NULL, blacklisted_by_user INTEGER NOT NULL,
  scheme INTEGER NOT NULL, password_type INTEGER, times_used INTEGER, form_data BLOB, display_name VARCHAR,
  icon_url VARCHAR, federation_url VARCHAR, skip_zero_click INTEGER, generation_upload_status INTEGER,
  possible_username_pairs BLOB, id INTEGER PRIMARY KEY AUTOINCREMENT, date_last_used INTEGER NOT NULL DEFAULT 0,
  moving_blocked_for BLOB, date_password_modified INTEGER NOT NULL DEFAULT 0,
  UNIQUE (origin_url, username_element, username_value, password_element, signon_realm));
"""

TOP_SITES_SCHEMA = """
CREATE TABLE meta(key LONGVARCHAR NOT NULL UNIQUE PRIMARY KEY, value LONGVARCHAR);
CREATE TABLE top_sites(url TEXT NOT NULL PRIMARY KEY, url_rank INTEGER NOT NULL, title TEXT NOT NULL,
  redirects TEXT NOT NULL);
"""

MEDIA_SCHEMA = """
CREATE TABLE meta(key LONGVARCHAR NOT NULL UNIQUE PRIMARY KEY, value LONGVARCHAR);
CREATE TABLE origin(id INTEGER PRIMARY KEY AUTOINCREMENT, origin TEXT NOT NULL UNIQUE,
  last_updated_time_s INTEGER, has_media_engagement INTEGER, media_engagement_visits INTEGER,
  media_engagement_playbacks INTEGER, media_engagement_last_playback_time REAL,
  media_engagement_has_high_score INTEGER, aggregate_watchtime_audio_video_s INTEGER DEFAULT 0);
CREATE TABLE playbackSession(id INTEGER PRIMARY KEY AUTOINCREMENT, origin_id INTEGER NOT NULL, url TEXT,
  duration_ms INTEGER, position_ms INTEGER, last_updated_time_s INTEGER, title TEXT, artist TEXT, album TEXT,
  source_title TEXT);
"""

SECONDS_1601_TO_1970 = 11644473600


def s1601(*t):
    return unix_s(*t) + SECONDS_1601_TO_1970


def main() -> None:
    autofill = [
        dict(name="city", value="Testport", value_lower="testport", date_created=unix_s(3, 1, 10),
             date_last_used=unix_s(4, 2, 9, 13), count=3),
        dict(name="username", value="lanternfan", value_lower="lanternfan", date_created=unix_s(3, 9, 18),
             date_last_used=unix_s(3, 9, 18), count=1),
        dict(name="q", value="tide tables", value_lower="tide tables", date_created=unix_s(4, 5, 7, 29),
             date_last_used=unix_s(4, 5, 7, 29), count=2),
    ]
    g1, g2 = "a0000000-0000-4000-8000-000000000001", "a0000000-0000-4000-8000-000000000002"
    addresses = [
        dict(guid=g1, use_count=4, use_date=unix_s(4, 2, 9, 13), date_modified=unix_s(3, 1, 10), language_code="zz"),
        dict(guid=g2, use_count=1, use_date=unix_s(3, 20, 15), date_modified=unix_s(3, 20, 15), language_code="zz"),
    ]
    tokens = []
    for g, first, last, mail, phone, street, city in (
        (g1, "Quilla", "Marrowind", "quilla@example.org", "+99912345601", "1 Lamp Lane", "Testport"),
        (g2, "Borvin", "Taleck", "borvin@example.net", "+99912345603", "7 Quay Row", "Nulltown"),
    ):
        for ty, v in ((3, first), (5, last), (9, mail), (14, phone), (77, street), (33, city), (35, "00001")):
            tokens.append(dict(guid=g, type=ty, value=v, verification_status=0))
    logins = [
        dict(origin_url="https://www.example.org/login", action_url="https://www.example.org/session",
             username_element="user", username_value="quilla", password_element="pass", password_value=b"",
             submit_element="", signon_realm="https://www.example.org/", date_created=webkit_us(3, 9, 18, 5),
             blacklisted_by_user=0, scheme=0, times_used=4, date_last_used=webkit_us(4, 2, 9, 12)),
        dict(origin_url="https://forum.example.net/", action_url="", username_element="", username_value="",
             password_element="", password_value=b"", submit_element="", signon_realm="https://forum.example.net/",
             date_created=webkit_us(3, 15, 21), blacklisted_by_user=1, scheme=0, times_used=0),
        dict(origin_url="https://tides.example.com/account", action_url="https://tides.example.com/account",
             username_element="login", username_value="borvin.t", password_element="pw",
             password_value=b"", submit_element="", signon_realm="https://tides.example.com/",
             date_created=webkit_us(4, 5, 7, 40), blacklisted_by_user=0, scheme=0, times_used=1),
    ]
    top = [
        dict(url="https://www.example.org/lanterns/", url_rank=0, title="Lantern workshop",
             redirects="https://www.example.org/lanterns/"),
        dict(url="https://news.example.net/", url_rank=1, title="Example news", redirects="https://news.example.net/"),
        dict(url="https://tides.example.com/testport", url_rank=2, title="Tide tables",
             redirects="https://tides.example.com/testport"),
    ]
    origins = [
        dict(id=1, origin="https://video.example.org", last_updated_time_s=s1601(4, 6, 19), aggregate_watchtime_audio_video_s=1260),
        dict(id=2, origin="https://radio.example.net", last_updated_time_s=s1601(4, 7, 8), aggregate_watchtime_audio_video_s=600),
    ]
    sessions = [
        dict(origin_id=1, url="https://video.example.org/watch/lantern-restoration", duration_ms=1_260_000,
             position_ms=845_000, last_updated_time_s=s1601(4, 6, 19, 14), title="Lantern restoration, part 1",
             artist="Workshop Channel", album="", source_title="video.example.org"),
        dict(origin_id=2, url="https://radio.example.net/live", duration_ms=0, position_ms=600_000,
             last_updated_time_s=s1601(4, 7, 8, 10), title="Morning tide report", artist="Testport Radio",
             album="Live", source_title="radio.example.net"),
        dict(origin_id=1, url="https://video.example.org/watch/brass-polish", duration_ms=480_000,
             position_ms=480_000, last_updated_time_s=s1601(4, 9, 21), title="Polishing brass",
             artist="Workshop Channel", album="", source_title="video.example.org"),
    ]
    report([
        _chromium.history(PKG, f"{BASE}/History"),
        _chromium.cookies(PKG, f"{BASE}/Cookies"),
        _chromium.bookmarks(PKG, f"{BASE}/Bookmarks"),
        sqlite_fixture(PKG, f"{BASE}/Web Data", WEB_DATA_SCHEMA, {
            "meta": [dict(key="version", value="120")],
            "autofill": autofill, "addresses": addresses, "address_type_tokens": tokens}),
        sqlite_fixture(PKG, f"{BASE}/Login Data", LOGIN_SCHEMA, {
            "meta": [dict(key="version", value="41")], "logins": logins}),
        sqlite_fixture(PKG, f"{BASE}/Top Sites", TOP_SITES_SCHEMA, {
            "meta": [dict(key="version", value="5")], "top_sites": top}),
        sqlite_fixture(PKG, f"{BASE}/Media History", MEDIA_SCHEMA, {
            "meta": [dict(key="version", value="6")], "origin": origins, "playbackSession": sessions}),
    ])


if __name__ == "__main__":
    main()
