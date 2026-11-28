"""Seed fixture for org.telegram.messenger: files/cache4.db.

Tables/columns as read by ALEAPP scripts/artifacts/telegramAndroid.py (messages_v2, users, chats,
dialogs, user_contacts_v7, user_phones_v7). The TL-serialized `data` blobs are opaque synthetic
bytes (not a valid TL record). All values synthetic.
"""

from _common import report, sqlite_fixture, unix_s

PKG = "org.telegram.messenger"
PATH = "data/data/org.telegram.messenger/files/cache4.db"

SCHEMA = """
CREATE TABLE users (uid INTEGER PRIMARY KEY, name TEXT, status INTEGER, data BLOB);
CREATE TABLE chats (uid INTEGER PRIMARY KEY, name TEXT, data BLOB);
CREATE TABLE messages_v2 (mid INTEGER, uid INTEGER, read_state INTEGER, send_state INTEGER, date INTEGER, data BLOB,
  out INTEGER, ttl INTEGER, media INTEGER, replydata BLOB, imp INTEGER, mention INTEGER, forwards INTEGER,
  replies_data BLOB, thread_reply_id INTEGER, is_channel INTEGER, reply_to_message_id INTEGER, custom_params BLOB,
  group_id INTEGER, reply_to_story_id INTEGER, PRIMARY KEY(mid, uid));
CREATE TABLE dialogs (did INTEGER PRIMARY KEY, date INTEGER, unread_count INTEGER, last_mid INTEGER, inbox_max INTEGER,
  outbox_max INTEGER, last_mid_i INTEGER, unread_count_i INTEGER, pts INTEGER, date_i INTEGER, pinned INTEGER,
  flags INTEGER, folder_id INTEGER, data BLOB, unread_reactions INTEGER, last_mid_group INTEGER, ttl_period INTEGER);
CREATE TABLE user_contacts_v7 (key TEXT PRIMARY KEY, uid INTEGER, fname TEXT, sname TEXT, imported INTEGER);
CREATE TABLE user_phones_v7 (key TEXT, phone TEXT, sphone TEXT, deleted INTEGER, PRIMARY KEY (key, phone));
"""


def blob(n: int) -> bytes:
    return bytes([0x2E, 0x1C, 0x9B, 0x52]) + bytes((i * 37 + n) % 251 for i in range(24))


def main() -> None:
    users = [
        dict(uid=500001, name="Quilla Marrowind;;;quillam", status=unix_s(6, 1, 9), data=blob(1)),
        dict(uid=500002, name="Borvin Taleck;;;", status=unix_s(6, 2, 9), data=blob(2)),
    ]
    chats = [dict(uid=700001, name="Harbour Friends", data=blob(3))]
    msgs = [
        dict(mid=101, uid=500001, read_state=3, send_state=0, date=unix_s(6, 1, 10, 0, 0), data=blob(10), out=0),
        dict(mid=102, uid=500001, read_state=3, send_state=0, date=unix_s(6, 1, 10, 2, 30), data=blob(11), out=1),
        dict(mid=103, uid=500002, read_state=2, send_state=0, date=unix_s(6, 2, 16, 45, 0), data=blob(12), out=0),
        dict(mid=104, uid=-700001, read_state=3, send_state=0, date=unix_s(6, 3, 8, 15, 0), data=blob(13), out=1),
    ]
    dialogs = [
        dict(did=500001, date=unix_s(6, 1, 10, 2, 30), unread_count=0, last_mid=102, pinned=1, folder_id=0),
        dict(did=500002, date=unix_s(6, 2, 16, 45, 0), unread_count=1, last_mid=103, pinned=0, folder_id=1),
        dict(did=-700001, date=unix_s(6, 3, 8, 15, 0), unread_count=0, last_mid=104, pinned=0, folder_id=0),
    ]
    contacts = [
        dict(key="k1", uid=500001, fname="Quilla", sname="Marrowind", imported=1),
        dict(key="k2", uid=500002, fname="Borvin", sname="Taleck", imported=1),
        dict(key="k3", uid=0, fname="Yselda", sname="Fennimore", imported=0),
    ]
    phones = [
        dict(key="k1", phone="+99912345601", sphone="12345601", deleted=0),
        dict(key="k2", phone="+99912345602", sphone="12345602", deleted=0),
        dict(key="k2", phone="+99912345612", sphone="12345612", deleted=1),
        dict(key="k3", phone="+99912345603", sphone="12345603", deleted=0),
    ]
    report([sqlite_fixture(PKG, PATH, SCHEMA, {
        "users": users, "chats": chats, "messages_v2": msgs, "dialogs": dialogs,
        "user_contacts_v7": contacts, "user_phones_v7": phones,
    })])


if __name__ == "__main__":
    main()
