"""Seed fixtures for com.facebook.orca: msys_database_<uid> and threads_db2.

Tables/columns as read by ALEAPP scripts/artifacts/FacebookMessenger.py plus a few realistic
extra columns. All values synthetic.
"""

import json

from _common import report, sqlite_fixture, unix_ms

PKG = "com.facebook.orca"
BASE = "data/data/com.facebook.orca/databases"
ME = 100000000000001

MSYS_SCHEMA = """
CREATE TABLE _user_info (facebook_user_id INTEGER, user_name TEXT);
CREATE TABLE contacts (id INTEGER PRIMARY KEY, name TEXT, normalized_name_for_search TEXT, username TEXT,
  profile_picture_large_url TEXT, email_address TEXT, phone_number TEXT, is_messenger_user INTEGER,
  friendship_status INTEGER, birthday_timestamp INTEGER, contact_type INTEGER);
CREATE TABLE messages (message_id TEXT PRIMARY KEY, thread_key INTEGER, timestamp_ms INTEGER, sender_id INTEGER,
  text TEXT, is_admin_message INTEGER, send_status INTEGER, offline_threading_id TEXT);
CREATE TABLE attachments (attachment_fbid TEXT, message_id TEXT, thread_key INTEGER, filename TEXT,
  title_text TEXT, subtitle_text TEXT, playable_url_mime_type TEXT, playable_url TEXT);
CREATE TABLE call_log (call_id TEXT, thread_key INTEGER, call_timestamp_ms INTEGER, call_duration INTEGER,
  call_direction INTEGER, call_media_type INTEGER, has_been_seen INTEGER);
"""

THREADS_SCHEMA = """
CREATE TABLE threads (thread_key TEXT PRIMARY KEY, thread_fbid TEXT, name TEXT, timestamp_ms INTEGER);
CREATE TABLE messages (msg_id TEXT PRIMARY KEY, thread_key TEXT, action_id INTEGER, text TEXT, sender TEXT,
  is_not_forwardable INTEGER, timestamp_ms INTEGER, timestamp_sent_ms INTEGER, attachments TEXT, shares TEXT,
  msg_type INTEGER, snippet TEXT, generic_admin_message_extensible_data TEXT);
CREATE TABLE message_reactions (msg_id TEXT, reaction TEXT, user_key TEXT, reaction_timestamp INTEGER);
"""


def sender(uid: int, name: str) -> str:
    return json.dumps({"user_key": f"FACEBOOK:{uid}", "name": name})


def main() -> None:
    contacts = [
        dict(id=ME, name="Orrin Vasselby", normalized_name_for_search="orrin vasselby", username="orrin.vasselby",
             email_address=None, phone_number=None, is_messenger_user=1, friendship_status=0),
        dict(id=100000000000002, name="Quilla Marrowind", normalized_name_for_search="quilla marrowind",
             username="quilla.m", profile_picture_large_url="https://scontent.example.com/p/100000000000002.jpg",
             email_address="quilla@example.org", phone_number="+99912345601", is_messenger_user=1,
             friendship_status=2, birthday_timestamp=86400 * 240),
        dict(id=100000000000003, name="Borvin Taleck", normalized_name_for_search="borvin taleck",
             username="borvin.t", email_address=None, phone_number="+99912345602", is_messenger_user=1,
             friendship_status=2),
    ]
    msgs = [
        dict(message_id="mid.$c1", thread_key=100000000000002, timestamp_ms=unix_ms(7, 1, 9, 0, 0),
             sender_id=100000000000002, text="Breakfast at the harbour?", is_admin_message=0),
        dict(message_id="mid.$c2", thread_key=100000000000002, timestamp_ms=unix_ms(7, 1, 9, 3, 0),
             sender_id=ME, text="Sure, 8 tomorrow.", is_admin_message=0),
        dict(message_id="mid.$c3", thread_key=100000000000003, timestamp_ms=unix_ms(7, 2, 18, 20, 0),
             sender_id=100000000000003, text=None, is_admin_message=0),
        dict(message_id="mid.$c4", thread_key=100000000000003, timestamp_ms=unix_ms(7, 2, 18, 21, 0),
             sender_id=ME, text="Nice photo", is_admin_message=0),
    ]
    attachments = [dict(attachment_fbid="9001", message_id="mid.$c3", thread_key=100000000000003,
                        filename="image-9001.jpg", playable_url_mime_type="image/jpeg")]
    calls = [
        dict(call_id="c-1", thread_key=100000000000002, call_timestamp_ms=unix_ms(7, 3, 20, 0, 0), call_duration=420,
             call_direction=1, call_media_type=1, has_been_seen=1),
        dict(call_id="c-2", thread_key=100000000000003, call_timestamp_ms=unix_ms(7, 4, 8, 0, 0), call_duration=0,
             call_direction=2, call_media_type=2, has_been_seen=0),
    ]
    threads = [
        dict(thread_key=f"ONE_TO_ONE:100000000000002:{ME}", thread_fbid="100000000000002", name=None,
             timestamp_ms=unix_ms(3, 10)),
        dict(thread_key="GROUP:200000000000009", thread_fbid="200000000000009", name="Tidewatch",
             timestamp_ms=unix_ms(3, 11)),
    ]
    tmsgs = [
        dict(msg_id="m_t1", thread_key=f"ONE_TO_ONE:100000000000002:{ME}", text="Got the tickets",
             sender=sender(100000000000002, "Quilla Marrowind"), timestamp_ms=unix_ms(3, 10, 11, 0, 0),
             msg_type=0, snippet=None, attachments=None, shares=None),
        dict(msg_id="m_t2", thread_key=f"ONE_TO_ONE:100000000000002:{ME}", text="Great, thanks",
             sender=sender(ME, "Orrin Vasselby"), timestamp_ms=unix_ms(3, 10, 11, 4, 0), msg_type=0,
             snippet=None, attachments=None, shares=None),
        dict(msg_id="m_t3", thread_key="GROUP:200000000000009", text=None,
             sender=sender(100000000000003, "Borvin Taleck"), timestamp_ms=unix_ms(3, 11, 15, 30, 0), msg_type=0,
             snippet="sent a link",
             attachments=json.dumps([{"filename": "map.png", "mime_type": "image/png"}]),
             shares=json.dumps([{"name": "Tide tables", "description": "Weekly tides",
                                 "href": "https://tides.example.com/week"}])),
        dict(msg_id="m_t4", thread_key="GROUP:200000000000009", text="Admin note",
             sender=sender(ME, "Orrin Vasselby"), timestamp_ms=unix_ms(3, 11, 15, 31, 0), msg_type=-1,
             generic_admin_message_extensible_data='{"x":1}'),
    ]
    report([
        sqlite_fixture(PKG, f"{BASE}/msys_database_{ME}", MSYS_SCHEMA, {
            "_user_info": [dict(facebook_user_id=ME, user_name="orrin.vasselby")],
            "contacts": contacts, "messages": msgs, "attachments": attachments, "call_log": calls,
        }),
        sqlite_fixture(PKG, f"{BASE}/threads_db2", THREADS_SCHEMA, {
            "threads": threads, "messages": tmsgs,
            "message_reactions": [dict(msg_id="m_t1", reaction="❤", user_key=f"FACEBOOK:{ME}",
                                       reaction_timestamp=unix_ms(3, 10, 11, 5, 0))],
        }),
    ])



if __name__ == "__main__":
    main()
