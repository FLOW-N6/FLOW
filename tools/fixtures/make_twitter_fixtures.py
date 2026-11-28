#!/usr/bin/env python3
"""Generates synthetic X/Twitter data (com.twitter.android, Android): the account database
<user id>-<n>.db in two schema generations, as observed on real devices. legacy = schema 47
(statuses.content and users.description as TEXT, search_queries without priority/score/suggestions),
current = schema 61 (content/description as serialised object, BLOB; suggestions as BLOB).
Tables and columns as observed (only the tables read). Direct messages are stored in both
as a serialised object in conversation_entries.data. Serialisation: object 4A 03, strings
6A/6B (ASCII, length 1/2 bytes) or 42/43 (UTF-8, length in UTF-16 units), 69 = empty.
Usage: make_twitter_fixtures.py <catalog-dir>. All values made up (account quorvin).
"""
import json, sqlite3, sys
from datetime import datetime, timezone
from pathlib import Path

PKG = "com.twitter.android"
DBDIR = "data/data/com.twitter.android/databases"

SCHEMA_47 = """
CREATE TABLE cursors (_id INTEGER PRIMARY KEY, kind INTEGER, type INTEGER, owner_id INTEGER, ref_id INTEGER, next TEXT);
CREATE TABLE users (_id INTEGER PRIMARY KEY, user_id INTEGER NOT NULL, username TEXT, name TEXT, description TEXT, description_entities BLOB, web_url TEXT, url_entities BLOB, bg_color INTEGER, link_color INTEGER, image_url TEXT, header_url TEXT, extended_profile_fields BLOB, location TEXT, structured_location BLOB, user_flags INTEGER, followers INTEGER, fast_followers INTEGER, friends INTEGER, statuses INTEGER, favorites INTEGER, media_count INTEGER, friendship INTEGER, friendship_time INTEGER, profile_created INTEGER, updated INTEGER, pinned_tweet_id INTEGER, advertiser_type TEXT, business_profile_state TEXT, customer_service_state TEXT NOT NULL, hash INTEGER, translator_type TEXT);
CREATE TABLE statuses (_id INTEGER PRIMARY KEY, status_id INTEGER NOT NULL, author_id INTEGER, content TEXT, r_content TEXT, source TEXT, created INTEGER, in_r_user_id INTEGER, in_r_status_id INTEGER, in_r_screen_name TEXT, favorited INTEGER, retweeted INTEGER, favorite_count INTEGER, retweet_count INTEGER, view_count INTEGER, flags INTEGER, latitude TEXT, longitude TEXT, place_data BLOB, entities BLOB, card BLOB, lang TEXT, supplemental_language TEXT, quoted_tweet_data BLOB, quoted_tweet_id INTEGER, withheld_scope INTEGER, reply_count INTEGER, conversation_id INTEGER, collection_id INTEGER, display_text_start INTEGER);
CREATE TABLE conversation_entries (_id INTEGER PRIMARY KEY, entry_id INTEGER NOT NULL, sort_entry_id INTEGER NOT NULL, conversation_id TEXT, user_id INTEGER, created INTEGER, entry_type INTEGER, data BLOB, request_id TEXT);
CREATE TABLE conversations (_id INTEGER PRIMARY KEY, conversation_id TEXT NOT NULL, title TEXT, avatar_url TEXT, type INTEGER, sort_event_id INTEGER, last_readable_event_id INTEGER, last_read_event_id INTEGER, sort_timestamp INTEGER, is_muted INTEGER, min_event_id INTEGER, is_hidden INTEGER, has_more INTEGER, read_only INTEGER, draft_message BLOB, local_conversation_id TEXT);
CREATE TABLE conversation_participants (_id INTEGER PRIMARY KEY, conversation_id TEXT NOT NULL, user_id INTEGER NOT NULL, join_time INTEGER NOT NULL, participant_type INTEGER NOT NULL, last_read_event_id INTEGER NOT NULL, join_conversation_event_id INTEGER NOT NULL);
CREATE TABLE search_queries (_id INTEGER PRIMARY KEY, type INTEGER, name TEXT NOT NULL, query TEXT NOT NULL, query_id INTEGER, time INTEGER, latitude REAL, longitude REAL, radius REAL, location TEXT, pc BLOB, cluster_titles BLOB);
"""

SCHEMA_61 = """
CREATE TABLE cursors (_id INTEGER PRIMARY KEY, kind INTEGER, type INTEGER, owner_id INTEGER, ref_id INTEGER, next TEXT);
CREATE TABLE users (_id INTEGER PRIMARY KEY, user_id INTEGER NOT NULL, username TEXT, name TEXT, image_url TEXT, user_flags INTEGER, user_label_data BLOB, is_profile_translatable INTEGER, friendship INTEGER, friendship_time INTEGER, are_dms_muted INTEGER, is_active_creator INTEGER, profile_image_colors BLOB, has_nft_avatar INTEGER, header_url TEXT, description BLOB, link_color INTEGER, web_url TEXT, url_entities BLOB, bg_color INTEGER, extended_profile_fields BLOB, location TEXT, structured_location BLOB, followers INTEGER, fast_followers INTEGER, friends INTEGER, statuses INTEGER, favorites INTEGER, media_count INTEGER, profile_created INTEGER, updated INTEGER, pinned_tweet_id INTEGER, advertiser_type TEXT, hash INTEGER, translator_type TEXT, profile_interstitial_type INTEGER, profile_banner_colors BLOB, withheld_info BLOB, tip_jar_settings BLOB, smart_blocking_expiration INTEGER, professional BLOB);
CREATE TABLE statuses (_id INTEGER PRIMARY KEY, status_id INTEGER NOT NULL, author_id INTEGER, content BLOB, created INTEGER, in_r_user_id INTEGER, in_r_status_id INTEGER, in_r_screen_name TEXT, favorited INTEGER, retweeted INTEGER, favorite_count INTEGER, retweet_count INTEGER, quote_count INTEGER NOT NULL, view_count INTEGER, flags INTEGER, latitude TEXT, longitude TEXT, place_data BLOB, card BLOB, lang TEXT, supplemental_language TEXT, quoted_tweet_id INTEGER, reply_count INTEGER, conversation_id INTEGER, r_ent_content BLOB, self_thread_id INTEGER, withheld_info BLOB, unified_card BLOB, is_reported INTEGER, composer_source TEXT, tweet_source TEXT, quoted_status_permalink BLOB, limited_actions TEXT, conversation_control BLOB, auto_translation BLOB, has_birdwatch_notes INTEGER, voice_info BLOB, birdwatch_pivot BLOB, super_follows_conversation_user_screen_name TEXT, super_follows_quoted_user_screen_name TEXT, reaction_metadata BLOB, exclusive_tweet_creator_screen_name TEXT, community_id INTEGER, community BLOB, quick_promote_eligibility BLOB, downvoted INTEGER, unmention_info BLOB, trusted_friends_creator_screen_name TEXT);
CREATE TABLE conversation_entries (_id INTEGER PRIMARY KEY, entry_id INTEGER NOT NULL, sort_entry_id INTEGER NOT NULL, conversation_id TEXT, user_id INTEGER, created INTEGER, entry_type INTEGER, data BLOB, request_id TEXT, linked_entry_id INTEGER);
CREATE TABLE conversations (_id INTEGER PRIMARY KEY, conversation_id TEXT NOT NULL, title TEXT, avatar BLOB, type INTEGER, sort_event_id INTEGER, last_readable_event_id INTEGER, last_read_event_id INTEGER, sort_timestamp INTEGER, is_conversation_muted INTEGER, min_event_id INTEGER, is_hidden INTEGER, has_more INTEGER, read_only INTEGER, trusted INTEGER, local_conversation_id TEXT, mute_expiration_time INTEGER, is_mentions_muted INTEGER, low_quality INTEGER, is_muted INTEGER, contains_nsfw_content INTEGER, score INTEGER, social_proof BLOB, label BLOB);
CREATE TABLE conversation_participants (_id INTEGER PRIMARY KEY, conversation_id TEXT NOT NULL, user_id INTEGER NOT NULL, join_time INTEGER NOT NULL, participant_type INTEGER NOT NULL, last_read_event_id INTEGER NOT NULL, join_conversation_event_id INTEGER NOT NULL, is_admin INTEGER);
CREATE TABLE search_queries (_id INTEGER PRIMARY KEY, type INTEGER, name TEXT NOT NULL, query TEXT NOT NULL, query_id INTEGER, time INTEGER, latitude REAL, longitude REAL, radius REAL, location TEXT, pc BLOB, priority INTEGER, user_search_suggestion BLOB, topic_search_suggestion BLOB, score REAL);
"""


def ms(iso):
    return int(datetime.fromisoformat(iso).replace(tzinfo=timezone.utc).timestamp() * 1000)


def sstr(t):
    """String in the app's serialisation format."""
    b = t.encode("utf-8")
    if not t:
        return b"i"
    if t.isascii():
        return (b"j" + bytes([len(b)]) if len(b) < 256 else b"k" + len(b).to_bytes(2, "big")) + b
    n = len(t.encode("utf-16-le")) // 2
    return (b"B" + bytes([n]) if n < 256 else b"C" + n.to_bytes(2, "big")) + b


def text_obj(t, entities=False):
    # statuses.content / users.description: object 4A 03, text, then entities object.
    tail = b"I\t\x08\x01\x12\x02\x08\x02M\x11XXX" if entities else b"I\x08\x01XII\x11XI\x11XXX"
    return b"J\x03" + sstr(t) + tail


def dm_obj(req, t, media=None):
    # conversation_entries.data of a message (entry_type 0): header, request_id, marker 11 4A 03, text.
    body = b"I\x1d\x0e\xd3\x00\x00\x00\x00\x90\x048" + sstr(req) + b"000\x11J\x03" + sstr(t)
    if media:
        body += b"I\x11I" + sstr(media) + b"\x13\x06\x00\x13\x08\x00X"
    return body + b"I\x08\x01XMM\x11XI\x11XX8\x19\t\t\x19X"


def fresh(p):
    p.parent.mkdir(parents=True, exist_ok=True)
    for s in ("", "-wal", "-shm", "-journal"):
        q = Path(str(p) + s)
        if q.exists():
            q.unlink()
    return sqlite3.connect(p)


def legacy(cat, truth):
    me, peer, other = 1500000000000000001, 1500000000000000002, 1500000000000000003
    db = fresh(cat / "fixtures" / PKG / "legacy" / DBDIR / f"{me}-47.db")
    db.executescript(SCHEMA_47 + "CREATE TABLE android_metadata (locale TEXT); INSERT INTO android_metadata VALUES ('en_US');")
    db.executemany("INSERT INTO cursors (_id, kind, type, owner_id, ref_id, next) VALUES (?,?,?,?,?,?)",
                   [(1, 12, 0, me, None, "-8"), (2, 20, 0, me, None, "9"), (3, 12, 0, me, None, "3")])
    users = [
        (101, me, "quorvin", "Quorvin Test", "Kites and lanterns.", "", ms("2026-01-05T10:00:00"), ms("2026-10-18T09:30:00"), 1024),
        (102, peer, "lanternkeeper", "Lantern Keeper", "", "Harbour Point", -1, ms("2026-10-18T09:31:00"), 513),
    ]
    for rid, uid, un, name, desc, loc, created, upd, fr in users:
        db.execute("INSERT INTO users (_id, user_id, username, name, description, location, web_url, image_url,"
                   " followers, friends, statuses, favorites, media_count, friendship, profile_created, updated,"
                   " customer_service_state) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,'none')",
                   (rid, uid, un, name, desc, loc, "https://example.org/" + un, "https://example.org/a/" + un + ".png",
                    12, 7, 30, 4, 2, fr, created, upd))
    db.executemany("INSERT INTO statuses (_id, status_id, author_id, content, source, created, in_r_user_id,"
                   " in_r_status_id, favorited, retweeted, favorite_count, retweet_count, reply_count, flags,"
                   " latitude, longitude, lang, quoted_tweet_id, conversation_id) VALUES"
                   " (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)", [
                       (101, 1600000000000000101, me, "Flying the red kite at the pier today.", "Twitter for Android",
                        ms("2026-10-17T14:00:00"), 0, 0, 0, 0, 3, 1, 0, 0, "0.5125", "0.25", "en", 0, 1600000000000000101),
                       (102, 1600000000000000102, peer, "@quorvin Nice one!", "Twitter Web App",
                        ms("2026-10-17T14:05:00"), me, 1600000000000000101, 1, 0, 1, 0, 0, 0, None, None, "en", 0,
                        1600000000000000101),
                   ])
    conv = f"{peer}-{me}"
    db.execute("INSERT INTO conversations (_id, conversation_id, type, sort_timestamp, is_muted, is_hidden, has_more,"
               " read_only) VALUES (1, ?, 0, ?, 0, 0, 1, 0)", (conv, ms("2026-10-17T15:01:00")))
    db.executemany("INSERT INTO conversation_participants VALUES (?,?,?,0,1,0,0)", [(1, conv, peer), (2, conv, me)])
    db.executemany("INSERT INTO conversation_entries VALUES (?,?,?,?,?,?,?,?,?)", [
        (101, 1700000000000000101, 1700000000000000101, conv, peer, ms("2026-10-17T15:00:00"), 0,
         dm_obj("00000000-0000-4000-8000-000000000101", "Is the lantern still lit?"), "00000000-0000-4000-8000-000000000101"),
        (102, 1700000000000000102, 1700000000000000102, conv, me, ms("2026-10-17T15:01:00"), 0,
         dm_obj("00000000-0000-4000-8000-000000000102", "Yes, all night."), "00000000-0000-4000-8000-000000000102"),
    ])
    db.execute("INSERT INTO search_queries (_id, type, name, query, query_id, time, latitude, longitude, radius,"
               " location) VALUES (101, 6, 'kite festival', 'kite festival', 11, ?, NULL, NULL, NULL, NULL)",
               (ms("2026-10-17T13:00:00"),))
    db.commit(); db.close()
    truth += [
        {"artifact": "android/com.twitter.android/messages", "match": {"id": 101},
         "expect": {"body": "Is the lantern still lit?", "direction": "Incoming", "sender_username": "lanternkeeper",
                    "thread": conv, "timestamp": "2026-10-17T15:00:00Z", "participants": f"{peer},{me}"}},
        {"artifact": "android/com.twitter.android/messages", "match": {"id": 102},
         "expect": {"body": "Yes, all night.", "direction": "Outgoing", "sender_name": "Quorvin Test"}},
        {"artifact": "android/com.twitter.android/tweets", "match": {"id": 1600000000000000101},
         "expect": {"text": "Flying the red kite at the pier today.", "author_username": "quorvin",
                    "timestamp": "2026-10-17T14:00:00Z", "latitude": 0.5125, "longitude": 0.25,
                    "client": "Twitter for Android"}},
        {"artifact": "android/com.twitter.android/tweets", "match": {"id": 1600000000000000102},
         "expect": {"text": "@quorvin Nice one!", "in_reply_to_status_id": 1600000000000000101,
                    "in_reply_to_user_id": me, "favorited": True}},
        {"artifact": "android/com.twitter.android/users", "match": {"id": me},
         "expect": {"username": "quorvin", "bio": "Kites and lanterns.", "is_account": True,
                    "profile_created": "2026-01-05T10:00:00Z", "last_updated": "2026-10-18T09:30:00Z"}},
        {"artifact": "android/com.twitter.android/users", "match": {"id": peer},
         "expect": {"username": "lanternkeeper", "is_account": False, "location": "Harbour Point"}},
        {"artifact": "android/com.twitter.android/searches", "match": {"id": 101},
         "expect": {"query": "kite festival", "timestamp": "2026-10-17T13:00:00Z"}},
    ]


def current(cat, truth):
    me, peer, other = 1500000000000000011, 1500000000000000012, 1500000000000000013
    db = fresh(cat / "fixtures" / PKG / "current" / DBDIR / f"{me}-61.db")
    db.executescript(SCHEMA_61 + "CREATE TABLE android_metadata (locale TEXT); INSERT INTO android_metadata VALUES ('en_US');")
    db.executemany("INSERT INTO cursors (_id, kind, type, owner_id, ref_id, next) VALUES (?,?,?,?,?,?)",
                   [(1, 12, 0, me, None, "-8"), (2, 20, 0, me, None, "9")])
    users = [
        (201, me, "quorvin", "Quorvin Test", "Kites, lanterns – and tides 🌊", ms("2026-02-01T08:00:00"), ms("2026-10-19T07:00:00")),
        (202, peer, "lanternkeeper", "Lantern Keeper", "", -1, ms("2026-10-19T07:01:00")),
        (203, other, "tidewatcher", "Tide Watcher", None, ms("2025-06-01T12:00:00"), ms("2026-10-19T07:02:00")),
    ]
    for rid, uid, un, name, desc, created, upd in users:
        db.execute("INSERT INTO users (_id, user_id, username, name, description, location, image_url, followers, friends,"
                   " statuses, favorites, media_count, friendship, profile_created, updated) VALUES"
                   " (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
                   (rid, uid, un, name, None if desc is None else text_obj(desc), "Lantern Bay",
                    "https://example.org/a/" + un + ".png", 40, 9, 120, 15, 6, 1024 if uid == me else 513, created, upd))
    long_text = ("Tide table for the harbour this week, copied from the noticeboard so nobody has to walk down: "
                 "Monday high water 06:10 and 18:32, Tuesday 06:55 and 19:14, Wednesday 07:41 and 19:58, "
                 "Thursday 08:30 and 20:47, Friday 09:22 and 21:40. Bring a lantern after dark.")
    statuses = [
        (201, 1600000000000000201, other, text_obj("Sunrise over the breakwater ☀️ – best kite wind in weeks!"),
         ms("2026-10-18T06:30:00"), 0, 0, 0, 0, 25, 4, 2, None, None, "en", "Twitter for Android"),
        (202, 1600000000000000202, other, text_obj(long_text, entities=True),
         ms("2026-10-18T07:00:00"), 0, 0, 1, 1, 8, 1, 0, None, None, "en", "Twitter Web App"),
        (203, 1600000000000000203, me, text_obj("@tidewatcher thanks for the table"),
         ms("2026-10-18T07:10:00"), other, 1600000000000000202, 0, 0, 0, 0, 0, "0.75", "0.125", "en", "Twitter for Android"),
    ]
    db.executemany("INSERT INTO statuses (_id, status_id, author_id, content, created, in_r_user_id, in_r_status_id,"
                   " favorited, retweeted, favorite_count, retweet_count, reply_count, latitude, longitude, lang,"
                   " tweet_source, quote_count, flags, conversation_id) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,0,0,NULL)",
                   statuses)
    conv = f"{peer}-{me}"
    db.execute("INSERT INTO conversations (_id, conversation_id, type, sort_timestamp, is_conversation_muted, is_hidden,"
               " has_more, read_only, trusted) VALUES (1, ?, 0, ?, 0, 0, 1, 0, 1)", (conv, ms("2026-10-19T08:03:00")))
    db.executemany("INSERT INTO conversation_participants VALUES (?,?,?,0,1,0,0,0)", [(1, conv, peer), (2, conv, me)])
    media = "https://ton.twitter.com/1.1/ton/data/dm/1700000000000000203/1700000000000000299/kite.jpg"
    long_dm = ("Packing list for Saturday: two kites, spare line, ground stake, the brass lantern, matches, "
               "a thermos of tea, gloves, the tide table, a towel, sunscreen, a windbreaker and the small "
               "toolkit for the reel. Meet at the north end of the pier at nine, the wind should be steady by then.")
    db.executemany("INSERT INTO conversation_entries (_id, entry_id, sort_entry_id, conversation_id, user_id, created,"
                   " entry_type, data, request_id) VALUES (?,?,?,?,?,?,?,?,?)", [
                       (201, 1700000000000000201, 1700000000000000201, conv, peer, ms("2026-10-19T08:00:00"), 0,
                        dm_obj("00000000-0000-4000-8000-000000000201", "Grüße vom Leuchtturm 🏮 – kommst du?"), None),
                       (202, 1700000000000000202, 1700000000000000202, conv, me, ms("2026-10-19T08:01:00"), 0,
                        dm_obj("00000000-0000-4000-8000-000000000202", long_dm), None),
                       (203, 1700000000000000203, 1700000000000000203, conv, me, ms("2026-10-19T08:02:00"), 0,
                        dm_obj("00000000-0000-4000-8000-000000000203", "", media), None),
                       (204, 1700000000000000204, 1700000000000000204, conv, peer, ms("2026-10-19T08:03:00"), 1,
                        b"I\x1d\x0e\xd3\x00\x00\x00\x00\x90\x01X", None),
                   ])
    db.execute("INSERT INTO search_queries (_id, type, name, query, query_id, time, priority, user_search_suggestion,"
               " topic_search_suggestion, score) VALUES (201, 6, 'harbour lantern', 'harbour lantern', 21, ?, 3, NULL, ?, 0.0)",
               (ms("2026-10-18T05:00:00"), b"J\x01" + sstr("lanterns") + b"X"))
    db.commit(); db.close()
    truth += [
        {"artifact": "android/com.twitter.android/messages", "match": {"id": 201},
         "expect": {"body": "Grüße vom Leuchtturm 🏮 – kommst du?", "direction": "Incoming",
                    "sender_username": "lanternkeeper", "timestamp": "2026-10-19T08:00:00Z", "entry_type": 0}},
        {"artifact": "android/com.twitter.android/messages", "match": {"id": 202},
         "expect": {"body": long_dm, "direction": "Outgoing", "sender_username": "quorvin"}},
        {"artifact": "android/com.twitter.android/messages", "match": {"id": 203},
         "expect": {"body": "", "media_url": media, "direction": "Outgoing"}},
        {"artifact": "android/com.twitter.android/messages", "match": {"id": 204},
         "expect": {"entry_type": 1, "direction": "Incoming"}},
        {"artifact": "android/com.twitter.android/tweets", "match": {"id": 1600000000000000201},
         "expect": {"text": "Sunrise over the breakwater ☀️ – best kite wind in weeks!", "author_username": "tidewatcher",
                    "timestamp": "2026-10-18T06:30:00Z", "favorite_count": 25, "client": "Twitter for Android"}},
        {"artifact": "android/com.twitter.android/tweets", "match": {"id": 1600000000000000202},
         "expect": {"text": long_text, "favorited": True, "retweeted": True, "client": "Twitter Web App"}},
        {"artifact": "android/com.twitter.android/tweets", "match": {"id": 1600000000000000203},
         "expect": {"text": "@tidewatcher thanks for the table", "author_username": "quorvin",
                    "in_reply_to_status_id": 1600000000000000202, "latitude": 0.75, "longitude": 0.125}},
        {"artifact": "android/com.twitter.android/users", "match": {"id": me},
         "expect": {"username": "quorvin", "bio": "Kites, lanterns – and tides 🌊", "is_account": True,
                    "profile_created": "2026-02-01T08:00:00Z"}},
        {"artifact": "android/com.twitter.android/users", "match": {"id": peer},
         "expect": {"username": "lanternkeeper", "bio": "", "is_account": False}},
        {"artifact": "android/com.twitter.android/users", "match": {"id": other},
         "expect": {"username": "tidewatcher", "followers": 40, "last_updated": "2026-10-19T07:02:00Z"}},
        {"artifact": "android/com.twitter.android/searches", "match": {"id": 201},
         "expect": {"query": "harbour lantern", "priority": 3, "timestamp": "2026-10-18T05:00:00Z",
                    "topic_suggestion_hex": (b"J\x01" + sstr("lanterns") + b"X").hex().upper()}},
    ]


def main():
    cat = Path(sys.argv[1])
    for name, fn in (("legacy", legacy), ("current", current)):
        truth = []
        fn(cat, truth)
        out = cat / "truth" / PKG / name / "truth.jsonl"
        out.parent.mkdir(parents=True, exist_ok=True)
        out.write_text("".join(json.dumps(dict(t, origin="seed"), ensure_ascii=False) + "\n" for t in truth),
                       encoding="utf-8")


if __name__ == "__main__":
    main()
