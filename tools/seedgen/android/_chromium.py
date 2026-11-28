"""Shared synthetic Chromium profile fixtures (Chrome and Samsung Internet on Android).

Schemas follow Plaso plaso/parsers/sqlite_plugins/chrome_history.py (latest SCHEMA: urls, visits,
downloads, keyword_search_terms), chrome_cookies.py (cookies), chrome_autofill.py (autofill),
reduced/extended to the columns ALEAPP scripts/artifacts/chrome*.py read. All values synthetic.
"""

from _common import json_fixture, sqlite_fixture, unix_s, webkit_us

HISTORY_SCHEMA = """
CREATE TABLE meta(key LONGVARCHAR NOT NULL UNIQUE PRIMARY KEY, value LONGVARCHAR);
CREATE TABLE urls(id INTEGER PRIMARY KEY AUTOINCREMENT, url LONGVARCHAR, title LONGVARCHAR,
  visit_count INTEGER DEFAULT 0 NOT NULL, typed_count INTEGER DEFAULT 0 NOT NULL,
  last_visit_time INTEGER NOT NULL, hidden INTEGER DEFAULT 0 NOT NULL);
CREATE TABLE visits(id INTEGER PRIMARY KEY, url INTEGER NOT NULL, visit_time INTEGER NOT NULL,
  from_visit INTEGER, transition INTEGER DEFAULT 0 NOT NULL, segment_id INTEGER,
  visit_duration INTEGER DEFAULT 0 NOT NULL);
CREATE TABLE keyword_search_terms (keyword_id INTEGER NOT NULL, url_id INTEGER NOT NULL,
  lower_term LONGVARCHAR NOT NULL, term LONGVARCHAR NOT NULL);
CREATE TABLE downloads (id INTEGER PRIMARY KEY, guid VARCHAR NOT NULL, current_path LONGVARCHAR NOT NULL,
  target_path LONGVARCHAR NOT NULL, start_time INTEGER NOT NULL, received_bytes INTEGER NOT NULL,
  total_bytes INTEGER NOT NULL, state INTEGER NOT NULL, danger_type INTEGER NOT NULL,
  interrupt_reason INTEGER NOT NULL, hash BLOB NOT NULL, end_time INTEGER NOT NULL, opened INTEGER NOT NULL,
  last_access_time INTEGER NOT NULL, transient INTEGER NOT NULL, referrer VARCHAR NOT NULL,
  site_url VARCHAR NOT NULL, tab_url VARCHAR NOT NULL, tab_referrer_url VARCHAR NOT NULL,
  http_method VARCHAR NOT NULL, by_ext_id VARCHAR NOT NULL, by_ext_name VARCHAR NOT NULL,
  etag VARCHAR NOT NULL, last_modified VARCHAR NOT NULL, mime_type VARCHAR(255) NOT NULL,
  original_mime_type VARCHAR(255) NOT NULL);
"""

COOKIES_SCHEMA = """
CREATE TABLE meta(key LONGVARCHAR NOT NULL UNIQUE PRIMARY KEY, value LONGVARCHAR);
CREATE TABLE cookies (creation_utc INTEGER NOT NULL, host_key TEXT NOT NULL, top_frame_site_key TEXT NOT NULL DEFAULT '',
  name TEXT NOT NULL, value TEXT NOT NULL, encrypted_value BLOB NOT NULL DEFAULT x'', path TEXT NOT NULL,
  expires_utc INTEGER NOT NULL, is_secure INTEGER NOT NULL, is_httponly INTEGER NOT NULL,
  last_access_utc INTEGER NOT NULL, has_expires INTEGER NOT NULL DEFAULT 1,
  is_persistent INTEGER NOT NULL DEFAULT 1, priority INTEGER NOT NULL DEFAULT 1, samesite INTEGER NOT NULL DEFAULT -1,
  source_scheme INTEGER NOT NULL DEFAULT 0, source_port INTEGER NOT NULL DEFAULT -1,
  last_update_utc INTEGER NOT NULL DEFAULT 0);
"""

URLS = [
    # (url, title, visit_count, typed_count, (m, d, h, mi))
    ("https://www.example.org/lanterns/", "Lantern workshop", 3, 1, (4, 2, 9, 12)),
    ("https://search.example.com/search?q=brass+lantern+repair&ie=UTF-8", "brass lantern repair - Search", 1, 0, (4, 2, 9, 10)),
    ("https://news.example.net/2026/04/harbour-festival", "Harbour festival returns", 2, 0, (4, 3, 20, 45)),
    ("https://search.example.com/search?q=tide+tables+testport", "tide tables testport - Search", 1, 0, (4, 5, 7, 30)),
]


def history(pkg: str, path: str):
    urls, visits, terms = [], [], []
    vid = 1
    for i, (url, title, vc, tc, t) in enumerate(URLS, start=1):
        urls.append(dict(id=i, url=url, title=title, visit_count=vc, typed_count=tc,
                         last_visit_time=webkit_us(*t), hidden=0))
        for k in range(vc):
            m, d, h, mi = t
            visits.append(dict(id=vid, url=i, visit_time=webkit_us(m, d - k if d - k > 0 else d, h, mi),
                               from_visit=vid - 1 if k == 0 and vid > 1 else 0,
                               transition=0x30000001 if tc and k == 0 else 0x30000000,
                               segment_id=0, visit_duration=12_500_000 * (k + 1)))
            vid += 1
    terms = [
        dict(keyword_id=2, url_id=2, lower_term="brass lantern repair", term="brass lantern repair"),
        dict(keyword_id=2, url_id=4, lower_term="tide tables testport", term="tide tables testport"),
    ]
    base = dict(current_path="", hash=b"", transient=0, referrer="", site_url="", tab_referrer_url="",
                http_method="GET", by_ext_id="", by_ext_name="", etag="", last_modified="", original_mime_type="")
    downloads = [
        dict(base, id=1, guid="3f1c0a2e-0000-4000-8000-000000000001",
             current_path="/storage/emulated/0/Download/lantern-manual.pdf",
             target_path="/storage/emulated/0/Download/lantern-manual.pdf", start_time=webkit_us(4, 2, 9, 14),
             received_bytes=482113, total_bytes=482113, state=1, danger_type=0, interrupt_reason=0,
             end_time=webkit_us(4, 2, 9, 14, 6), opened=1, last_access_time=webkit_us(4, 2, 9, 20),
             tab_url="https://www.example.org/lanterns/", mime_type="application/pdf"),
        dict(base, id=2, guid="3f1c0a2e-0000-4000-8000-000000000002",
             current_path="/storage/emulated/0/Download/festival-map.png",
             target_path="/storage/emulated/0/Download/festival-map.png", start_time=webkit_us(4, 3, 20, 50),
             received_bytes=120000, total_bytes=250000, state=2, danger_type=0, interrupt_reason=40,
             end_time=0, opened=0, last_access_time=0,
             tab_url="https://news.example.net/2026/04/harbour-festival", mime_type="image/png"),
        dict(base, id=3, guid="3f1c0a2e-0000-4000-8000-000000000003",
             current_path="/storage/emulated/0/Download/tides.csv",
             target_path="/storage/emulated/0/Download/tides.csv", start_time=webkit_us(4, 5, 7, 33),
             received_bytes=2048, total_bytes=2048, state=1, danger_type=0, interrupt_reason=0,
             end_time=webkit_us(4, 5, 7, 33, 1), opened=0, last_access_time=0,
             tab_url="https://search.example.com/search?q=tide+tables+testport", mime_type="text/csv"),
    ]
    return sqlite_fixture(pkg, path, HISTORY_SCHEMA, {
        "meta": [dict(key="version", value="70"), dict(key="last_compatible_version", value="16")],
        "urls": urls, "visits": visits, "keyword_search_terms": terms, "downloads": downloads,
    })


def cookies(pkg: str, path: str):
    rows = [
        dict(creation_utc=webkit_us(4, 2, 9, 12), host_key=".example.org", name="session_hint", value="a1b2c3",
             path="/", expires_utc=webkit_us(10, 2, 9, 12), is_secure=1, is_httponly=1,
             last_access_utc=webkit_us(4, 2, 9, 30)),
        dict(creation_utc=webkit_us(4, 3, 20, 45), host_key="news.example.net", name="consent", value="yes",
             path="/", expires_utc=0, is_secure=1, is_httponly=0, has_expires=0, is_persistent=0,
             last_access_utc=webkit_us(4, 3, 20, 47)),
        dict(creation_utc=webkit_us(4, 5, 7, 30), host_key=".search.example.com", name="prefs", value="lang_zz",
             path="/", expires_utc=webkit_us(12, 31, 0, 0), is_secure=1, is_httponly=0,
             last_access_utc=webkit_us(4, 5, 7, 31)),
    ]
    return sqlite_fixture(pkg, path, COOKIES_SCHEMA, {
        "meta": [dict(key="version", value="21")], "cookies": rows})


def bookmarks(pkg: str, path: str):
    def node(i, name, url, t):
        return {"date_added": str(webkit_us(*t)), "date_last_used": "0", "guid": f"00000000-0000-4000-8000-{i:012d}",
                "id": str(i), "name": name, "type": "url", "url": url}
    tree = {
        "checksum": "00000000000000000000000000000000",
        "roots": {
            "bookmark_bar": {"children": [node(5, "Lantern workshop", "https://www.example.org/lanterns/", (4, 2, 9, 13))],
                             "date_added": str(webkit_us(1, 5)), "date_modified": "0",
                             "guid": "0bc5d13f-2cba-5d74-951f-3f233fe6c908", "id": "1", "name": "Bookmarks bar",
                             "type": "folder"},
            "other": {"children": [node(6, "Harbour festival", "https://news.example.net/2026/04/harbour-festival", (4, 3, 20, 46)),
                                   node(7, "Tide tables", "https://tides.example.com/testport", (4, 5, 7, 35))],
                      "date_added": str(webkit_us(1, 5)), "date_modified": "0",
                      "guid": "82b081ec-3dd3-529c-8475-ab6c344590dd", "id": "2", "name": "Other bookmarks",
                      "type": "folder"},
            "synced": {"children": [], "date_added": str(webkit_us(1, 5)), "date_modified": "0",
                       "guid": "4cf2e351-0e85-532b-bb37-df045d8f8d0f", "id": "3", "name": "Mobile bookmarks",
                       "type": "folder"},
        },
        "version": 1,
    }
    return json_fixture(pkg, path, tree)


__all__ = ["history", "cookies", "bookmarks", "unix_s"]
