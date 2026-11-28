"""Facebook Messenger (iOS) fixture: lightspeed-userDatabases/<account id>.db (msys mailbox subset),
tables/columns as read by iLEAPP scripts/artifacts/facebookMessenger.py (MIT). In the app thread_messages
is a view; here it is a view over a plain table so both readings work."""

from seedlib import NAMES, UUID1, sqlite_db, t, unix_ms

PACKAGES = ["com.facebook.Messenger"]

DDL = """
CREATE TABLE _user_info (facebook_user_id INTEGER PRIMARY KEY);
CREATE TABLE contacts (id INTEGER PRIMARY KEY, name TEXT, normalized_name_for_search TEXT, profile_picture_url TEXT,
  is_messenger_user INTEGER);
CREATE TABLE messages (message_id TEXT PRIMARY KEY, thread_key INTEGER, timestamp_ms INTEGER, sender_id INTEGER, text TEXT,
  has_attachment INTEGER);
CREATE VIEW thread_messages AS SELECT message_id, thread_key, timestamp_ms, sender_id, text, has_attachment FROM messages;
CREATE TABLE attachments (attachment_fbid TEXT PRIMARY KEY, message_id TEXT, filename TEXT, filesize INTEGER);
CREATE TABLE attachment_items (message_id TEXT, title_text TEXT, subtitle_text TEXT);
"""


def generate() -> None:
    me = 100000000000001
    contacts = [{"id": me + i, "name": NAMES[i], "normalized_name_for_search": NAMES[i].lower(),
                 "profile_picture_url": f"https://scontent.example.net/p/{i}.jpg", "is_messenger_user": 1} for i in range(3)]
    msgs = [("mid.$00000000000000001", 200000000000001, t(8, 12, 0, month=4), me + 1, "Lunch at the market?", 0),
            ("mid.$00000000000000002", 200000000000001, t(8, 12, 3, month=4), me, "Sure, noon.", 0),
            ("mid.$00000000000000003", 200000000000002, t(9, 17, 45, month=4), me + 2, None, 1)]
    rows = [{"message_id": m, "thread_key": th, "timestamp_ms": unix_ms(w), "sender_id": s, "text": x, "has_attachment": a}
            for m, th, w, s, x, a in msgs]
    sqlite_db("com.facebook.Messenger", f"private/var/mobile/Containers/Shared/AppGroup/{UUID1}/lightspeed-userDatabases/{me}.db", DDL, {
        "_user_info": [{"facebook_user_id": me}], "contacts": contacts, "messages": rows,
        "attachments": [{"attachment_fbid": "300000000000001", "message_id": "mid.$00000000000000003", "filename": "image-300000000000001.jpg", "filesize": 20480}],
        "attachment_items": [{"message_id": "mid.$00000000000000003", "title_text": None, "subtitle_text": None}],
    })
