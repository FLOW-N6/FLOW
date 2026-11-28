#!/usr/bin/env python3
"""Generates synthetic Bumble data (com.bumble.app, Android): databases/ChatComDatabase in two
generations. seed = layout as observed on a real device (all columns of message,
conversation_info, message_read_info); legacy = older app with only the columns that ALEAPP bumble.py
reads (without status, reply_to_id, is_liked, work, education, match_status, last_message_status).
Usage: make_bumble_fixtures.py <catalog-dir>. All values made up (user quorvin).
"""
import json, sqlite3, sys
from datetime import datetime, timezone
from pathlib import Path

PKG = "com.bumble.app"
DB = "data/data/com.bumble.app/databases/ChatComDatabase"

SCHEMA = """
CREATE TABLE android_metadata (locale TEXT);
CREATE TABLE conversation_info (user_id TEXT PRIMARY KEY, gender INTEGER, user_name TEXT, user_image_url TEXT, user_deleted boolean, max_unanswered_messages INTEGER, sending_multimedia_enabled INTEGER, disabled_multimedia_explanation TEXT, multimedia_visibility_options TEXT, enlarged_emojis_max_count INTEGER, photo_url TEXT, age INTEGER NOT NULL, is_inapp_promo_partner boolean, game_mode INTEGER, match_status TEXT, chat_theme_settings TEXT, chat_input_settings TEXT NOT NULL, is_open_profile_enabled boolean, conversation_type TEXT NOT NULL, extra_message TEXT, user_photos TEXT NOT NULL, photo_id TEXT, work TEXT, education TEXT, photo_count INTEGER NOT NULL, common_interest_count INTEGER NOT NULL, bumped_into_count INTEGER NOT NULL, is_liked_you boolean NOT NULL, forwarding_settings TEXT, is_reply_allowed boolean NOT NULL, live_location_settings TEXT, is_disable_private_detector_enabled boolean NOT NULL, member_count INTEGER, is_url_parsing_allowed boolean NOT NULL, is_user_verified boolean NOT NULL, last_message_status TEXT, encrypted_user_id TEXT, covid_preferences TEXT, mood_status_emoji TEXT, mood_status_name TEXT, show_dating_hub_entry_point boolean NOT NULL, hive_id TEXT, hive_pending_join_request_count INTEGER);
CREATE TABLE message (_id INTEGER PRIMARY KEY, id TEXT, conversation_id TEXT NOT NULL, sender_id TEXT, sender_name TEXT, recipient_id TEXT NOT NULL, created_timestamp INT NOT NULL, modified_timestamp INT NOT NULL, status TEXT NOT NULL, is_masked INT NOT NULL, payload TEXT NOT NULL, reply_to_id TEXT, is_reply_allowed boolean NOT NULL, is_forwarded boolean NOT NULL, is_forwarding_allowed boolean NOT NULL, send_error_type string, sender_avatar_url TEXT, is_incoming boolean NOT NULL, payload_type TEXT NOT NULL, is_liked INT NOT NULL, is_like_allowed INT NOT NULL, is_likely_offensive boolean NOT NULL);
CREATE TABLE message_read_info (user_id TEXT PRIMARY KEY, outgoing_read_timestamp INTEGER NOT NULL);
"""

LEGACY_SCHEMA = """
CREATE TABLE android_metadata (locale TEXT);
CREATE TABLE conversation_info (user_id TEXT PRIMARY KEY, gender INTEGER, user_name TEXT, user_image_url TEXT, age INTEGER NOT NULL, game_mode INTEGER, encrypted_user_id TEXT);
CREATE TABLE message (_id INTEGER PRIMARY KEY, id TEXT, conversation_id TEXT NOT NULL, sender_id TEXT, recipient_id TEXT NOT NULL, created_timestamp INT NOT NULL, modified_timestamp INT NOT NULL, payload TEXT NOT NULL, is_incoming boolean NOT NULL, payload_type TEXT NOT NULL);
"""


def ms(iso):
    return int(datetime.fromisoformat(iso).replace(tzinfo=timezone.utc).timestamp() * 1000)


def fresh(p):
    p.parent.mkdir(parents=True, exist_ok=True)
    for s in ("", "-wal", "-shm", "-journal"):
        q = Path(str(p) + s)
        if q.exists():
            q.unlink()
    return sqlite3.connect(p)


def ins(db, table, **vals):
    """Insert a row; NOT NULL columns without a value get 0 or ''."""
    for _, name, typ, notnull, _, pk in db.execute(f"PRAGMA table_info({table})"):
        if name not in vals and notnull and not pk:
            vals[name] = "" if any(t in typ.upper() for t in ("TEXT", "STRING", "CHAR")) else 0
    cols = list(vals)
    db.execute(f"INSERT INTO {table} ({', '.join(cols)}) VALUES ({', '.join('?' * len(cols))})", [vals[c] for c in cols])


def write_truth(cat, pkg, sub, truth):
    out = cat / "truth" / pkg / sub / "truth.jsonl"
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text("".join(json.dumps(dict(t, origin="seed"), ensure_ascii=False) + "\n" for t in truth), encoding="utf-8")


ME = "zAhMACjEwMDAwMDAwMDEAQuorvinTestUser0001"


def seed(cat):
    peer = "1000000002"
    db = fresh(cat / "fixtures" / PKG / "seed" / DB)
    db.executescript(SCHEMA + "INSERT INTO android_metadata VALUES ('en_US');")
    ins(db, "conversation_info", user_id=peer, gender=0, user_name="Lantern Keeper", age=31, game_mode=1,
        user_image_url="https://images.example.org/p/1000000002.jpg", conversation_type="User",
        chat_input_settings="{}", user_photos="[]", encrypted_user_id="zAhMACjEwMDAwMDAwMDIAPeerTestUser0002",
        work="Harbour master", education="Lantern Bay College", match_status="MATCHED", last_message_status="READ")
    ins(db, "message_read_info", user_id=peer, outgoing_read_timestamp=ms("2026-10-18T20:06:00"))
    msgs = [
        (11, "5000000011", ME, peer, "2026-10-18T20:00:00", 0, "TEXT", {"text": "Do you fly kites too?", "type": "TEXT", "substitute_id": ""}, 0),
        (12, "5000000012", peer, ME, "2026-10-18T20:03:00", 1, "TEXT", {"text": "Every weekend at the pier 🪁", "type": "TEXT", "substitute_id": ""}, 1),
        (13, "5000000013", peer, ME, "2026-10-18T20:04:00", 1, "GIF", {"url": "https://gifs.example.org/embed/kite01", "provider_type": "GIPHY"}, 0),
    ]
    for rid, mid, snd, rcp, t, inc, ptype, payload, liked in msgs:
        ins(db, "message", _id=rid, id=mid, conversation_id=peer, sender_id=snd, recipient_id=rcp,
            created_timestamp=ms(t), modified_timestamp=ms(t) + 1000, status="ON_SERVER", payload=json.dumps(payload),
            is_incoming=inc, payload_type=ptype, is_liked=liked)
    db.commit(); db.close()
    write_truth(cat, PKG, "seed", [
        {"artifact": "android/com.bumble.app/messages", "match": {"id": 11},
         "expect": {"body": "Do you fly kites too?", "direction": "Outgoing", "thread": peer, "thread_name": "Lantern Keeper",
                    "sender": ME, "timestamp": "2026-10-18T20:00:00Z", "modified": "2026-10-18T20:00:01Z",
                    "status": "ON_SERVER", "payload_type": "TEXT"}},
        {"artifact": "android/com.bumble.app/messages", "match": {"id": 12},
         "expect": {"body": "Every weekend at the pier 🪁", "direction": "Incoming", "sender": "Lantern Keeper", "liked": True}},
        {"artifact": "android/com.bumble.app/messages", "match": {"id": 13},
         "expect": {"url": "https://gifs.example.org/embed/kite01", "payload_type": "GIF"}},
        {"artifact": "android/com.bumble.app/matches", "match": {"id": peer},
         "expect": {"name": "Lantern Keeper", "age": 31, "mode": "Bumble Friends", "work": "Harbour master",
                    "match_status": "MATCHED", "encrypted_user_id": "zAhMACjEwMDAwMDAwMDIAPeerTestUser0002"}},
    ])


def legacy(cat):
    peer = "1000000003"
    db = fresh(cat / "fixtures" / PKG / "legacy" / DB)
    db.executescript(LEGACY_SCHEMA + "INSERT INTO android_metadata VALUES ('en_US');")
    db.execute("INSERT INTO conversation_info VALUES (?,?,?,?,?,?,?)",
               (peer, 1, "Tide Watcher", "https://images.example.org/p/1000000003.jpg", 29, 0, "zAhMACjEwMDAwMDAwMDMAPeerTestUser0003"))
    db.executemany("INSERT INTO message VALUES (?,?,?,?,?,?,?,?,?,?)", [
        (21, "5000000021", peer, peer, ME, ms("2026-09-02T18:00:00"), ms("2026-09-02T18:00:00"),
         json.dumps({"text": "Hi quorvin, nice lantern photo!"}), 1, "TEXT"),
        (22, "5000000022", peer, ME, peer, ms("2026-09-02T18:05:00"), ms("2026-09-02T18:05:00"),
         json.dumps({"text": "Thanks, it is from the harbour."}), 0, "TEXT"),
    ])
    db.commit(); db.close()
    write_truth(cat, PKG, "legacy", [
        {"artifact": "android/com.bumble.app/messages", "match": {"id": 21},
         "expect": {"body": "Hi quorvin, nice lantern photo!", "direction": "Incoming", "sender": "Tide Watcher",
                    "timestamp": "2026-09-02T18:00:00Z"}},
        {"artifact": "android/com.bumble.app/messages", "match": {"id": 22},
         "expect": {"body": "Thanks, it is from the harbour.", "direction": "Outgoing", "sender": ME}},
        {"artifact": "android/com.bumble.app/matches", "match": {"id": peer},
         "expect": {"name": "Tide Watcher", "age": 29, "mode": "Bumble Date", "gender": 1}},
    ])


def main():
    cat = Path(sys.argv[1])
    seed(cat)
    legacy(cat)


if __name__ == "__main__":
    main()
