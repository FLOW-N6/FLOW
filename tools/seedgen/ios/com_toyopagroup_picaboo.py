"""Snapchat (iOS) fixtures: user_scoped/<hash>/arroyo/arroyo.db and gallery_data_object/<n>/<profile>/scdb-27.sqlite3,
tables/columns as read by iLEAPP scripts/artifacts/snapchat.py (MIT). message_content is a minimal protobuf
with the text at field path 4.4.2.1."""

import json

from seedlib import UUID1, UUID2, cocoa, sqlite_db, sqlite_db_v, t, unix, unix_ms, write_synth_truth

PACKAGES = ["com.toyopagroup.picaboo"]
DOCS = f"private/var/mobile/Containers/Data/Application/{UUID1}/Documents"
HASH = "0" * 63 + "1"

ARROYO = """
CREATE TABLE conversation_message (client_conversation_id TEXT NOT NULL, client_message_id INTEGER NOT NULL,
  server_message_id INTEGER, client_resolution_id INTEGER, local_message_content_id INTEGER, message_content BLOB,
  message_state_type TEXT, local_message_references BLOB, creation_timestamp INTEGER, read_timestamp INTEGER,
  content_type INTEGER, sender_id TEXT, created_on_device INTEGER, is_saved INTEGER, is_viewed_by_user INTEGER,
  remote_media_count INTEGER, quoted_server_message_id INTEGER, PRIMARY KEY (client_conversation_id, client_message_id));
CREATE TABLE conversation (client_conversation_id TEXT PRIMARY KEY, creation_timestamp INTEGER, tombstoned_at_timestamp INTEGER,
  send_state_type TEXT, conversation_metadata BLOB);
"""

SCDB = """
CREATE TABLE ZGALLERYENTRY (Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, Z_OPT INTEGER, ZISPRIVATE INTEGER, ZENTRYID VARCHAR, ZTITLE VARCHAR);
CREATE TABLE ZGALLERYSNAP (Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, Z_OPT INTEGER, ZCAMERAFRONTFACING INTEGER, ZWIDTH INTEGER,
  ZHEIGHT INTEGER, ZENTRY INTEGER, ZCREATETIMEUTC TIMESTAMP, ZCAPTURETIMEUTC TIMESTAMP, ZDURATION FLOAT, ZSNAPID VARCHAR,
  ZMEDIAID VARCHAR, ZTIMEZONENAME VARCHAR, ZSERVLETMEDIAFORMAT VARCHAR, ZCAMERAROLLID VARCHAR, ZDUPLICATEDFROMSNAPID VARCHAR,
  ZENCRYPTION BLOB);
"""


def ld(field: int, payload: bytes) -> bytes:
    return bytes([(field << 3) | 2, len(payload)]) + payload


def text_content(s: str) -> bytes:
    return ld(4, ld(4, ld(2, ld(1, s.encode("utf-8")))))


def generate() -> None:
    conv = "00000000-0000-4000-8000-000000000e01"
    me, friend = "00000000-0000-4000-8000-000000000e11", "00000000-0000-4000-8000-000000000e12"
    msgs = [(1, friend, 1, "Sunset at the pier?", t(6, 18, 0, month=4)),
            (2, me, 1, "Leaving now.", t(6, 18, 2, month=4)),
            (3, friend, 2, None, t(6, 19, 30, month=4))]
    rows = [{"client_conversation_id": conv, "client_message_id": cid, "server_message_id": 9000 + cid, "message_content":
             text_content(x) if x else b"\x0a\x00", "message_state_type": "COMMITTED", "creation_timestamp": unix_ms(w),
             "read_timestamp": unix_ms(w) + 30000 if s == friend else 0, "content_type": ct, "sender_id": s, "created_on_device": 1,
             "is_saved": 0, "is_viewed_by_user": 1, "remote_media_count": 1 if ct == 2 else 0, "quoted_server_message_id": None}
            for cid, s, ct, x, w in msgs]
    sqlite_db("com.toyopagroup.picaboo", f"{DOCS}/user_scoped/{HASH}/arroyo/arroyo.db", ARROYO, {
        "conversation_message": rows,
        "conversation": [{"client_conversation_id": conv, "creation_timestamp": unix_ms(t(1, 10, month=4)), "tombstoned_at_timestamp": 0,
                          "send_state_type": "SENT", "conversation_metadata": None}]})
    snaps = [{"Z_PK": i + 1, "ZCAMERAFRONTFACING": i % 2, "ZWIDTH": 1080, "ZHEIGHT": 1920, "ZENTRY": 1,
              "ZCREATETIMEUTC": cocoa(w), "ZCAPTURETIMEUTC": cocoa(w) - 5 if i != 2 else None, "ZDURATION": 0.0 if i != 1 else 7.5,
              "ZSNAPID": f"00000000-0000-4000-8000-00000000f00{i}", "ZMEDIAID": f"00000000-0000-4000-8000-00000000f10{i}",
              "ZTIMEZONENAME": "Etc/UTC", "ZSERVLETMEDIAFORMAT": "JPEG" if i != 1 else "MP4", "ZCAMERAROLLID": None, "ZDUPLICATEDFROMSNAPID": None}
             for i, w in enumerate([t(6, 19, 0, month=4), t(6, 19, 10, month=4), t(7, 12, 0, month=4)])]
    sqlite_db("com.toyopagroup.picaboo", f"{DOCS}/gallery_data_object/1/{HASH}/scdb-27.sqlite3", SCDB, {
        "ZGALLERYENTRY": [{"Z_PK": 1, "ZISPRIVATE": 0, "ZENTRYID": "00000000-0000-4000-8000-00000000f201", "ZTITLE": "Pier evening"}],
        "ZGALLERYSNAP": snaps})
    generate_v26()


# --- iOS app version 13.x on iOS 26 (status: tested, value checks in truth/com.toyopagroup.picaboo/26.3) -------------
# Structures from `flowN6 inspect` of a real app container (app group User/<id>/databases/notif_db.sqlite,
# Documents/Valdi/sqlite/<id>/memtwo, Documents/user_scoped/<hash>/databases/spotlight_usage.sqlite).

V26 = "26.3"
GROUP = f"private/var/mobile/Containers/Shared/AppGroup/{UUID2}"
USER = "00000000-0000-4000-8000-00000000c001"

NOTIF = """
CREATE TABLE Notifications (notificationId TEXT NOT NULL PRIMARY KEY, type TEXT NOT NULL, timestamp INTEGER NOT NULL, category INTEGER NOT NULL,
  state INTEGER NOT NULL, source INTEGER NOT NULL, json TEXT, receiveTimestampMs INTEGER, latestAnnounceTimestampMs INTEGER,
  redriveAttemptCount INTEGER NOT NULL, isRedrivable INTEGER NOT NULL, suppressionReason INTEGER, skipDedupe INTEGER NOT NULL,
  latestRedriveReminderTimestampMs INTEGER, hasGroupingData INTEGER NOT NULL, groupingConversationId TEXT, groupingBundleId TEXT);
"""

MEMTWO = """
CREATE TABLE Snap (id TEXT NOT NULL PRIMARY KEY, local_time_by_UTC INTEGER NOT NULL, client_update_timestamp_milli INTEGER,
  server_update_timestamp_milli INTEGER, thumbnail_url TEXT, thumbnail_key BLOB, thumbnail_iv BLOB, media_segments INTEGER NOT NULL,
  media_width INTEGER NOT NULL, media_height INTEGER NOT NULL, is_highlighted INTEGER NOT NULL, is_private INTEGER NOT NULL,
  is_director_mode INTEGER NOT NULL, spectacles_type INTEGER, spectacles_device_id TEXT, longitude REAL, latitude REAL,
  duration_millis INTEGER NOT NULL, media_state INTEGER NOT NULL, deprecated_is_thumbnail_key_iv_encrypted INTEGER, state INTEGER NOT NULL,
  entry_source INTEGER NOT NULL, media_size INTEGER, overlay_size INTEGER, venue_id TEXT);
CREATE TABLE SnapDoc (id TEXT NOT NULL PRIMARY KEY, snap_doc BLOB NOT NULL, thumbnail_snap_doc BLOB, remote_unclaimed_snap_doc BLOB,
  remote_unclaimed_thumbnail_doc BLOB, pendingClientUpdateTimestamps TEXT, snap_doc_claim_key TEXT);
"""

SPOTLIGHT = """
CREATE TABLE SpotlightUsage (id TEXT NOT NULL PRIMARY KEY, metadataFetchedTimeStamp INTEGER, metadataEvictedTimeStamp INTEGER,
  mediaFetchedTimeStamp INTEGER, watchedTimeStamp INTEGER, mediaEvictedTimeStamp INTEGER, snapPaginationId TEXT, storyPosition INTEGER,
  fetchSource INTEGER);
"""


def _notif(nid, ntype, when, title, body=None, convo=None):
    j = {"type": ntype, "sent_ts": str(unix_ms(when) - 900), "recipient_userid": USER, "target_screen": "chat" if convo else "map",
         "aps": {"alert": {"title": title, **({"body": body} if body else {})}, "category": ntype.upper(), "mutable-content": 1}}
    if convo:
        j["arroyo_convo_id"] = convo
    else:
        j.update({"title": title, "local_title": title, "local_message": "", "subtitle": "", "ts": str(unix_ms(when) - 900)})
    return {"notificationId": nid, "type": ntype, "timestamp": unix_ms(when) - 300, "category": 1, "state": 3, "source": 1,
            "json": json.dumps(j, sort_keys=True), "receiveTimestampMs": unix_ms(when), "latestAnnounceTimestampMs": unix_ms(when),
            "redriveAttemptCount": 0, "isRedrivable": 1, "skipDedupe": 0, "hasGroupingData": 0}


def generate_v26() -> None:
    pkg = "com.toyopagroup.picaboo"
    n1, n2, n3 = (f"00000000-0000-4000-8000-00000000c1{i:02d}" for i in (1, 2, 3))
    convo = "00000000-0000-4000-8000-00000000c201"
    sqlite_db_v(pkg, V26, f"{GROUP}/User/{USER}/databases/notif_db.sqlite", NOTIF, {"Notifications": [
        _notif(n1, "map_live_location", t(12, 19, 0, month=10), "Zephyrine is sharing Live Location with you"),
        _notif(n2, "chat_message", t(12, 19, 5, month=10), "Zephyrine", "Meet at the lighthouse gate", convo),
        {**_notif(n3, "try_lenses", t(13, 9, 30, month=10), "New lenses this week", "Try the paper boat lens"), "json": None},
    ]})
    sqlite_db_v(pkg, V26, f"{DOCS}/Valdi/sqlite/{USER}/memtwo", MEMTWO, {
        "Snap": [
            {"id": "1~AAAAAAAAAAAAAAAAAAAAAAAA", "local_time_by_UTC": unix_ms(t(20, 7, 45, month=8)), "client_update_timestamp_milli": 0,
             "server_update_timestamp_milli": 3, "thumbnail_url": None, "media_segments": 0, "media_width": 736, "media_height": 414,
             "is_highlighted": 0, "is_private": 0, "is_director_mode": 0, "longitude": 0.312345, "latitude": 0.721234,
             "duration_millis": 0, "media_state": 2, "state": 0, "entry_source": 0, "media_size": 204800, "overlay_size": None},
            {"id": "1~BBBBBBBBBBBBBBBBBBBBBBBB", "local_time_by_UTC": unix_ms(t(21, 18, 2, 30, month=8)), "client_update_timestamp_milli": 0,
             "server_update_timestamp_milli": 4, "media_segments": 0, "media_width": 736, "media_height": 414, "is_highlighted": 1,
             "is_private": 1, "is_director_mode": 0, "longitude": None, "latitude": None, "duration_millis": 12500, "media_state": 2,
             "state": 0, "entry_source": 0, "media_size": 3145728, "overlay_size": 4096, "venue_id": None},
        ],
        "SnapDoc": [{"id": "1~AAAAAAAAAAAAAAAAAAAAAAAA", "snap_doc": b"\x22\x00", "pendingClientUpdateTimestamps": ""},
                    {"id": "1~BBBBBBBBBBBBBBBBBBBBBBBB", "snap_doc": b"\x22\x00", "pendingClientUpdateTimestamps": ""}],
    })
    w = t(14, 21, 10, month=10)
    sqlite_db_v(pkg, V26, f"{DOCS}/user_scoped/{HASH}/databases/spotlight_usage.sqlite", SPOTLIGHT, {"SpotlightUsage": [
        {"id": "S1_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA", "metadataFetchedTimeStamp": unix(w) + 0.25, "mediaFetchedTimeStamp": unix(w) + 1.5,
         "watchedTimeStamp": unix(w) + 4.75, "mediaEvictedTimeStamp": None, "metadataEvictedTimeStamp": None, "fetchSource": 0},
        {"id": "S1_BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB", "metadataFetchedTimeStamp": unix(w) + 0.5, "mediaFetchedTimeStamp": unix(w) + 2.0,
         "watchedTimeStamp": None, "mediaEvictedTimeStamp": unix(w) + 3600, "metadataEvictedTimeStamp": None, "fetchSource": 0},
    ]})
    ids = ["ios/com.toyopagroup.picaboo/notifications", "ios/com.toyopagroup.picaboo/memories_saved", "ios/com.toyopagroup.picaboo/spotlight_views"]
    write_synth_truth(pkg, V26, ids, [
        {"artifact": ids[0], "match": {"id": n1}, "expect": {
            "timestamp": "2026-10-12T18:59:59Z", "received": "2026-10-12T19:00:00Z", "sent": "2026-10-12T18:59:59Z", "type": "map_live_location",
            "title": "Zephyrine is sharing Live Location with you", "body": None, "chat": None, "account": USER, "state": 3}},
        {"artifact": ids[0], "match": {"id": n2}, "expect": {
            "title": "Zephyrine", "body": "Meet at the lighthouse gate", "chat": convo, "type": "chat_message"}},
        {"artifact": ids[0], "match": {"id": n3}, "expect": {"title": None, "body": None, "type": "try_lenses", "timestamp": "2026-10-13T09:29:59Z", "sent": None}},
        {"artifact": ids[1], "match": {"id": "1~AAAAAAAAAAAAAAAAAAAAAAAA"}, "expect": {
            "timestamp": "2026-08-20T07:45:00Z", "latitude": 0.721234, "longitude": 0.312345, "duration_s": 0.0, "is_private": False,
            "media_size": 204800, "width": 736, "height": 414}},
        {"artifact": ids[1], "match": {"id": "1~BBBBBBBBBBBBBBBBBBBBBBBB"}, "expect": {
            "timestamp": "2026-08-21T18:02:30Z", "latitude": None, "longitude": None, "duration_s": 12.5, "is_private": True,
            "highlighted": True, "overlay_size": 4096}},
        {"artifact": ids[2], "match": {"id": "S1_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"}, "expect": {
            "watched": "2026-10-14T21:10:04Z", "media_fetched": "2026-10-14T21:10:01Z", "metadata_fetched": "2026-10-14T21:10:00Z",
            "media_evicted": None}},
        {"artifact": ids[2], "match": {"id": "S1_BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB"}, "expect": {
            "watched": None, "media_evicted": "2026-10-14T22:10:00Z"}},
    ])
