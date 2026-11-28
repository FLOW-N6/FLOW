#!/usr/bin/env python3
"""Synthetic fixtures for older Android app schemas (variants `legacy`): Google Messages without
`parts.file_size_bytes`, Google Photos without `purge_timestamp`/`inferred_*`, Keep without FTS table,
Snapchat arroyo without sender/streak columns, Chrome autofill with `autofill_profiles` (before
`addresses`). Columns as seen in real older databases. Usage:
make_android_legacy_fixtures.py <catalog-dir> [generator ...]. All values made up (user quorvin, +999…).
"""
import json, sqlite3, sys
from datetime import datetime, timezone
from pathlib import Path

T = int(datetime(2026, 10, 21, 8, 0, tzinfo=timezone.utc).timestamp())


def iso(s):
    return datetime.fromtimestamp(s, timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def fresh(p):
    p.parent.mkdir(parents=True, exist_ok=True)
    if p.exists():
        p.unlink()
    return sqlite3.connect(p)


TRUTH = {}


def truth(pkg, artifact, match, expect):
    TRUTH.setdefault(pkg, []).append({"artifact": artifact, "match": match, "expect": expect, "origin": "synthesized"})


def messaging(cat):
    db = fresh(cat / "fixtures/com.google.android.apps.messaging/legacy/data/data/com.google.android.apps.messaging/databases/bugle_db")
    db.executescript("""
    CREATE TABLE conversations (_id INTEGER PRIMARY KEY, name TEXT);
    CREATE TABLE participants (_id INTEGER PRIMARY KEY, sub_id INT, display_destination TEXT);
    CREATE TABLE messages (_id INTEGER PRIMARY KEY, conversation_id INT, sender_id INT, received_timestamp INT);
    CREATE TABLE parts (_id INTEGER PRIMARY KEY, message_id INT, text TEXT, uri TEXT, content_type TEXT, timestamp INT, conversation_id INT NOT NULL);
    INSERT INTO conversations VALUES (1, 'Kite Club');
    INSERT INTO participants VALUES (1, 1, '+999 555 0100'), (2, -2, '+999 555 0142');
    INSERT INTO messages VALUES (1, 1, 2, 0), (2, 1, 1, 0);
    """)
    db.executemany("INSERT INTO parts VALUES (?,?,?,?,?,?,?)", [
        (901, 1, "see you at the field", None, "text/plain", (T + 60) * 1000, 1),
        (902, 2, None, "content://mms/part/7", "image/jpeg", (T + 120) * 1000, 1)])
    db.commit(); db.close()
    a = "android/com.google.android.apps.messaging/messages"
    truth("com.google.android.apps.messaging", a, {"id": 901}, {"body": "see you at the field", "sender": "+999 555 0142", "direction": "Incoming", "timestamp": iso(T + 60), "attachment_size": None, "conversation_name": "Kite Club"})
    truth("com.google.android.apps.messaging", a, {"id": 902}, {"direction": "Outgoing", "content_type": "image/jpeg", "attachment": None})


def photos(cat):
    db = fresh(cat / "fixtures/com.google.android.apps.photos/legacy/data/data/com.google.android.apps.photos/databases/gphotos0.db")
    db.executescript("""
    CREATE TABLE local_media (_id INTEGER PRIMARY KEY, utc_timestamp INTEGER NOT NULL, filename TEXT, filepath TEXT, capture_timestamp INTEGER NOT NULL,
      timezone_offset INTEGER NOT NULL, width INTEGER, height INTEGER, size_bytes INTEGER, duration INTEGER, latitude REAL, longitude REAL,
      folder_name TEXT, media_store_id INTEGER, trash_timestamp INTEGER);
    CREATE TABLE remote_media (_id INTEGER PRIMARY KEY, utc_timestamp INTEGER NOT NULL, filename TEXT, remote_url STRING NOT NULL,
      capture_timestamp INTEGER NOT NULL, timezone_offset INTEGER NOT NULL, duration INTEGER, latitude REAL, longitude REAL, upload_status INTEGER NOT NULL);
    """)
    db.execute("INSERT INTO local_media VALUES (901,?,?,?,?,?,?,?,?,NULL,?,?,?,?,NULL)",
               ((T + 300) * 1000, "IMG_0001.jpg", "/storage/emulated/0/DCIM/Camera/IMG_0001.jpg", (T + 300) * 1000, 3600000, 4000, 3000, 2048000, 0.5, 0.5, "Camera", 41))
    db.execute("INSERT INTO remote_media VALUES (901,?,?,?,?,?,NULL,?,?,?)",
               ((T + 300) * 1000, "IMG_0001.jpg", "https://photos.example.org/kite1", (T + 300) * 1000, 3600000, 0.5, 0.5, 1))
    db.commit(); db.close()
    truth("com.google.android.apps.photos", "android/com.google.android.apps.photos/local_media", {"id": 901}, {"filename": "IMG_0001.jpg", "size_bytes": 2048000, "folder_name": "Camera"})
    truth("com.google.android.apps.photos", "android/com.google.android.apps.photos/remote_media", {"id": 901}, {"filename": "IMG_0001.jpg", "remote_url": "https://photos.example.org/kite1"})


def photos_no_trash(cat):
    db = fresh(cat / "fixtures/com.google.android.apps.photos/legacy2/data/data/com.google.android.apps.photos/databases/gphotos0.db")
    db.executescript("""
    CREATE TABLE local_media (_id INTEGER PRIMARY KEY, utc_timestamp INTEGER NOT NULL, filename TEXT, filepath TEXT, capture_timestamp INTEGER NOT NULL,
      timezone_offset INTEGER NOT NULL, width INTEGER, height INTEGER, size_bytes INTEGER, duration INTEGER, latitude REAL, longitude REAL,
      folder_name TEXT, media_store_id INTEGER);
    """)
    db.execute("INSERT INTO local_media VALUES (902,?,?,?,?,0,640,480,51200,NULL,NULL,NULL,'Download',42)",
               ((T + 400) * 1000, "kite.png", "/storage/emulated/0/Download/kite.png", (T + 400) * 1000))
    db.commit(); db.close()
    TRUTH.setdefault("com.google.android.apps.photos#legacy2", []).append({"artifact": "android/com.google.android.apps.photos/local_media", "match": {"id": 902}, "expect": {"filename": "kite.png", "trashed": None, "purge": None}, "origin": "synthesized"})


def whatsapp_legacy(cat):
    db = fresh(cat / "fixtures/com.whatsapp/legacy2015/data/data/com.whatsapp/databases/msgstore.db")
    db.executescript("""
    CREATE TABLE messages (_id INTEGER PRIMARY KEY AUTOINCREMENT, key_remote_jid TEXT NOT NULL, key_from_me INTEGER, key_id TEXT NOT NULL,
      status INTEGER, data TEXT, timestamp INTEGER, media_url TEXT, media_mime_type TEXT, media_wa_type TEXT, media_size INTEGER,
      media_name TEXT, latitude REAL, longitude REAL, remote_resource TEXT, received_timestamp INTEGER);
    CREATE TABLE chat_list (_id INTEGER PRIMARY KEY AUTOINCREMENT, key_remote_jid TEXT UNIQUE, subject TEXT, sort_timestamp INTEGER);
    INSERT INTO chat_list VALUES (1, '99912345601@s.whatsapp.test', NULL, 0), (2, '99912345699-1767225600@g.us.test', 'Kite Club', 0);
    """)
    rows = [
        (1, "-1", 0, "-1", 0, None, 0, None, None, None, None, None, None, None, None, None),
        (902, "99912345601@s.whatsapp.test", 0, "K1", 0, "wind looks good", (T + 10) * 1000, None, None, "0", 0, None, 0, 0, None, (T + 11) * 1000),
        (903, "99912345601@s.whatsapp.test", 1, "K2", 13, None, (T + 20) * 1000, None, "image/jpeg", "1", 81920, "IMG-20261021-WA0001.jpg", 0, 0, None, 0),
        (904, "99912345699-1767225600@g.us.test", 0, "K3", 0, "meet at noon", (T + 30) * 1000, None, None, "0", 0, None, 0, 0, "99912345602@s.whatsapp.test", (T + 31) * 1000),
        (905, "99912345601@s.whatsapp.test", 1, "K4", 13, None, (T + 40) * 1000, None, None, "5", 0, None, 0.25, 0.75, None, 0),
    ]
    db.executemany("INSERT INTO messages VALUES (" + ",".join("?" * 16) + ")", rows)
    db.commit(); db.close()
    a = "android/com.whatsapp/messages"
    TRUTH.setdefault("com.whatsapp#legacy2015", []).extend([
        {"artifact": a, "match": {"id": 902}, "expect": {"direction": "Incoming", "body": "wind looks good", "sender": "99912345601@s.whatsapp.test", "message_type": "Text", "timestamp": iso(T + 10), "received": iso(T + 11)}, "origin": "synthesized"},
        {"artifact": a, "match": {"id": 903}, "expect": {"direction": "Outgoing", "sender": "Self", "message_type": "Picture", "media_size": 81920}, "origin": "synthesized"},
        {"artifact": a, "match": {"id": 904}, "expect": {"thread": "Kite Club", "sender": "99912345602@s.whatsapp.test", "body": "meet at noon"}, "origin": "synthesized"},
        {"artifact": a, "match": {"id": 905}, "expect": {"message_type": "Static Location"}, "origin": "synthesized"},
        {"artifact": "android/com.whatsapp/locations", "match": {"id": 905}, "expect": {"latitude": 0.25, "longitude": 0.75, "direction": "Outgoing", "timestamp": iso(T + 40)}, "origin": "synthesized"},
    ])


def whatsapp_half_migrated(cat):
    """msgstore.db midway through the migration to the `message` table: the new tables exist, but
    `message` holds only the placeholder row (chat_row_id -1); the chats are still in `messages`."""
    db = fresh(cat / "fixtures/com.whatsapp/halfmigrated/data/data/com.whatsapp/databases/msgstore.db")
    db.executescript("""
    CREATE TABLE messages (_id INTEGER PRIMARY KEY AUTOINCREMENT, key_remote_jid TEXT NOT NULL, key_from_me INTEGER, key_id TEXT NOT NULL,
      status INTEGER, data TEXT, timestamp INTEGER, media_url TEXT, media_mime_type TEXT, media_wa_type TEXT, media_size INTEGER,
      media_name TEXT, latitude REAL, longitude REAL, remote_resource TEXT, received_timestamp INTEGER);
    CREATE TABLE chat_list (_id INTEGER PRIMARY KEY AUTOINCREMENT, key_remote_jid TEXT UNIQUE, subject TEXT, sort_timestamp INTEGER);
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
    INSERT INTO chat_list VALUES (1, '99912345603@s.whatsapp.test', NULL, 0), (2, '99912345698-1767225600@g.us.test', 'Harbour Crew', 0);
    INSERT INTO jid VALUES (1, '99912345603', 's.whatsapp.test', 0, 0, 0, '99912345603@s.whatsapp.test'),
      (2, '99912345698-1767225600', 'g.us.test', 0, 0, 1, '99912345698-1767225600@g.us.test');
    INSERT INTO chat VALUES (1, 1, 0, NULL, 0, NULL, NULL, 0, 0), (2, 2, 0, 'Harbour Crew', 0, NULL, NULL, 0, 0);
    INSERT INTO message VALUES (1, -1, 0, '-1', NULL, -1, 0, 0, 0, 0, 0, 0, 0, NULL, 0, 0, 1);
    """)
    rows = [
        (1, "-1", 0, "-1", 0, None, 0, None, None, None, None, None, None, None, None, None),
        (912, "99912345603@s.whatsapp.test", 0, "H1", 0, "tide turns at six", (T + 50) * 1000, None, None, "0", 0, None, 0, 0, None, (T + 51) * 1000),
        (913, "99912345603@s.whatsapp.test", 1, "H2", 13, "see you there", (T + 60) * 1000, None, None, "0", 0, None, 0, 0, None, 0),
        (914, "99912345698-1767225600@g.us.test", 0, "H3", 0, "boat is ready", (T + 70) * 1000, None, None, "0", 0, None, 0, 0, "99912345604@s.whatsapp.test", (T + 71) * 1000),
        (915, "99912345603@s.whatsapp.test", 1, "H4", 13, None, (T + 80) * 1000, None, None, "5", 0, None, 0.5, 0.25, None, 0),
    ]
    db.executemany("INSERT INTO messages VALUES (" + ",".join("?" * 16) + ")", rows)
    db.commit(); db.close()
    a = "android/com.whatsapp/messages"
    TRUTH.setdefault("com.whatsapp#halfmigrated", []).extend([
        {"artifact": a, "match": {"id": 912}, "expect": {"direction": "Incoming", "body": "tide turns at six", "sender": "99912345603@s.whatsapp.test", "message_type": "Text", "timestamp": iso(T + 50), "received": iso(T + 51)}, "origin": "synthesized"},
        {"artifact": a, "match": {"id": 913}, "expect": {"direction": "Outgoing", "sender": "Self", "body": "see you there", "timestamp": iso(T + 60)}, "origin": "synthesized"},
        {"artifact": a, "match": {"id": 914}, "expect": {"thread": "Harbour Crew", "sender": "99912345604@s.whatsapp.test", "body": "boat is ready"}, "origin": "synthesized"},
        {"artifact": "android/com.whatsapp/locations", "match": {"id": 915}, "expect": {"direction": "Outgoing", "chat_jid": "99912345603@s.whatsapp.test", "latitude": 0.5, "longitude": 0.25, "timestamp": iso(T + 80)}, "origin": "synthesized"},
    ])


def keep(cat):
    db = fresh(cat / "fixtures/com.google.android.keep/legacy/data/data/com.google.android.keep/databases/keep.db")
    db.executescript("""
    CREATE TABLE tree_entity (_id INTEGER PRIMARY KEY, account_id INTEGER NOT NULL, uuid TEXT NOT NULL, type INTEGER NOT NULL, title TEXT,
      is_trashed INTEGER NOT NULL, last_modifier_email TEXT, time_created INTEGER, time_last_updated INTEGER, user_edited_timestamp INTEGER);
    CREATE TABLE list_item (_id INTEGER PRIMARY KEY, account_id INTEGER NOT NULL, uuid TEXT NOT NULL, text TEXT, list_parent_id INTEGER NOT NULL,
      order_in_parent INTEGER NOT NULL, is_checked INTEGER NOT NULL, time_created INTEGER, time_last_updated INTEGER, is_deleted INTEGER NOT NULL);
    """)
    db.execute("INSERT INTO tree_entity VALUES (901,1,'u1',0,'Kite shopping',0,'quorvin@example.org',?,?,?)", ((T) * 1000, (T + 900) * 1000, (T + 900) * 1000))
    db.executemany("INSERT INTO list_item VALUES (?,1,?,?,901,?,0,?,?,0)", [
        (9001, "i1", "line spool", 2, T * 1000, T * 1000), (9002, "i2", "spare spar", 1, T * 1000, T * 1000)])
    db.commit(); db.close()
    truth("com.google.android.keep", "android/com.google.android.keep/notes", {"id": 901}, {"title": "Kite shopping", "text": "line spool\nspare spar", "created": iso(T)})


def snapchat(cat):
    db = fresh(cat / "fixtures/com.snapchat.android/legacy/data/data/com.snapchat.android/databases/arroyo.db")
    db.executescript("""
    CREATE TABLE conversation (client_conversation_id TEXT NOT NULL PRIMARY KEY, conversation_metadata BLOB NOT NULL, send_state_type TEXT NOT NULL,
      creation_timestamp INTEGER, conversation_version INTEGER NOT NULL, sync_watermark INTEGER NOT NULL, tombstoned_at_timestamp timestamp);
    CREATE TABLE feed_entry (client_conversation_id TEXT NOT NULL PRIMARY KEY, last_updated_timestamp INTEGER NOT NULL, display_timestamp INTEGER NOT NULL,
      conversation_title TEXT, conversation_type INTEGER NOT NULL, feedItemCreator TEXT, last_chat_sender TEXT, tombstoned INTEGER NOT NULL);
    CREATE TABLE conversation_message (client_conversation_id TEXT NOT NULL, client_message_id INTEGER NOT NULL, server_message_id INTEGER,
      message_content BLOB NOT NULL, message_state_type TEXT NOT NULL, creation_timestamp INTEGER NOT NULL, read_timestamp INTEGER NOT NULL,
      PRIMARY KEY (client_conversation_id, client_message_id));
    """)
    cid = "00000000-0000-4000-8000-00000000c0a1"
    db.execute("INSERT INTO conversation VALUES (?, x'00', 'SENT', ?, 1, 0, 0)", (cid, T * 1000))
    db.execute("INSERT INTO feed_entry VALUES (?, ?, ?, 'kitefriends', 1, 'quorvin', 'quorvin', 0)", (cid, (T + 600) * 1000, (T + 600) * 1000))
    db.execute("INSERT INTO conversation_message VALUES (?, 1, 501, x'0a0568656c6c6f', 'COMMITTED', ?, 0)", (cid, (T + 500) * 1000))
    db.commit(); db.close()
    truth("com.snapchat.android", "android/com.snapchat.android/arroyo_conversations", {"id": cid}, {"title": "kitefriends", "message_count": 1, "streak_count": None, "streak_expiry": None, "last_updated": iso(T + 600)})
    truth("com.snapchat.android", "android/com.snapchat.android/arroyo_messages", {"id": cid + ":1"}, {"timestamp": iso(T + 500), "sender_id": None, "read_time": None, "server_message_id": 501, "state": "COMMITTED"})


def chrome(cat):
    db = fresh(cat / "fixtures/com.android.chrome/legacy/data/data/com.android.chrome/app_chrome/Default/Web Data")
    db.executescript("""
    CREATE TABLE autofill_profiles (guid VARCHAR PRIMARY KEY, company_name VARCHAR, street_address VARCHAR, dependent_locality VARCHAR, city VARCHAR,
      state VARCHAR, zipcode VARCHAR, sorting_code VARCHAR, country_code VARCHAR, date_modified INTEGER NOT NULL DEFAULT 0, origin VARCHAR DEFAULT '',
      language_code VARCHAR, use_count INTEGER NOT NULL DEFAULT 0, use_date INTEGER NOT NULL DEFAULT 0);
    CREATE TABLE autofill_profile_names (guid VARCHAR, first_name VARCHAR, middle_name VARCHAR, last_name VARCHAR, full_name VARCHAR);
    CREATE TABLE autofill_profile_emails (guid VARCHAR, email VARCHAR);
    CREATE TABLE autofill_profile_phones (guid VARCHAR, number VARCHAR);
    """)
    g = "00000000-0000-4000-8000-0000000a0f01"
    db.execute("INSERT INTO autofill_profiles VALUES (?, 'Kite Works', '1 Example Road', '', 'Exampletown', 'EX', '99999', '', 'XX', ?, '', 'en', 3, ?)", (g, T, T + 60))
    db.execute("INSERT INTO autofill_profile_names VALUES (?, 'Quorvin', '', 'Example', 'Quorvin Example')", (g,))
    db.execute("INSERT INTO autofill_profile_emails VALUES (?, 'quorvin@example.org')", (g,))
    db.execute("INSERT INTO autofill_profile_phones VALUES (?, '+999 555 0100')", (g,))
    db.commit(); db.close()
    truth("com.android.chrome", "android/com.android.chrome/autofill_profiles", {"guid": g},
          {"first_name": "Quorvin", "last_name": "Example", "email": "quorvin@example.org", "phone": "+999 555 0100", "company": "Kite Works", "street": "1 Example Road", "city": "Exampletown", "zip": "99999", "use_count": 3})


# Derived from the seed fixture: copy, then drop a column or rename a table (schema
# as in older real databases). Ground truth: the type expectations of the seed fixture.
DERIVED = [
    ("com.whatsapp", "data/data/com.whatsapp/databases/msgstore.db",
     ["ALTER TABLE call_log DROP COLUMN group_jid_row_id"], ["android/com.whatsapp/calls"]),
    ("kik.android", "data/data/kik.android/databases/7f3a9c21kikDatabase.db",
     ["ALTER TABLE KIKcontactsTable DROP COLUMN user_type"], ["android/kik.android/users"]),
    ("com.google.android.inputmethod.latin", "data/data/com.google.android.inputmethod.latin/databases/gboard_clipboard.db",
     ["ALTER TABLE clips DROP COLUMN entity_type"], ["android/com.google.android.inputmethod.latin/clipboard"]),
    ("org.telegram.messenger", "data/data/org.telegram.messenger/files/cache4.db",
     ["ALTER TABLE messages_v2 RENAME TO messages"], ["android/org.telegram.messenger/messages", "android/org.telegram.messenger/chats"]),
    ("com.facebook.orca", "data/data/com.facebook.orca/databases/msys_database_100000000000001",
     ["ALTER TABLE contacts DROP COLUMN username", "ALTER TABLE contacts DROP COLUMN friendship_status",
      "ALTER TABLE contacts DROP COLUMN birthday_timestamp"], ["android/com.facebook.orca/contacts"]),
    ("com.android.providers.telephony#legacy", "data/user_de/0/com.android.providers.telephony/databases/mmssms.db",
     ["ALTER TABLE sms DROP COLUMN service_center", "ALTER TABLE sms DROP COLUMN error_code"], ["android/com.android.providers.telephony/sms"]),
    ("com.android.chrome#legacy", "data/data/com.android.chrome/app_chrome/Default/History",
     ["ALTER TABLE urls DROP COLUMN typed_count", "ALTER TABLE urls DROP COLUMN hidden"], ["android/com.android.chrome/history"]),
    ("com.android.chrome#v2018", "data/data/com.android.chrome/app_chrome/Default/Top Sites",
     ["ALTER TABLE top_sites RENAME TO thumbnails"], ["android/com.android.chrome/top_sites"]),
    ("com.android.chrome#legacy", "data/data/com.android.chrome/app_chrome/Default/Top Sites",
     ["ALTER TABLE top_sites DROP COLUMN redirects"], ["android/com.android.chrome/top_sites"]),
    ("com.android.chrome#v2024", "data/data/com.android.chrome/app_chrome/Default/Web Data",
     ["ALTER TABLE addresses RENAME TO local_addresses", "ALTER TABLE address_type_tokens RENAME TO local_addresses_type_tokens"],
     ["android/com.android.chrome/autofill_profiles"]),
]


def derived(cat):
    import shutil
    for key, rel, sqls, arts in DERIVED:
        pkg, _, var = key.partition("#")
        var = var or "legacy"
        src = cat / "fixtures" / pkg / "seed" / rel
        dst = cat / "fixtures" / pkg / var / rel
        dst.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(src, dst)
        db = sqlite3.connect(dst)
        # Drop indexes on removed columns first.
        for sql in sqls:
            if " DROP COLUMN " in sql:
                t, c = sql.split("ALTER TABLE ")[1].split(" DROP COLUMN ")
                for (name, isql) in db.execute("SELECT name, sql FROM sqlite_master WHERE type='index' AND tbl_name=? AND sql IS NOT NULL", (t,)).fetchall():
                    if c in isql:
                        db.execute(f'DROP INDEX "{name}"')
            db.execute(sql)
        db.commit(); db.execute("VACUUM"); db.close()
        seed = (cat / "truth" / pkg / "seed/truth.jsonl").read_text().splitlines()
        for line in seed:
            r = json.loads(line)
            dropped = {q.split(" DROP COLUMN ")[1] for q in sqls if " DROP COLUMN " in q}
            r["expect_types"] = {k: v for k, v in r.get("expect_types", {}).items() if k not in dropped}
            if r["artifact"] in arts and r.get("expect_types"):
                TRUTH.setdefault(pkg if var == "legacy" else f"{pkg}#{var}", []).append(r)


def main():
    cat = Path(sys.argv[1])
    makers = (messaging, photos, photos_no_trash, whatsapp_legacy, whatsapp_half_migrated, keep, snapchat, chrome, derived)
    only = set(sys.argv[2:])  # optional: names of single generators, e.g. whatsapp_half_migrated
    for f in makers:
        if not only or f.__name__ in only:
            f(cat)
    for pkg, rows in TRUTH.items():
        pkg, _, var = pkg.partition("#")
        p = cat / "truth" / pkg / (var or "legacy") / "truth.jsonl"
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text("".join(json.dumps(r) + "\n" for r in rows))


main()
