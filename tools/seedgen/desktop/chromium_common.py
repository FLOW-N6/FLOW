"""Shared builder for Chromium-family fixtures (History, Network/Cookies, Web Data, Bookmarks).

Schemas follow Plaso plaso/parsers/sqlite_plugins/chrome_history.py (Chrome 27+ / current downloads
schema, lines 600-615, 725-747), chrome_cookies.py (Chrome 66+, lines 228-238) and chrome_autofill.py
(lines 62-67). Not a package generator itself: PACKAGES is empty and generate() does nothing.
"""

from seedlib import t, unix, webkit_us, sqlite_db, json_file

PACKAGES: list[str] = []


def generate() -> None:
    pass


HISTORY_DDL = """
CREATE TABLE meta(key LONGVARCHAR NOT NULL UNIQUE PRIMARY KEY, value LONGVARCHAR);
CREATE TABLE urls(id INTEGER PRIMARY KEY AUTOINCREMENT,url LONGVARCHAR,title LONGVARCHAR,visit_count INTEGER DEFAULT 0 NOT NULL,
  typed_count INTEGER DEFAULT 0 NOT NULL,last_visit_time INTEGER NOT NULL,hidden INTEGER DEFAULT 0 NOT NULL);
CREATE TABLE visits(id INTEGER PRIMARY KEY AUTOINCREMENT,url INTEGER NOT NULL,visit_time INTEGER NOT NULL,from_visit INTEGER,
  transition INTEGER DEFAULT 0 NOT NULL,segment_id INTEGER,visit_duration INTEGER DEFAULT 0 NOT NULL);
CREATE TABLE keyword_search_terms (keyword_id INTEGER NOT NULL,url_id INTEGER NOT NULL,term LONGVARCHAR NOT NULL,
  normalized_term LONGVARCHAR NOT NULL, lower_term LONGVARCHAR);
CREATE TABLE downloads (id INTEGER PRIMARY KEY,guid VARCHAR NOT NULL,current_path LONGVARCHAR NOT NULL,target_path LONGVARCHAR NOT NULL,
  start_time INTEGER NOT NULL,received_bytes INTEGER NOT NULL,total_bytes INTEGER NOT NULL,state INTEGER NOT NULL,
  danger_type INTEGER NOT NULL,interrupt_reason INTEGER NOT NULL,hash BLOB NOT NULL,end_time INTEGER NOT NULL,opened INTEGER NOT NULL,
  last_access_time INTEGER NOT NULL,transient INTEGER NOT NULL,referrer VARCHAR NOT NULL,site_url VARCHAR NOT NULL,
  tab_url VARCHAR NOT NULL,tab_referrer_url VARCHAR NOT NULL,http_method VARCHAR NOT NULL,by_ext_id VARCHAR NOT NULL,
  by_ext_name VARCHAR NOT NULL,etag VARCHAR NOT NULL,last_modified VARCHAR NOT NULL,mime_type VARCHAR(255) NOT NULL,
  original_mime_type VARCHAR(255) NOT NULL);
CREATE TABLE downloads_url_chains (id INTEGER NOT NULL,chain_index INTEGER NOT NULL,url LONGVARCHAR NOT NULL, PRIMARY KEY (id, chain_index));
"""

COOKIES_DDL = """
CREATE TABLE meta(key LONGVARCHAR NOT NULL UNIQUE PRIMARY KEY, value LONGVARCHAR);
CREATE TABLE cookies(creation_utc INTEGER NOT NULL,host_key TEXT NOT NULL,top_frame_site_key TEXT NOT NULL,name TEXT NOT NULL,
  value TEXT NOT NULL,encrypted_value BLOB NOT NULL,path TEXT NOT NULL,expires_utc INTEGER NOT NULL,is_secure INTEGER NOT NULL,
  is_httponly INTEGER NOT NULL,last_access_utc INTEGER NOT NULL,has_expires INTEGER NOT NULL,is_persistent INTEGER NOT NULL,
  priority INTEGER NOT NULL,samesite INTEGER NOT NULL,source_scheme INTEGER NOT NULL,source_port INTEGER NOT NULL,
  last_update_utc INTEGER NOT NULL);
"""

WEBDATA_DDL = """
CREATE TABLE meta(key LONGVARCHAR NOT NULL UNIQUE PRIMARY KEY, value LONGVARCHAR);
CREATE TABLE autofill (name VARCHAR, value VARCHAR, value_lower VARCHAR, date_created INTEGER DEFAULT 0,
  date_last_used INTEGER DEFAULT 0, count INTEGER DEFAULT 1, PRIMARY KEY (name, value));
"""


def build(package: str, root: str, windows: bool) -> None:
    """Write History, Network/Cookies, Web Data and Bookmarks under <root>/Default."""
    prof = f"{root}/Default"
    pages = [
        (1, "https://www.example.org/lanterns", "Lanterns of the North", 3, 1, t(4, 10, 0)),
        (2, "https://search.example.com/search?q=brass+lantern", "brass lantern - Search", 1, 0, t(4, 10, 2)),
        (3, "https://shop.example.net/item/42", "Brass lantern, item 42", 2, 0, t(4, 10, 5)),
        (4, "https://files.example.net/catalog.pdf", "catalog.pdf", 1, 0, t(4, 10, 7)),
    ]
    urls = [{"id": i, "url": u, "title": ti, "visit_count": vc, "typed_count": tc, "last_visit_time": webkit_us(w), "hidden": 0}
            for i, u, ti, vc, tc, w in pages]
    visits = [
        {"id": 1, "url": 1, "visit_time": webkit_us(t(4, 10, 0)), "from_visit": 0, "transition": 0x30000001, "segment_id": 1, "visit_duration": 12_000_000},
        {"id": 2, "url": 2, "visit_time": webkit_us(t(4, 10, 2)), "from_visit": 1, "transition": 0x2000000A, "segment_id": 2, "visit_duration": 0},
        {"id": 3, "url": 3, "visit_time": webkit_us(t(4, 10, 5)), "from_visit": 2, "transition": 0x00000000, "segment_id": 3, "visit_duration": 45_000_000},
        {"id": 4, "url": 1, "visit_time": webkit_us(t(5, 9, 30)), "from_visit": 0, "transition": 0x30000001, "segment_id": 1, "visit_duration": 3_000_000},
    ]
    dl_dir = "C:\\Users\\quorvin\\Downloads\\" if windows else "/home/quorvin/Downloads/" if root.startswith("home/") else "/Users/quorvin/Downloads/"
    downloads = [
        {"id": 1, "guid": "00000000-0000-4000-8000-00000000d001", "current_path": dl_dir + "catalog.pdf", "target_path": dl_dir + "catalog.pdf",
         "start_time": webkit_us(t(4, 10, 7)), "received_bytes": 20480, "total_bytes": 20480, "state": 1, "danger_type": 0,
         "interrupt_reason": 0, "hash": b"", "end_time": webkit_us(t(4, 10, 8)), "opened": 1, "last_access_time": webkit_us(t(4, 11, 0)),
         "transient": 0, "referrer": "https://shop.example.net/item/42", "site_url": "https://files.example.net/",
         "tab_url": "https://shop.example.net/item/42", "tab_referrer_url": "", "http_method": "GET", "by_ext_id": "", "by_ext_name": "",
         "etag": "", "last_modified": "", "mime_type": "application/pdf", "original_mime_type": "application/pdf"},
        {"id": 2, "guid": "00000000-0000-4000-8000-00000000d002", "current_path": dl_dir + "map.png.crdownload", "target_path": dl_dir + "map.png",
         "start_time": webkit_us(t(5, 9, 31)), "received_bytes": 1024, "total_bytes": 8192, "state": 2, "danger_type": 0,
         "interrupt_reason": 40, "hash": b"", "end_time": 0, "opened": 0, "last_access_time": 0,
         "transient": 0, "referrer": "", "site_url": "https://www.example.org/", "tab_url": "https://www.example.org/lanterns",
         "tab_referrer_url": "", "http_method": "GET", "by_ext_id": "", "by_ext_name": "", "etag": "", "last_modified": "",
         "mime_type": "image/png", "original_mime_type": "image/png"},
    ]
    chains = [
        {"id": 1, "chain_index": 0, "url": "https://shop.example.net/download/42"},
        {"id": 1, "chain_index": 1, "url": "https://files.example.net/catalog.pdf"},
        {"id": 2, "chain_index": 0, "url": "https://www.example.org/map.png"},
    ]
    kst = [{"keyword_id": 2, "url_id": 2, "term": "brass lantern", "normalized_term": "brass lantern", "lower_term": "brass lantern"}]
    sqlite_db(package, f"{prof}/History", HISTORY_DDL, {
        "meta": [{"key": "version", "value": "67"}],
        "urls": urls, "visits": visits, "keyword_search_terms": kst, "downloads": downloads, "downloads_url_chains": chains,
    })

    cookies = []
    for i, (host, name, val, days) in enumerate([(".example.org", "session", "", 0), ("shop.example.net", "cart", "", 30), (".example.com", "pref", "lang=zz", 365)]):
        created = t(4, 10, i)
        cookies.append({
            "creation_utc": webkit_us(created), "host_key": host, "top_frame_site_key": "", "name": name, "value": val,
            "encrypted_value": b"v10" + bytes(range(16 + i)) if not val else b"", "path": "/",
            "expires_utc": webkit_us(t(4 + min(days, 20), 10, i)) if days else 0, "is_secure": 1, "is_httponly": i % 2,
            "last_access_utc": webkit_us(t(5, 9, 30 + i)), "has_expires": 1 if days else 0, "is_persistent": 1 if days else 0,
            "priority": 1, "samesite": -1, "source_scheme": 2, "source_port": 443, "last_update_utc": webkit_us(created),
        })
    sqlite_db(package, f"{prof}/Network/Cookies", COOKIES_DDL, {"meta": [{"key": "version", "value": "21"}], "cookies": cookies})

    autofill = [
        {"name": "search", "value": "brass lantern", "value_lower": "brass lantern", "date_created": unix(t(4, 10, 2)), "date_last_used": unix(t(5, 9, 0)), "count": 2},
        {"name": "city", "value": "Lanternhold", "value_lower": "lanternhold", "date_created": unix(t(4, 10, 6)), "date_last_used": unix(t(4, 10, 6)), "count": 1},
        {"name": "nickname", "value": "Quorvin", "value_lower": "quorvin", "date_created": unix(t(4, 10, 6)), "date_last_used": unix(t(6, 8, 0)), "count": 3},
    ]
    sqlite_db(package, f"{prof}/Web Data", WEBDATA_DDL, {"meta": [{"key": "version", "value": "120"}], "autofill": autofill})

    def node(i, name, url, when):
        n = {"date_added": str(webkit_us(when)), "date_last_used": "0", "guid": f"00000000-0000-4000-8000-0000000b{i:04d}",
             "id": str(i), "name": name, "type": "url" if url else "folder"}
        if url:
            n["url"] = url
        else:
            n["children"] = []
            n["date_modified"] = str(webkit_us(when))
        return n

    bar_folder = node(5, "Workshop", None, t(4, 9, 0))
    bar_folder["children"].append(node(6, "Nested item (not reported)", "https://www.example.org/nested", t(4, 9, 1)))
    bookmarks = {
        "checksum": "00000000000000000000000000000000",
        "roots": {
            "bookmark_bar": {"children": [node(4, "Lanterns", "https://www.example.org/lanterns", t(4, 10, 1)), bar_folder],
                             "date_added": str(webkit_us(t(1, 8, 0))), "id": "1", "name": "Bookmarks bar", "type": "folder"},
            "other": {"children": [node(7, "Shop item 42", "https://shop.example.net/item/42", t(4, 10, 6))],
                      "date_added": str(webkit_us(t(1, 8, 0))), "id": "2", "name": "Other bookmarks", "type": "folder"},
            "synced": {"children": [], "date_added": str(webkit_us(t(1, 8, 0))), "id": "3", "name": "Mobile bookmarks", "type": "folder"},
        },
        "version": 1,
    }
    json_file(package, f"{prof}/Bookmarks", bookmarks)
