"""Seed fixtures for com.android.providers.contacts: calllog.db and contacts2.db.

Schemas: calls table after Plaso android_calls.py (SCHEMAS) plus the columns ALEAPP calllog.py
reads (phone_account_address, transcription, deleted); contacts2.db tables reduced to the columns
ALEAPP contacts.py joins. All values synthetic.
"""

from _common import report, sqlite_fixture, unix_ms

PKG = "com.android.providers.contacts"
BASE = "data/data/com.android.providers.contacts/databases"

CALLS_SCHEMA = """
CREATE TABLE android_metadata (locale TEXT);
CREATE TABLE calls (_id INTEGER PRIMARY KEY AUTOINCREMENT, number TEXT, date INTEGER, duration INTEGER,
  type INTEGER, new INTEGER, name TEXT, numbertype INTEGER, numberlabel TEXT, countryiso TEXT,
  voicemail_uri TEXT, is_read INTEGER, geocoded_location TEXT, lookup_uri TEXT, matched_number TEXT,
  normalized_number TEXT, photo_id INTEGER NOT NULL DEFAULT 0, formatted_number TEXT, _data TEXT,
  has_content INTEGER, mime_type TEXT, source_data TEXT, source_package TEXT, state INTEGER,
  phone_account_address TEXT, transcription TEXT, deleted INTEGER NOT NULL DEFAULT 0);
"""

CONTACTS_SCHEMA = """
CREATE TABLE android_metadata (locale TEXT);
CREATE TABLE mimetypes (_id INTEGER PRIMARY KEY AUTOINCREMENT, mimetype TEXT NOT NULL);
CREATE TABLE contacts (_id INTEGER PRIMARY KEY AUTOINCREMENT, name_raw_contact_id INTEGER, photo_id INTEGER,
  times_contacted INTEGER NOT NULL DEFAULT 0, last_time_contacted INTEGER, starred INTEGER NOT NULL DEFAULT 0,
  has_phone_number INTEGER NOT NULL DEFAULT 0, lookup TEXT, contact_last_updated_timestamp INTEGER);
CREATE TABLE raw_contacts (_id INTEGER PRIMARY KEY AUTOINCREMENT, account_id INTEGER, contact_id INTEGER,
  deleted INTEGER NOT NULL DEFAULT 0, display_name TEXT, display_name_alt TEXT, sort_key TEXT);
CREATE TABLE data (_id INTEGER PRIMARY KEY AUTOINCREMENT, package_id INTEGER, mimetype_id INTEGER NOT NULL,
  raw_contact_id INTEGER NOT NULL, is_primary INTEGER NOT NULL DEFAULT 0, data1 TEXT, data2 TEXT, data3 TEXT);
"""


def main() -> None:
    calls = [
        dict(number="+99912345601", date=unix_ms(3, 2, 9, 15, 4), duration=184, type=1, name="Quilla Marrowind",
             countryiso="ZZ", geocoded_location="Testland", phone_account_address="+99912340000", transcription=None),
        dict(number="+99912345602", date=unix_ms(3, 2, 18, 40, 0), duration=0, type=3, name=None,
             countryiso="ZZ", geocoded_location="Testland", phone_account_address="+99912340000", transcription=None),
        dict(number="+99912345603", date=unix_ms(3, 3, 7, 5, 30), duration=61, type=2, name="Borvin Taleck",
             countryiso="ZZ", geocoded_location=None, phone_account_address=None, transcription=None),
        dict(number="+99912345601", date=unix_ms(3, 4, 21, 0, 12), duration=12, type=4, name="Quilla Marrowind",
             countryiso="ZZ", geocoded_location="Testland", phone_account_address="+99912340000",
             transcription="call me back about the lantern order"),
    ]
    mimetypes = [
        dict(_id=1, mimetype="vnd.android.cursor.item/name"),
        dict(_id=5, mimetype="vnd.android.cursor.item/phone_v2"),
        dict(_id=6, mimetype="vnd.android.cursor.item/email_v2"),
    ]
    contacts = [
        dict(_id=1, name_raw_contact_id=1, has_phone_number=1, lookup="0r1-QM", contact_last_updated_timestamp=unix_ms(2, 1)),
        dict(_id=2, name_raw_contact_id=2, has_phone_number=1, lookup="0r2-BT", contact_last_updated_timestamp=unix_ms(2, 3)),
        dict(_id=3, name_raw_contact_id=3, has_phone_number=0, lookup="0r3-YF", contact_last_updated_timestamp=unix_ms(2, 7)),
    ]
    raw = [
        dict(_id=1, account_id=1, contact_id=1, display_name="Quilla Marrowind"),
        dict(_id=2, account_id=1, contact_id=2, display_name="Borvin Taleck"),
        dict(_id=3, account_id=1, contact_id=3, display_name="Yselda Fennimore"),
    ]
    data = [
        dict(mimetype_id=1, raw_contact_id=1, data1="Quilla Marrowind"),
        dict(mimetype_id=5, raw_contact_id=1, data1="+99912345601", data2="2"),
        dict(mimetype_id=6, raw_contact_id=1, data1="quilla@example.org", data2="1"),
        dict(mimetype_id=5, raw_contact_id=2, data1="+99912345603", data2="2"),
        dict(mimetype_id=6, raw_contact_id=3, data1="yselda@example.net", data2="1"),
    ]
    report([
        sqlite_fixture(PKG, f"{BASE}/calllog.db", CALLS_SCHEMA, {"calls": calls}),
        sqlite_fixture(PKG, f"{BASE}/contacts2.db", CONTACTS_SCHEMA,
                       {"mimetypes": mimetypes, "contacts": contacts, "raw_contacts": raw, "data": data}),
    ])


if __name__ == "__main__":
    main()
