"""Seed fixtures for com.google.android.dialer (Google Phone): annotated_call_log.db and dialer.db.

Columns after ALEAPP googleDialer.py (:157-163, :292-297). All values synthetic.
"""

from _common import report, sqlite_fixture, unix_ms
from _protobuf import message

PKG = "com.google.android.dialer"
BASE = "data/data/com.google.android.dialer/databases"

ACL_SCHEMA = """
CREATE TABLE AnnotatedCallLog (_id INTEGER PRIMARY KEY, timestamp INTEGER, name TEXT, number BLOB,
  formatted_number TEXT, raw_number TEXT, presentation INTEGER, duration INTEGER, data_usage INTEGER,
  number_type_label TEXT, is_read INTEGER, new INTEGER, geocoded_location TEXT, phone_account_component_name TEXT,
  phone_account_id TEXT, features INTEGER, transcription TEXT, voicemail_uri TEXT, call_type INTEGER,
  is_voicemail_call INTEGER, voicemail_call_tag TEXT, voicemail_transcription TEXT);
"""

DIALER_SCHEMA = """
CREATE TABLE cached_number_contacts (normalized_number TEXT PRIMARY KEY NOT NULL, number TEXT NOT NULL,
  phone_type INTEGER DEFAULT 0, phone_label TEXT, display_name TEXT, has_photo INTEGER DEFAULT 0,
  has_thumbnail INTEGER DEFAULT 0, photo_uri TEXT, time_last_updated INTEGER NOT NULL, source_name TEXT,
  source_type INTEGER DEFAULT 0, source_id TEXT, lookup_key TEXT);
CREATE TABLE smartdial_table (id INTEGER PRIMARY KEY AUTOINCREMENT, data_id INTEGER, phone_number TEXT,
  contact_id INTEGER, lookup_key TEXT, display_name TEXT);
"""

SPAM_SCHEMA = """
CREATE TABLE `SpamCall` (`id` TEXT NOT NULL, `persistableSpamStatus` BLOB NOT NULL, PRIMARY KEY(`id`));
"""

STIR_SHAKEN_SCHEMA = """
CREATE TABLE `StirShakenEntity` (`callCreationTimeMillis` INTEGER NOT NULL, `stirShakenStatus` TEXT NOT NULL,
  PRIMARY KEY(`callCreationTimeMillis`));
"""


def spam_and_stir_shaken() -> list:
    """spam_call_database (id = call creation time in ms as text, protobuf status) and files/stir_shaken.db."""
    t1, t2, t3 = unix_ms(3, 2, 9, 15, 4), unix_ms(3, 2, 18, 40), unix_ms(3, 5, 10)
    spam = [
        dict(id=str(t1), persistableSpamStatus=message((1, t1), (2, 2), (4, 1), (7, 2), (9, 2), (10, [(6, 0), (7, 0)]))),
        dict(id=str(t2), persistableSpamStatus=message((1, t2), (4, 0), (13, [(1, 0)]))),
    ]
    stir = [
        dict(callCreationTimeMillis=t1, stirShakenStatus="STIR_SHAKEN_VERIFIED"),
        dict(callCreationTimeMillis=t2, stirShakenStatus="STIR_SHAKEN_FAILED"),
        dict(callCreationTimeMillis=t3, stirShakenStatus="STIR_SHAKEN_UNKNOWN"),
    ]
    return [
        sqlite_fixture(PKG, f"{BASE}/spam_call_database", SPAM_SCHEMA, {"SpamCall": spam}),
        sqlite_fixture(PKG, "data/data/com.google.android.dialer/files/stir_shaken.db", STIR_SHAKEN_SCHEMA,
                       {"StirShakenEntity": stir}),
    ]


def main() -> None:
    acl = [
        dict(_id=1, timestamp=unix_ms(3, 2, 9, 15, 4), formatted_number="+999 1234 5601", raw_number="+99912345601",
             presentation=1, duration=184, is_read=1, new=0, geocoded_location="Testland", phone_account_id="1",
             call_type=1, is_voicemail_call=0, voicemail_transcription=None),
        dict(_id=2, timestamp=unix_ms(3, 2, 18, 40), formatted_number="+999 1234 5602", raw_number="+99912345602",
             presentation=1, duration=0, is_read=0, new=1, geocoded_location="Testland", phone_account_id="1",
             call_type=3, is_voicemail_call=0, voicemail_transcription=None),
        dict(_id=3, timestamp=unix_ms(3, 4, 21, 0, 12), formatted_number="+999 1234 5601", raw_number="+99912345601",
             presentation=1, duration=12, is_read=1, new=0, geocoded_location="Testland", phone_account_id="1",
             call_type=4, is_voicemail_call=1, voicemail_transcription="call me back about the lantern order"),
        dict(_id=4, timestamp=unix_ms(3, 5, 10), formatted_number=None, raw_number="", presentation=2, duration=40,
             is_read=1, new=0, geocoded_location=None, phone_account_id="1", call_type=1, is_voicemail_call=0),
    ]
    cached = [
        dict(normalized_number="+99912345602", number="+999 1234 5602", phone_label="Business", display_name="Testtown Bakery",
             photo_uri=None, time_last_updated=unix_ms(3, 2, 18, 41), source_name="Business listing", lookup_key="seed-lk-1"),
        dict(normalized_number="+99912345609", number="+999 1234 5609", phone_label=None, display_name="Harbour Library",
             photo_uri="content://seed/photo/9", time_last_updated=unix_ms(3, 7, 12), source_name="Business listing", lookup_key="seed-lk-2"),
        dict(normalized_number="+99912345610", number="+999 1234 5610", phone_label="Mobile", display_name="Yselda Fennimore",
             photo_uri=None, time_last_updated=unix_ms(3, 9, 16, 5), source_name="Directory", lookup_key="seed-lk-3"),
    ]
    report([
        sqlite_fixture(PKG, f"{BASE}/annotated_call_log.db", ACL_SCHEMA, {"AnnotatedCallLog": acl}),
        sqlite_fixture(PKG, f"{BASE}/dialer.db", DIALER_SCHEMA, {"cached_number_contacts": cached}),
    ] + spam_and_stir_shaken())


if __name__ == "__main__":
    main()
