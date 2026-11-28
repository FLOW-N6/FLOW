"""Seed fixture for com.google.android.apps.messaging: bugle_db (parts, messages, participants, conversations).

Columns after ALEAPP googleMessages.py (:74-98). sub_id -2 = other participant, -1 = self
(googleMessages.py:10-14). All values synthetic.

Also bugle_backup_db (the app's local backup copy of messages_backup / parts_backup / participants_backup /
conversations_backup; schema as written by the Android app, reduced to the columns that matter). It holds
its own synthetic rows (ids independent of the bugle_db fixture).
"""

from _common import report, sqlite_fixture, unix_ms

PKG = "com.google.android.apps.messaging"
DB = "data/data/com.google.android.apps.messaging/databases/bugle_db"

SCHEMA = """
CREATE TABLE conversations (_id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT, latest_message_id INTEGER,
  snippet_text TEXT, sort_timestamp INTEGER);
CREATE TABLE participants (_id INTEGER PRIMARY KEY AUTOINCREMENT, sub_id INTEGER DEFAULT -2, normalized_destination TEXT,
  display_destination TEXT, full_name TEXT, first_name TEXT);
CREATE TABLE messages (_id INTEGER PRIMARY KEY AUTOINCREMENT, conversation_id INTEGER, sender_id INTEGER,
  sent_timestamp INTEGER, received_timestamp INTEGER, message_protocol INTEGER, message_status INTEGER);
CREATE TABLE parts (_id INTEGER PRIMARY KEY AUTOINCREMENT, message_id INTEGER, text TEXT, uri TEXT, content_type TEXT,
  width INTEGER, height INTEGER, timestamp INTEGER, conversation_id INTEGER, file_size_bytes INTEGER DEFAULT -1,
  local_cache_path TEXT);
"""

BACKUP_DB = "data/data/com.google.android.apps.messaging/databases/bugle_backup_db"

BACKUP_SCHEMA = """
CREATE TABLE backup_metadata (created_timestamp INT, schema_version INT, backup_id TEXT);
CREATE TABLE conversations_backup (_id INTEGER PRIMARY KEY, snippet_text TEXT, archive_status INT DEFAULT(0),
  most_recent_timestamp_ms INT, subject TEXT, name TEXT, name_is_automatic INTEGER DEFAULT(1), conversation_type INT);
CREATE TABLE participants_backup (_id INTEGER PRIMARY KEY, normalized_destination TEXT, send_destination TEXT,
  display_destination TEXT, first_name TEXT, full_name TEXT, is_self INT, blocked INT, participant_type INT,
  is_spam INT, country_code TEXT);
CREATE TABLE messages_backup (_id INTEGER PRIMARY KEY, message_persistence_id TEXT, message_status INT, seen INT,
  read INT, conversation_id INT, sender_participant_id INT, self_participant_id INT, mms_subject TEXT,
  received_timestamp INT, sent_timestamp INT, protocol INT, rcs_message_id TEXT, is_hidden INT);
CREATE TABLE parts_backup (_id INTEGER PRIMARY KEY, message_id INT, content_type TEXT, source INT DEFAULT(13),
  text TEXT, width INT DEFAULT(-1), height INT DEFAULT(-1), longitude REAL, latitude REAL, file_name TEXT,
  duration INT, attachment_id TEXT, content_description TEXT);
"""


def backup_fixture():
    conversations = [dict(_id=1, name="Quilla Marrowind", most_recent_timestamp_ms=unix_ms(7, 3, 8), conversation_type=0),
                     dict(_id=2, name="Borvin Taleck", most_recent_timestamp_ms=unix_ms(7, 2, 18), conversation_type=0)]
    participants = [
        dict(_id=1, normalized_destination="+99912340000", display_destination="+99912340000", full_name=None, is_self=1),
        dict(_id=2, normalized_destination="+99912345601", display_destination="+99912345601",
             full_name="Quilla Marrowind", is_self=0),
        dict(_id=3, normalized_destination="+99912345603", display_destination="+99912345603",
             full_name="Borvin Taleck", is_self=0),
    ]
    messages = [
        dict(_id=11, message_persistence_id="mp-0011", message_status=100, seen=1, read=1, conversation_id=1,
             sender_participant_id=2, self_participant_id=1, received_timestamp=unix_ms(7, 1, 9),
             sent_timestamp=unix_ms(7, 1, 8, 59, 58), protocol=0),
        dict(_id=12, message_persistence_id="mp-0012", message_status=1, seen=1, read=1, conversation_id=1,
             sender_participant_id=1, self_participant_id=1, received_timestamp=unix_ms(7, 3, 8),
             sent_timestamp=unix_ms(7, 3, 8), protocol=3, rcs_message_id="rcs-0012"),
        dict(_id=13, message_persistence_id="mp-0013", message_status=100, seen=1, read=0, conversation_id=2,
             sender_participant_id=3, self_participant_id=1, received_timestamp=unix_ms(7, 2, 18, 5),
             sent_timestamp=unix_ms(7, 2, 18, 4, 59), protocol=1, mms_subject="Stall"),
    ]
    parts = [
        dict(_id=21, message_id=11, content_type="text/plain", text="Is the lantern order ready?", latitude=0.0,
             longitude=0.0),
        dict(_id=22, message_id=12, content_type="text/plain", text="Cancel the second crate please"),
        dict(_id=23, message_id=13, content_type="image/jpeg", width=640, height=480, file_name="stall0003.jpg",
             attachment_id="att-0023"),
        dict(_id=24, message_id=13, content_type="text/plain", text="Meet at the stall", latitude=0.5123,
             longitude=0.2456),
    ]
    meta = [dict(created_timestamp=unix_ms(7, 4, 2), schema_version=440, backup_id="00000000-0000-4000-8000-000000000441")]
    return sqlite_fixture(PKG, BACKUP_DB, BACKUP_SCHEMA, {
        "backup_metadata": meta, "conversations_backup": conversations, "participants_backup": participants,
        "messages_backup": messages, "parts_backup": parts})


def main() -> None:
    conversations = [dict(_id=1, name="Quilla Marrowind", sort_timestamp=unix_ms(7, 1, 9, 3)),
                     dict(_id=2, name="Borvin Taleck", sort_timestamp=unix_ms(7, 2, 18))]
    participants = [
        dict(_id=1, sub_id=-1, normalized_destination="+99912340000", display_destination="+99912340000", full_name="Me"),
        dict(_id=2, sub_id=-2, normalized_destination="+99912345601", display_destination="+99912345601", full_name="Quilla Marrowind"),
        dict(_id=3, sub_id=-2, normalized_destination="+99912345603", display_destination="+99912345603", full_name="Borvin Taleck"),
    ]
    messages = [
        dict(_id=1, conversation_id=1, sender_id=2, sent_timestamp=unix_ms(7, 1, 9), received_timestamp=unix_ms(7, 1, 9), message_protocol=0),
        dict(_id=2, conversation_id=1, sender_id=1, sent_timestamp=unix_ms(7, 1, 9, 3), received_timestamp=unix_ms(7, 1, 9, 3), message_protocol=0),
        dict(_id=3, conversation_id=2, sender_id=3, sent_timestamp=unix_ms(7, 2, 18), received_timestamp=unix_ms(7, 2, 18), message_protocol=1),
    ]
    parts = [
        dict(message_id=1, text="Is the lantern order ready?", content_type="text/plain", timestamp=unix_ms(7, 1, 9),
             conversation_id=1, file_size_bytes=-1, local_cache_path=None),
        dict(message_id=2, text="Tomorrow morning", content_type="text/plain", timestamp=unix_ms(7, 1, 9, 3),
             conversation_id=1, file_size_bytes=-1, local_cache_path=None),
        dict(message_id=3, text=None, content_type="image/jpeg", timestamp=unix_ms(7, 2, 18), conversation_id=2,
             file_size_bytes=84512, local_cache_path="/data/user/0/com.google.android.apps.messaging/cache/parts/p0003.jpg",
             uri="content://mms/part/3", width=640, height=480),
        dict(message_id=3, text="Photo of the market stall", content_type="text/plain", timestamp=unix_ms(7, 2, 18),
             conversation_id=2, file_size_bytes=-1, local_cache_path=None),
    ]
    report([sqlite_fixture(PKG, DB, SCHEMA, {"conversations": conversations, "participants": participants,
                                             "messages": messages, "parts": parts}),
            backup_fixture()])


if __name__ == "__main__":
    main()
