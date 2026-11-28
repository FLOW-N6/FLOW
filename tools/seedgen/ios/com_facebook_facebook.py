"""Facebook app (iOS 26.5) fixture: the msys mailbox the Facebook app keeps in its app group,
cask/+<account id>/FBMessagingMailboxCaskStore/<n>/fb-msys-<account id>.db (status: tested value checks in
truth/com.facebook.Facebook/26.5).

Structure from `flowN6 inspect` of an iOS 26.5 app group container: same msys layout as Messenger
(lightspeed-userDatabases/<account id>.db): _user_info (id, facebook_user_id, db_creation_time), contacts (Meta
contact cache incl. the own account), messages + thread_messages view, attachments, attachment_items. Only the columns
the descriptions read (plus a few neighbours) are created. All values are invented.
"""

from seedlib import NAMES, PHONES, EMAILS, sqlite_db_v, t, unix_ms, write_synth_truth

PACKAGES: list[str] = []          # value checks are written by generate(); the seed fixture has no generator here
PKG = "com.facebook.Facebook"
VER = "26.5"
GROUP = "private/var/mobile/Containers/Shared/AppGroup/00000000-0000-4000-8000-0000000000a2"
ME = 100000000000021

DDL = """
CREATE TABLE _user_info (id INTEGER PRIMARY KEY, facebook_user_id INTEGER, db_creation_time INTEGER);
CREATE TABLE contacts (id INTEGER PRIMARY KEY, profile_picture_url TEXT, name TEXT, first_name TEXT, normalized_name_for_search TEXT,
  is_messenger_user INTEGER, is_memorialized INTEGER, blocked_by_viewer_status INTEGER, rank REAL, contact_type INTEGER,
  phone_number TEXT, email_address TEXT, contact_viewer_relationship INTEGER, gender INTEGER, last_name TEXT, username TEXT,
  friendship_status INTEGER, last_updated_timestamp_ms INTEGER);
CREATE TABLE messages (thread_key INTEGER, timestamp_ms INTEGER, message_id TEXT PRIMARY KEY, text TEXT, sender_id INTEGER,
  is_unsent INTEGER);
CREATE VIEW thread_messages AS SELECT thread_key, timestamp_ms, message_id, text, sender_id,
  EXISTS (SELECT 1 FROM attachments a WHERE a.message_id = messages.message_id) AS has_attachment FROM messages;
CREATE TABLE attachments (thread_key INTEGER, message_id TEXT, attachment_fbid TEXT, filename TEXT, filesize INTEGER,
  PRIMARY KEY (message_id, attachment_fbid));
CREATE TABLE attachment_items (thread_key INTEGER, message_id TEXT, attachment_index INTEGER, title_text TEXT, subtitle_text TEXT);
"""


def generate() -> None:
    friend, other = ME + 7, ME + 9
    db = f"{GROUP}/cask/+{ME}/FBMessagingMailboxCaskStore/2/fb-msys-{ME}.db"
    sqlite_db_v(PKG, VER, db, DDL, {
        "_user_info": [{"id": 1, "facebook_user_id": ME, "db_creation_time": unix_ms(t(1, 10, 0, month=9))}],
        "contacts": [
            {"id": ME, "name": NAMES[3], "first_name": NAMES[3].split()[0], "last_name": NAMES[3].split()[1],
             "normalized_name_for_search": NAMES[3].lower(), "is_messenger_user": 1, "is_memorialized": 0,
             "blocked_by_viewer_status": 0, "rank": 0.0, "contact_type": 1, "phone_number": None, "email_address": EMAILS[3],
             "contact_viewer_relationship": 1, "gender": 0, "username": "orsolya.bw", "friendship_status": 0,
             "profile_picture_url": "https://scontent.example.net/v/p/1001.jpg", "last_updated_timestamp_ms": None},
            {"id": friend, "name": NAMES[4], "first_name": NAMES[4].split()[0], "last_name": NAMES[4].split()[1],
             "normalized_name_for_search": NAMES[4].lower(), "is_messenger_user": 1, "is_memorialized": 0,
             "blocked_by_viewer_status": 0, "rank": 0.0, "contact_type": 1, "phone_number": PHONES[4], "email_address": None,
             "contact_viewer_relationship": 2, "gender": 0, "username": None, "friendship_status": 5,
             "profile_picture_url": "https://scontent.example.net/v/p/1002.jpg",
             "last_updated_timestamp_ms": unix_ms(t(3, 8, 15, month=11))},
            {"id": other, "name": NAMES[2], "first_name": NAMES[2].split()[0], "last_name": None,
             "normalized_name_for_search": NAMES[2].lower(), "is_messenger_user": 0, "is_memorialized": 0,
             "blocked_by_viewer_status": 2, "rank": 0.0, "contact_type": 1, "phone_number": None, "email_address": None,
             "contact_viewer_relationship": 2, "gender": 0, "username": None, "friendship_status": 0,
             "profile_picture_url": None, "last_updated_timestamp_ms": None},
        ],
        "messages": [
            {"thread_key": friend, "timestamp_ms": unix_ms(t(3, 9, 0, month=11)), "message_id": "mid.$fb000000000000000001",
             "text": "Ferry leaves at ten", "sender_id": friend, "is_unsent": 0},
            {"thread_key": friend, "timestamp_ms": unix_ms(t(3, 9, 2, month=11)), "message_id": "mid.$fb000000000000000002",
             "text": "Saving us two seats", "sender_id": ME, "is_unsent": 0},
            {"thread_key": friend, "timestamp_ms": unix_ms(t(3, 9, 5, month=11)), "message_id": "mid.$fb000000000000000003",
             "text": None, "sender_id": friend, "is_unsent": 0},
        ],
        "attachments": [{"thread_key": friend, "message_id": "mid.$fb000000000000000003", "attachment_fbid": "500000000000003",
                         "filename": "image-500000000000003.jpg", "filesize": 30720}],
        "attachment_items": [],
    })
    msg, con = "ios/com.facebook.Facebook/messages", "ios/com.facebook.Facebook/contacts"
    write_synth_truth(PKG, VER, [msg, con], [
        {"artifact": msg, "match": {"id": "mid.$fb000000000000000001"}, "expect": {
            "timestamp": "2026-11-03T09:00:00Z", "sender_name": NAMES[4], "sender_id": str(friend), "from_me": False,
            "body": "Ferry leaves at ten", "has_attachment": False, "thread": str(friend)}},
        {"artifact": msg, "match": {"id": "mid.$fb000000000000000002"}, "expect": {"from_me": True, "sender_name": NAMES[3]}},
        {"artifact": msg, "match": {"id": "mid.$fb000000000000000003"}, "expect": {
            "body": None, "has_attachment": True, "attachment_name": "image-500000000000003.jpg", "attachment_size": 30720}},
        {"artifact": con, "match": {"id": str(ME)}, "expect": {
            "name": NAMES[3], "username": "orsolya.bw", "email": EMAILS[3], "is_self": True, "account": str(ME)}},
        {"artifact": con, "match": {"id": str(friend)}, "expect": {
            "name": NAMES[4], "first_name": NAMES[4].split()[0], "last_name": NAMES[4].split()[1], "phone": PHONES[4],
            "is_self": False, "friendship_status": 5, "relationship": 2, "blocked_status": 0, "is_messenger_user": True,
            "updated": "2026-11-03T08:15:00Z"}},
        {"artifact": con, "match": {"id": str(other)}, "expect": {"blocked_status": 2, "is_messenger_user": False, "last_name": None}},
    ])


if __name__ == "__main__":
    generate()
