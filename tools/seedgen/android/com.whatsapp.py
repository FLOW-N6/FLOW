"""Seed fixtures for com.whatsapp: msgstore.db and wa.db.

Schemas reduced to the tables/columns ALEAPP scripts/artifacts/WhatsApp.py reads (message, chat, jid,
message_media, message_location, call_log; wa_contacts) plus a few realistic extra columns.
All values synthetic.

Note: real jids end in @s.whatsapp.net / @g.us and look like e-mail addresses to the PII gate
(docs/description-format.md). The fixture keeps the user@server structure but uses the reserved
test domains s.whatsapp.test / g.us.test. The queries do not depend on the server part except
the @newsletter filter (which has no dot and is kept as is).

Channels (@newsletter): newsletter and newsletter_message (schema of current Android msgstore.db, reduced)
carry the channel name and per-post counters for android/com.whatsapp/channel_messages. Chat 4 is a
channel the account has left (no newsletter row).
"""

from _common import report, sqlite_fixture, unix_ms

PKG = "com.whatsapp"
BASE = "data/data/com.whatsapp/databases"

MSGSTORE_SCHEMA = """
CREATE TABLE jid (_id INTEGER PRIMARY KEY AUTOINCREMENT, user TEXT NOT NULL, server TEXT NOT NULL,
  agent INTEGER, device INTEGER, type INTEGER, raw_string TEXT);
CREATE TABLE chat (_id INTEGER PRIMARY KEY AUTOINCREMENT, jid_row_id INTEGER UNIQUE, hidden INTEGER,
  subject TEXT, created_timestamp INTEGER, display_message_row_id INTEGER, last_message_row_id INTEGER,
  archived INTEGER, sort_timestamp INTEGER);
CREATE TABLE message (_id INTEGER PRIMARY KEY AUTOINCREMENT, chat_row_id INTEGER NOT NULL, from_me INTEGER NOT NULL,
  key_id TEXT NOT NULL, sender_jid_row_id INTEGER, status INTEGER, broadcast INTEGER, recipient_count INTEGER,
  origination_flags INTEGER, timestamp INTEGER, received_timestamp INTEGER, receipt_server_timestamp INTEGER,
  message_type INTEGER, text_data TEXT, starred INTEGER, lookup_tables INTEGER, sort_id INTEGER NOT NULL DEFAULT 0);
CREATE TABLE message_media (message_row_id INTEGER PRIMARY KEY, chat_row_id INTEGER, file_path TEXT,
  file_size INTEGER, mime_type TEXT, media_duration INTEGER, media_name TEXT, file_hash TEXT);
CREATE TABLE message_location (message_row_id INTEGER PRIMARY KEY, chat_row_id INTEGER, latitude REAL, longitude REAL,
  place_name TEXT, place_address TEXT, url TEXT, live_location_share_duration INTEGER,
  live_location_sequence_number INTEGER, live_location_final_latitude REAL, live_location_final_longitude REAL,
  live_location_final_timestamp INTEGER, map_download_status INTEGER);
CREATE TABLE call_log (_id INTEGER PRIMARY KEY AUTOINCREMENT, jid_row_id INTEGER, from_me INTEGER, call_id TEXT,
  transaction_id INTEGER, timestamp INTEGER, video_call INTEGER, duration INTEGER, call_result INTEGER,
  bytes_transferred INTEGER, group_jid_row_id INTEGER NOT NULL DEFAULT 0, is_joinable_group_call INTEGER,
  call_creator_device_jid_row_id INTEGER NOT NULL DEFAULT 0, call_random_id TEXT);
CREATE TABLE newsletter(chat_row_id INTEGER PRIMARY KEY, name TEXT NOT NULL, name_id INTEGER NOT NULL,
  description TEXT NOT NULL, description_id INTEGER NOT NULL, picture_url TEXT, picture_id INTEGER NOT NULL,
  preview_url TEXT, preview_id INTEGER NOT NULL, invite_code TEXT, handle TEXT, subscribers_count INTEGER NOT NULL,
  membership INTEGER NOT NULL, privacy INTEGER NOT NULL, verified INTEGER NOT NULL, muted INTEGER NOT NULL,
  oldest_message_retrieved INTEGER NOT NULL, suspended INTEGER NOT NULL DEFAULT 0, deleted INTEGER NOT NULL DEFAULT 0);
CREATE TABLE newsletter_message(message_row_id INTEGER PRIMARY KEY, chat_row_id INTEGER NOT NULL,
  server_message_id INTEGER NOT NULL, comments_count INTEGER NOT NULL DEFAULT 0, reaction_from_me TEXT,
  extra_newsletter_tables INTEGER NOT NULL DEFAULT 0, extra_table_last_update_ts INTEGER, reactions_from_me_ts INTEGER,
  view_count INTEGER, is_autodelete_eligible INTEGER, is_wamo_sub INTEGER, forwards_count INTEGER,
  admin_profile_id INTEGER, admin_profile_name TEXT, admin_profile_picture_id INTEGER,
  admin_profile_picture_url TEXT, is_paid_partnership INTEGER);
"""

WA_SCHEMA = """
CREATE TABLE android_metadata (locale TEXT);
CREATE TABLE wa_contacts (_id INTEGER PRIMARY KEY AUTOINCREMENT, jid TEXT NOT NULL, is_whatsapp_user BOOLEAN NOT NULL,
  status TEXT, status_timestamp INTEGER, number TEXT, raw_contact_id INTEGER, display_name TEXT, phone_type INTEGER,
  phone_label TEXT, unseen_msg_count INTEGER, photo_ts INTEGER, thumb_ts INTEGER, photo_id_timestamp INTEGER,
  given_name TEXT, family_name TEXT, wa_name TEXT, sort_name TEXT, nickname TEXT, company TEXT, title TEXT);
"""


def main() -> None:
    jids = [
        dict(_id=1, user="99912345601", server="s.whatsapp.test", type=0, raw_string="99912345601@s.whatsapp.test"),
        dict(_id=2, user="99912345602", server="s.whatsapp.test", type=0, raw_string="99912345602@s.whatsapp.test"),
        dict(_id=3, user="99912345699-1767225600", server="g.us.test", type=1, raw_string="99912345699-1767225600@g.us.test"),
        dict(_id=4, user="120363000000000001", server="newsletter", type=0, raw_string="120363000000000001@newsletter"),
        dict(_id=5, user="120363000000000002", server="newsletter", type=0, raw_string="120363000000000002@newsletter"),
    ]
    chats = [
        dict(_id=1, jid_row_id=1, hidden=0, subject=None, created_timestamp=unix_ms(4, 1, 8, 0, 0)),
        dict(_id=2, jid_row_id=3, hidden=0, subject="Lantern Club", created_timestamp=unix_ms(4, 2, 9, 0, 0)),
        dict(_id=3, jid_row_id=4, hidden=0, subject="Tidepool News", created_timestamp=unix_ms(4, 3, 9, 0, 0)),
        dict(_id=4, jid_row_id=5, hidden=0, subject="Harbor Weekly", created_timestamp=unix_ms(4, 4, 9, 0, 0)),
    ]
    messages = [
        dict(_id=1, chat_row_id=1, from_me=0, key_id="3EB0A1", sender_jid_row_id=0, status=0,
             timestamp=unix_ms(4, 1, 8, 2, 11), received_timestamp=unix_ms(4, 1, 8, 2, 12), message_type=0,
             text_data="Morning! Is the lantern ready?"),
        dict(_id=2, chat_row_id=1, from_me=1, key_id="3EB0A2", sender_jid_row_id=0, status=13,
             timestamp=unix_ms(4, 1, 8, 5, 40), received_timestamp=0, message_type=0,
             text_data="Almost, picking it up at noon."),
        dict(_id=3, chat_row_id=1, from_me=0, key_id="3EB0A3", sender_jid_row_id=0, status=0,
             timestamp=unix_ms(4, 1, 8, 7, 3), received_timestamp=unix_ms(4, 1, 8, 7, 4), message_type=1,
             text_data=None),
        dict(_id=4, chat_row_id=2, from_me=0, key_id="3EB0A4", sender_jid_row_id=2, status=0,
             timestamp=unix_ms(4, 2, 10, 15, 0), received_timestamp=unix_ms(4, 2, 10, 15, 1), message_type=5,
             text_data=None),
        dict(_id=5, chat_row_id=2, from_me=1, key_id="3EB0A5", sender_jid_row_id=0, status=13,
             timestamp=unix_ms(4, 2, 10, 20, 30), received_timestamp=0, message_type=0,
             text_data="See you at the pier."),
        dict(_id=7, chat_row_id=1, from_me=1, key_id="3EB0A7", sender_jid_row_id=0, status=13,
             timestamp=unix_ms(4, 5, 17, 0, 0), received_timestamp=0, message_type=16, text_data=None),
        dict(_id=8, chat_row_id=1, from_me=0, key_id="3EB0A8", sender_jid_row_id=0, status=0,
             timestamp=unix_ms(4, 6, 12, 30, 0), received_timestamp=unix_ms(4, 6, 12, 30, 1), message_type=5,
             text_data=None),
        dict(_id=6, chat_row_id=3, from_me=0, key_id="3EB0A6", sender_jid_row_id=0, status=0,
             timestamp=unix_ms(4, 3, 9, 30, 0), received_timestamp=unix_ms(4, 3, 9, 30, 2), message_type=0,
             text_data="Channel post (excluded)"),
        dict(_id=9, chat_row_id=3, from_me=0, key_id="3EB0A9", sender_jid_row_id=0, status=0,
             timestamp=unix_ms(4, 3, 11, 0, 0), received_timestamp=unix_ms(4, 3, 11, 0, 3), message_type=1,
             text_data="Low tide at noon - photo from the reef"),
        dict(_id=10, chat_row_id=3, from_me=1, key_id="3EB0AA", sender_jid_row_id=0, status=6,
             timestamp=unix_ms(4, 3, 9, 0, 1), received_timestamp=0, message_type=7, text_data=None),
        dict(_id=11, chat_row_id=4, from_me=0, key_id="3EB0AB", sender_jid_row_id=0, status=0,
             timestamp=unix_ms(4, 4, 10, 0, 0), received_timestamp=unix_ms(4, 4, 10, 0, 5), message_type=0,
             text_data="Ferry timetable changes next week"),
    ]
    media = [
        dict(message_row_id=3, chat_row_id=1, file_path="Media/WhatsApp Images/IMG-20260401-WA0001.jpg",
             file_size=48213, mime_type="image/jpeg"),
        dict(message_row_id=9, chat_row_id=3, file_path="Media/WhatsApp Images/IMG-20260403-WA0002.jpg",
             file_size=91234, mime_type="image/jpeg"),
    ]
    newsletters = [
        dict(chat_row_id=3, name="Tidepool News", name_id=1, description="Tides and reefs", description_id=1,
             picture_id=0, preview_id=0, invite_code="TIDEPOOL01", handle=None, subscribers_count=1200,
             membership=1, privacy=0, verified=0, muted=1, oldest_message_retrieved=0),
    ]
    newsletter_messages = [
        dict(message_row_id=6, chat_row_id=3, server_message_id=101, comments_count=0, reaction_from_me=None,
             view_count=None, forwards_count=None),
        dict(message_row_id=9, chat_row_id=3, server_message_id=102, comments_count=2,
             reaction_from_me="\U0001F30A", reactions_from_me_ts=unix_ms(4, 3, 11, 5, 0), view_count=845,
             forwards_count=12),
    ]
    locations = [
        dict(message_row_id=4, chat_row_id=2, latitude=0.4512, longitude=0.7315, place_name="Old Pier",
             live_location_share_duration=900, live_location_final_latitude=0.4533,
             live_location_final_longitude=0.7298, live_location_final_timestamp=unix_ms(4, 2, 10, 30, 0)),
        dict(message_row_id=7, chat_row_id=1, latitude=0.1201, longitude=0.2202, place_name=None,
             live_location_share_duration=3600, live_location_final_latitude=0.1388,
             live_location_final_longitude=0.2419, live_location_final_timestamp=unix_ms(4, 5, 17, 45, 0)),
        dict(message_row_id=8, chat_row_id=1, latitude=0.6603, longitude=0.3304, place_name="Lantern Shop",
             live_location_share_duration=0, live_location_final_latitude=None,
             live_location_final_longitude=None, live_location_final_timestamp=0),
    ]
    calls = [
        dict(jid_row_id=1, from_me=0, call_id="CALL01", timestamp=unix_ms(4, 1, 19, 0, 0), video_call=0,
             duration=245, call_result=5, group_jid_row_id=0),
        dict(jid_row_id=2, from_me=1, call_id="CALL02", timestamp=unix_ms(4, 2, 20, 10, 0), video_call=1,
             duration=62, call_result=5, group_jid_row_id=0),
        dict(jid_row_id=2, from_me=0, call_id="CALL03", timestamp=unix_ms(4, 4, 7, 45, 0), video_call=0,
             duration=0, call_result=2, group_jid_row_id=3),
    ]
    contacts = [
        dict(jid="99912345601@s.whatsapp.test", is_whatsapp_user=1, status="\U0001F30A Out sailing",
             status_timestamp=unix_ms(3, 30, 10, 0, 0), number="+99912345601", display_name="Quilla Marrowind",
             given_name="Quilla", family_name="Marrowind", wa_name="Quilla M"),
        dict(jid="99912345602@s.whatsapp.test", is_whatsapp_user=1, status=None, status_timestamp=0,
             number="+99912345602", display_name=None, given_name=None, family_name=None, wa_name="Borvin"),
        dict(jid="99912345699-1767225600@g.us.test", is_whatsapp_user=1, status=None, status_timestamp=None,
             number=None, display_name="\U0001F3EE Lantern Club", given_name=None, family_name=None, wa_name=None),
        dict(jid="status@broadcast", is_whatsapp_user=1, status=None, status_timestamp=None, number=None),
        dict(jid="120363000000000001@newsletter", is_whatsapp_user=1, status=None, status_timestamp=None, number=None),
    ]
    report([
        sqlite_fixture(PKG, f"{BASE}/msgstore.db", MSGSTORE_SCHEMA, {
            "jid": jids, "chat": chats, "message": messages, "message_media": media,
            "message_location": locations, "call_log": calls,
            "newsletter": newsletters, "newsletter_message": newsletter_messages,
        }),
        sqlite_fixture(PKG, f"{BASE}/wa.db", WA_SCHEMA, {"wa_contacts": contacts}),
    ])


if __name__ == "__main__":
    main()
