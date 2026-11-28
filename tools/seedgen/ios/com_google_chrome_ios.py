"""Chrome for iOS fixture: Library/Application Support/Google/Chrome/Default/History (Chromium history schema subset)
as read by iLEAPP scripts/artifacts/chrome.py (MIT). Times are WebKit microseconds (since 1601)."""

from seedlib import EMAILS, NAMES, UUID1, sqlite_db, sqlite_db_v, t, unix, webkit_us, write_synth_truth

PACKAGES = ["com.google.chrome.ios"]

DDL = """
CREATE TABLE urls (id INTEGER PRIMARY KEY AUTOINCREMENT, url LONGVARCHAR, title LONGVARCHAR, visit_count INTEGER DEFAULT 0 NOT NULL,
  typed_count INTEGER DEFAULT 0 NOT NULL, last_visit_time INTEGER NOT NULL, hidden INTEGER DEFAULT 0 NOT NULL);
CREATE TABLE visits (id INTEGER PRIMARY KEY AUTOINCREMENT, url INTEGER NOT NULL, visit_time INTEGER NOT NULL, from_visit INTEGER,
  transition INTEGER DEFAULT 0 NOT NULL, segment_id INTEGER, visit_duration INTEGER DEFAULT 0 NOT NULL);
CREATE TABLE keyword_search_terms (keyword_id INTEGER NOT NULL, url_id INTEGER NOT NULL, term LONGVARCHAR NOT NULL,
  normalized_term LONGVARCHAR NOT NULL);
CREATE TABLE downloads (id INTEGER PRIMARY KEY, guid VARCHAR NOT NULL, current_path LONGVARCHAR NOT NULL, target_path LONGVARCHAR NOT NULL,
  start_time INTEGER NOT NULL, received_bytes INTEGER NOT NULL, total_bytes INTEGER NOT NULL, state INTEGER NOT NULL,
  danger_type INTEGER NOT NULL, interrupt_reason INTEGER NOT NULL, end_time INTEGER NOT NULL, opened INTEGER NOT NULL,
  last_access_time INTEGER NOT NULL, referrer VARCHAR NOT NULL, tab_url VARCHAR NOT NULL, mime_type VARCHAR(255) NOT NULL);
"""


def generate() -> None:
    urls = [
        {"id": 1, "url": "https://www.google.com/search?q=lantern+festival", "title": "lantern festival - Google Search", "visit_count": 1, "typed_count": 0, "last_visit_time": webkit_us(t(4, 19, 0, month=4))},
        {"id": 2, "url": "https://www.example.org/festival", "title": "Lantern Festival", "visit_count": 2, "typed_count": 0, "last_visit_time": webkit_us(t(4, 19, 5, month=4))},
        {"id": 3, "url": "https://maps.example.com/harbor", "title": "Harbor map", "visit_count": 1, "typed_count": 1, "last_visit_time": webkit_us(t(5, 8, 0, month=4))},
    ]
    visits = [
        {"id": 1, "url": 1, "visit_time": webkit_us(t(4, 19, 0, month=4)), "from_visit": 0, "transition": 0x30000001 | 0x02000000, "visit_duration": 5_000_000},
        {"id": 2, "url": 2, "visit_time": webkit_us(t(4, 19, 1, month=4)), "from_visit": 1, "transition": 0, "visit_duration": 240_000_000},
        {"id": 3, "url": 2, "visit_time": webkit_us(t(4, 19, 5, month=4)), "from_visit": 0, "transition": 8, "visit_duration": 0},
        {"id": 4, "url": 3, "visit_time": webkit_us(t(5, 8, 0, month=4)), "from_visit": 0, "transition": 1, "visit_duration": 30_000_000},
    ]
    dl = [{"id": 1, "guid": "00000000-0000-4000-8000-000000000d01", "current_path": "/var/mobile/Downloads/program.pdf",
           "target_path": "/var/mobile/Downloads/program.pdf", "start_time": webkit_us(t(4, 19, 3, month=4)), "received_bytes": 51200,
           "total_bytes": 51200, "state": 1, "danger_type": 0, "interrupt_reason": 0, "end_time": webkit_us(t(4, 19, 4, month=4)), "opened": 1,
           "last_access_time": 0, "referrer": "https://www.example.org/festival", "tab_url": "https://www.example.org/festival", "mime_type": "application/pdf"}]
    sqlite_db("com.google.chrome.ios", f"private/var/mobile/Containers/Data/Application/{UUID1}/Library/Application Support/Google/Chrome/Default/History", DDL, {
        "urls": urls, "visits": visits, "downloads": dl,
        "keyword_search_terms": [{"keyword_id": 2, "url_id": 1, "term": "lantern festival", "normalized_term": "lantern festival"}],
    })
    profile_dbs()


# --- iOS 26.5 profile databases (status: tested, value checks in truth/com.google.chrome.ios/26.5) ---------------
# Structure from `flowN6 inspect` of an iOS 26.5 Chrome container: the profile folder is named by a UUID
# (Library/Application Support/Google/Chrome/<uuid>/) and holds Web Data (autofill, addresses + address_type_tokens),
# Shortcuts (omni_box_shortcuts), Favicons (icon_mapping, favicons, favicon_bitmaps), Login Data and
# Login Data For Account (logins). Only the tables and columns the descriptions read (plus neighbours) are created.

VER = "26.5"
PROFILE = f"private/var/mobile/Containers/Data/Application/00000000-0000-4000-8000-0000000000c1/Library/Application Support/Google/Chrome/00000000-0000-4000-8000-0000000000c9"

WEB_DATA = """
CREATE TABLE meta(key LONGVARCHAR NOT NULL UNIQUE PRIMARY KEY, value LONGVARCHAR);
CREATE TABLE autofill (name VARCHAR, value VARCHAR, value_lower VARCHAR, date_created INTEGER DEFAULT 0, date_last_used INTEGER DEFAULT 0,
  count INTEGER DEFAULT 1, PRIMARY KEY (name, value));
CREATE TABLE addresses (guid VARCHAR PRIMARY KEY, use_count INTEGER NOT NULL DEFAULT 0, use_date INTEGER NOT NULL DEFAULT 0,
  date_modified INTEGER NOT NULL DEFAULT 0, language_code VARCHAR, label VARCHAR, initial_creator_id INTEGER DEFAULT 0, record_type INTEGER);
CREATE TABLE address_type_tokens (guid VARCHAR, type INTEGER, value VARCHAR, verification_status INTEGER DEFAULT 0, observations BLOB,
  PRIMARY KEY (guid, type));
"""
SHORTCUTS = """
CREATE TABLE meta(key LONGVARCHAR NOT NULL UNIQUE PRIMARY KEY, value LONGVARCHAR);
CREATE TABLE omni_box_shortcuts(id VARCHAR PRIMARY KEY,text VARCHAR,fill_into_edit VARCHAR,url VARCHAR,document_type INTEGER,contents VARCHAR,
  contents_class VARCHAR,description VARCHAR,description_class VARCHAR,transition INTEGER,type INTEGER,keyword VARCHAR,last_access_time INTEGER,
  number_of_hits INTEGER);
"""
FAVICONS = """
CREATE TABLE meta(key LONGVARCHAR NOT NULL UNIQUE PRIMARY KEY, value LONGVARCHAR);
CREATE TABLE icon_mapping(id INTEGER PRIMARY KEY,page_url LONGVARCHAR NOT NULL,icon_id INTEGER,page_url_type INTEGER DEFAULT 0);
CREATE TABLE favicons(id INTEGER PRIMARY KEY,url LONGVARCHAR NOT NULL,icon_type INTEGER DEFAULT 1);
CREATE TABLE favicon_bitmaps(id INTEGER PRIMARY KEY,icon_id INTEGER NOT NULL,last_updated INTEGER DEFAULT 0,image_data BLOB,width INTEGER DEFAULT 0,
  height INTEGER DEFAULT 0,last_requested INTEGER DEFAULT 0);
"""
LOGINS = """
CREATE TABLE meta(key LONGVARCHAR NOT NULL UNIQUE PRIMARY KEY, value LONGVARCHAR);
CREATE TABLE logins (origin_url VARCHAR NOT NULL, action_url VARCHAR, username_element VARCHAR, username_value VARCHAR, password_element VARCHAR,
  password_value BLOB, submit_element VARCHAR, signon_realm VARCHAR NOT NULL, date_created INTEGER NOT NULL, blacklisted_by_user INTEGER NOT NULL,
  scheme INTEGER NOT NULL, password_type INTEGER, times_used INTEGER, form_data BLOB, display_name VARCHAR, icon_url VARCHAR, federation_url VARCHAR,
  skip_zero_click INTEGER, generation_upload_status INTEGER, possible_username_pairs BLOB, id INTEGER PRIMARY KEY AUTOINCREMENT,
  date_last_used INTEGER NOT NULL DEFAULT 0, moving_blocked_for BLOB, date_password_modified INTEGER NOT NULL DEFAULT 0,
  sender_email VARCHAR, sender_name VARCHAR, date_received INTEGER, sharing_notification_displayed INTEGER NOT NULL DEFAULT 0,
  keychain_identifier BLOB, sender_profile_image_url VARCHAR, date_last_filled INTEGER NOT NULL DEFAULT 0,
  actor_login_approved INTEGER NOT NULL DEFAULT 0, UNIQUE (origin_url, username_element, username_value, password_element, signon_realm));
"""
PNG_1X1 = bytes.fromhex("89504e470d0a1a0a0000000d4948445200000001000000010806000000"
                        "1f15c4890000000d49444154789c63f8cfc0f01f0005000201a5f3b0a40000000049454e44ae426082")


def login(origin: str, user: str, created, used, uid: int) -> dict:
    return {"id": uid, "origin_url": origin, "action_url": origin, "username_element": "email", "username_value": user,
            "password_element": "password", "password_value": b"v10" + bytes(range(16)), "submit_element": "",
            "signon_realm": origin.rsplit("/", 1)[0] + "/", "date_created": webkit_us(created), "blacklisted_by_user": 0,
            "scheme": 0, "password_type": 0, "times_used": 3, "date_last_used": webkit_us(used),
            "date_password_modified": webkit_us(created)}


def profile_dbs() -> None:
    guid = "00000000-0000-4000-8000-0000000000a7"
    sqlite_db_v("com.google.chrome.ios", VER, f"{PROFILE}/Web Data", WEB_DATA, {
        "meta": [{"key": "version", "value": "151"}],
        "autofill": [
            {"name": "search_query", "value": "ferry timetable", "value_lower": "ferry timetable",
             "date_created": unix(t(2, 8, 0, month=10)), "date_last_used": unix(t(9, 18, 30, month=10)), "count": 3},
            {"name": "postal_code", "value": "99901", "value_lower": "99901",
             "date_created": unix(t(5, 11, 0, month=10)), "date_last_used": unix(t(5, 11, 0, month=10)), "count": 1},
        ],
        "addresses": [{"guid": guid, "use_count": 2, "use_date": unix(t(8, 17, 0, month=10)), "date_modified": unix(t(1, 9, 0, month=10)),
                       "language_code": "", "label": "", "initial_creator_id": 70073, "record_type": 4}],
        "address_type_tokens": [
            {"guid": guid, "type": 3, "value": NAMES[1].split()[0], "verification_status": 1},
            {"guid": guid, "type": 5, "value": NAMES[1].split()[1], "verification_status": 1},
            {"guid": guid, "type": 7, "value": NAMES[1], "verification_status": 3},
            {"guid": guid, "type": 9, "value": EMAILS[1], "verification_status": 1},
            {"guid": guid, "type": 14, "value": "", "verification_status": 0},
            {"guid": guid, "type": 33, "value": "Port Ellery", "verification_status": 1},
        ],
    })
    sqlite_db_v("com.google.chrome.ios", VER, f"{PROFILE}/Shortcuts", SHORTCUTS, {
        "meta": [{"key": "version", "value": "2"}],
        "omni_box_shortcuts": [
            {"id": "00000000-0000-4000-8000-0000000000e1", "text": "lighth", "fill_into_edit": "lighthouse tours",
             "url": "https://www.google.com/search?q=lighthouse+tours", "document_type": 0, "contents": "lighthouse tours", "contents_class": "0,0",
             "description": "", "description_class": "", "transition": 5, "type": 7, "keyword": "google.com",
             "last_access_time": webkit_us(t(7, 20, 10, month=10)), "number_of_hits": 2},
            {"id": "00000000-0000-4000-8000-0000000000e2", "text": "exa", "fill_into_edit": "https://www.example.org/tides",
             "url": "https://www.example.org/tides", "document_type": 0, "contents": "www.example.org/tides", "contents_class": "0,1",
             "description": "Tide tables", "description_class": "0,0", "transition": 1, "type": 0, "keyword": "",
             "last_access_time": webkit_us(t(8, 7, 45, month=10)), "number_of_hits": 1},
        ],
    })
    sqlite_db_v("com.google.chrome.ios", VER, f"{PROFILE}/Favicons", FAVICONS, {
        "meta": [{"key": "version", "value": "9"}],
        "favicons": [{"id": 1, "url": "https://www.example.org/favicon.ico", "icon_type": 1}],
        "icon_mapping": [{"id": 1, "page_url": "https://www.example.org/tides", "icon_id": 1, "page_url_type": 0},
                         {"id": 2, "page_url": "https://www.example.org/", "icon_id": 1, "page_url_type": 0}],
        "favicon_bitmaps": [
            {"id": 1, "icon_id": 1, "last_updated": webkit_us(t(8, 7, 46, month=10)), "image_data": PNG_1X1, "width": 16, "height": 16,
             "last_requested": 0},
            {"id": 2, "icon_id": 1, "last_updated": webkit_us(t(8, 7, 46, month=10)), "image_data": PNG_1X1, "width": 32, "height": 32,
             "last_requested": webkit_us(t(9, 6, 0, month=10))},
        ],
    })
    sqlite_db_v("com.google.chrome.ios", VER, f"{PROFILE}/Login Data", LOGINS, {"meta": [{"key": "version", "value": "43"}], "logins": []})
    sqlite_db_v("com.google.chrome.ios", VER, f"{PROFILE}/Login Data For Account", LOGINS, {
        "meta": [{"key": "version", "value": "43"}],
        "logins": [login("https://accounts.example.com/signin", EMAILS[1], t(3, 12, 0, month=9), t(6, 19, 0, month=10), 1)],
    })
    af, ap, sc, fv, ld = ("ios/com.google.chrome.ios/autofill", "ios/com.google.chrome.ios/autofill_profiles",
                          "ios/com.google.chrome.ios/omnibox_shortcuts", "ios/com.google.chrome.ios/favicons",
                          "ios/com.google.chrome.ios/login_data")
    write_synth_truth("com.google.chrome.ios", VER, [af, ap, sc, fv, ld], [
        {"artifact": af, "match": {"name": "search_query"}, "expect": {
            "value": "ferry timetable", "date_created": "2026-10-02T08:00:00Z", "date_last_used": "2026-10-09T18:30:00Z", "count": 3}},
        {"artifact": af, "match": {"name": "postal_code"}, "expect": {"value": "99901", "count": 1}},
        {"artifact": ap, "match": {"guid": guid}, "expect": {
            "first_name": NAMES[1].split()[0], "last_name": NAMES[1].split()[1], "full_name": NAMES[1], "email": EMAILS[1],
            "phone": None, "city": "Port Ellery", "use_count": 2, "use_date": "2026-10-08T17:00:00Z", "date_modified": "2026-10-01T09:00:00Z"}},
        {"artifact": sc, "match": {"id": "00000000-0000-4000-8000-0000000000e1"}, "expect": {
            "typed": "lighth", "fill_into_edit": "lighthouse tours", "url": "https://www.google.com/search?q=lighthouse+tours",
            "keyword": "google.com", "last_access": "2026-10-07T20:10:00Z", "hits": 2, "transition": 5, "match_type": 7}},
        {"artifact": sc, "match": {"id": "00000000-0000-4000-8000-0000000000e2"}, "expect": {
            "description": "Tide tables", "keyword": None, "last_access": "2026-10-08T07:45:00Z"}},
        {"artifact": fv, "match": {"page_url": "https://www.example.org/tides"}, "expect": {
            "icon_url": "https://www.example.org/favicon.ico", "icon_type": 1, "width": 32, "height": 32,
            "icon_updated": "2026-10-08T07:46:00Z", "icon_requested": "2026-10-09T06:00:00Z"}},
        {"artifact": fv, "match": {"page_url": "https://www.example.org/"}, "expect": {"width": 32}},
        {"artifact": ld, "match": {"origin_url": "https://accounts.example.com/signin"}, "expect": {
            "username": EMAILS[1], "signon_realm": "https://accounts.example.com/", "date_created": "2026-09-03T12:00:00Z",
            "date_last_used": "2026-10-06T19:00:00Z", "times_used": 3, "never_save": False, "has_password": True,
            "store": "Login Data For Account"}},
    ])
