"""Seed fixtures for com.zhiliaoapp.musically (TikTok): databases/<uid>_im.db and db_im_contact.

Also (described from the plain Room/SQLite schemas of the Android app, not from ALEAPP): the per-account
contact store db_im_contact-<uid> (newer layout, UID INTEGER), aweme_record (watched videos),
following_business.db (frequently watched authors), downloader.db (download tasks) and TIKTOK.db
(app_open days).

Tables/columns as read by ALEAPP scripts/artifacts/tikTok.py (msg; IM_USER_BASE_INFO) plus a few
realistic extra columns. content / AVATAR_THUMB carry JSON with the keys ALEAPP reads.
All values synthetic.
"""

import json

from _common import report, sqlite_fixture, unix_ms

PKG = "com.zhiliaoapp.musically"
BASE = "data/data/com.zhiliaoapp.musically/databases"
ME = 6900000000000000001

IM_SCHEMA = """
CREATE TABLE msg (msg_uuid TEXT PRIMARY KEY, msg_server_id INTEGER, conversation_id TEXT, conversation_type INTEGER,
  type INTEGER, created_time INTEGER, sender INTEGER, content TEXT, deleted INTEGER, read_status INTEGER,
  order_index INTEGER);
"""

CONTACT_SCHEMA = """
CREATE TABLE IM_USER_BASE_INFO (UID TEXT PRIMARY KEY, NICK_NAME TEXT, UNIQUE_ID TEXT, INITIAL_LETTER TEXT,
  AVATAR_THUMB TEXT, FOLLOW_STATUS INTEGER, UPDATE_TIME INTEGER, BLOCK INTEGER, DELETED INTEGER);
"""

# Newer per-account contact store db_im_contact-<uid> (Room; UID INTEGER, more columns).
CONTACT_UID_SCHEMA = """
CREATE TABLE `IM_USER_BASE_INFO` (`UID` INTEGER NOT NULL, `AVATAR_THUMB` TEXT, `AVATAR_MEDIUM` TEXT, `NICK_NAME` TEXT,
  `UNIQUE_ID` TEXT, `FOLLOW_STATUS` INTEGER, `FOLLOWER_COUNT` INTEGER, `FOLLOWING_COUNT` INTEGER, `MAF_STATUS` INTEGER,
  `REC_TYPE` TEXT, `UPDATE_TIME` INTEGER NOT NULL, `SORT_WEIGHT` TEXT, `INITIAL_LETTER` TEXT, `EXTRA` TEXT,
  `FOLLOWER_STATUS` INTEGER, `BLOCK` INTEGER, `BLOCKED_BY` INTEGER, `RECOMMEND_REASON` TEXT,
  `ENTERPRISE_USER_VERIFY_REASON` TEXT, `USER_VERIFY_REASON` TEXT, `USER_VERIFY_TYPE` INTEGER, `DELETED` INTEGER,
  AVATAR_CHOICE INTEGER, SOCIAL_AVATAR_STYLE_SELECTION INTEGER, PRIMARY KEY(`UID`));
CREATE TABLE `IM_USER_BIZ_INFO` (`UID` INTEGER NOT NULL, `SHARE_FILTER_TYPE` INTEGER, `AFFINITY_SCORE` REAL,
  `UPDATE_TIME` INTEGER, PRIMARY KEY(`UID`));
"""

AWEME_RECORD_SCHEMA = """
CREATE TABLE `AWEME_READ_RECORD` (`AWEME_ID` TEXT NOT NULL, `READ_TIME` INTEGER NOT NULL, `PAGE_TYPE` INTEGER NOT NULL,
  `REPORTED` INTEGER NOT NULL, `USER_ID` TEXT NOT NULL, `SCENE` INTEGER NOT NULL, `INSERT_TIME` INTEGER NOT NULL,
  `AWEME_TYPE` INTEGER NOT NULL, PRIMARY KEY(`AWEME_ID`, `SCENE`));
CREATE TABLE `FRIENDS_UNREAD_RECORD` (`AWEME_ID` TEXT NOT NULL, `READ_TIME` INTEGER NOT NULL, `REPORTED` INTEGER NOT NULL,
  `USER_ID` TEXT NOT NULL, `INSERT_TIME` INTEGER NOT NULL, `AWEME_TYPE` INTEGER NOT NULL, PRIMARY KEY(`AWEME_ID`));
CREATE TABLE `FOLLOWING_READ_RECORD` (`AWEME_ID` TEXT NOT NULL, `REPORTED` INTEGER NOT NULL, `AWEME_TYPE` INTEGER NOT NULL,
  `USER_ID` TEXT NOT NULL, `INSERT_TIME` INTEGER NOT NULL, PRIMARY KEY(`AWEME_ID`));
"""

FOLLOWING_SCHEMA = """
CREATE TABLE `following_feed_consume` (`aweme_id` TEXT NOT NULL, `uid` TEXT NOT NULL, `insert_time` INTEGER NOT NULL,
  `read_status` INTEGER NOT NULL, `score` REAL NOT NULL, PRIMARY KEY(`aweme_id`, `uid`));
CREATE TABLE `following_frequent_user_new` (`id` INTEGER PRIMARY KEY AUTOINCREMENT NOT NULL, `uid` TEXT NOT NULL,
  `author_id` TEXT NOT NULL, `status` INTEGER NOT NULL, `update_time` INTEGER NOT NULL);
CREATE TABLE `following_hvr_user` (`id` INTEGER PRIMARY KEY AUTOINCREMENT NOT NULL, `uid` TEXT NOT NULL,
  `author_id` TEXT NOT NULL, `frequently_watch` INTEGER NOT NULL, `frequently_interact` INTEGER NOT NULL);
"""

DOWNLOADER_SCHEMA = """
CREATE TABLE downloader( _id INTEGER PRIMARY KEY, url TEXT, savePath TEXT, tempPath TEXT, name TEXT, chunkCount INTEGER,
  status INTEGER, curBytes INTEGER, totalBytes INTEGER, eTag TEXT, onlyWifi INTEGER, force INTEGER, retryCount INTEGER,
  extra TEXT, mimeType TEXT, title TEXT, downloadTime INTEGER, packageName TEXT, md5 TEXT, realDownloadTime INTEGER,
  taskId TEXT, downloadStartTimeStamp INTEGER, downloadFinishTimeStamp INTEGER, installedTimeStamp INTEGER);
CREATE TABLE segments( _id INTEGER PRIMARY KEY,info TEXT );
"""

TIKTOK_SCHEMA = """
CREATE TABLE `app_open` (`open_time` INTEGER UNIQUE);
CREATE TABLE `like_dialog_open` (`open_time` INTEGER, `version` INTEGER);
"""


def extra_fixtures() -> list:
    contacts_uid = [
        dict(UID=6900000000000000004, NICK_NAME="Tamsel", UNIQUE_ID="tamsel.rides", INITIAL_LETTER="T",
             AVATAR_THUMB=json.dumps({"url_list": ["https://avatar.example.com/t.webp"]}), FOLLOW_STATUS=1,
             FOLLOWER_STATUS=1, UPDATE_TIME=unix_ms(10, 11, 7, 30, 0), BLOCK=0, DELETED=0),
        dict(UID=6900000000000000005, NICK_NAME="Orrik", UNIQUE_ID="orrik_cooks", INITIAL_LETTER="O",
             AVATAR_THUMB=None, FOLLOW_STATUS=0, FOLLOWER_STATUS=0, UPDATE_TIME=unix_ms(10, 11, 7, 31, 0),
             BLOCK=0, DELETED=1),
    ]
    me = str(ME)
    reads = [
        dict(AWEME_ID="7100000000000000101", READ_TIME=unix_ms(10, 12, 18, 0, 5), PAGE_TYPE=10000, REPORTED=0,
             USER_ID=me, SCENE=0, INSERT_TIME=unix_ms(10, 12, 18, 0, 5), AWEME_TYPE=0),
        dict(AWEME_ID="7100000000000000102", READ_TIME=unix_ms(10, 12, 18, 0, 41), PAGE_TYPE=2000, REPORTED=0,
             USER_ID=me, SCENE=0, INSERT_TIME=unix_ms(10, 12, 18, 0, 42), AWEME_TYPE=150),
        dict(AWEME_ID="7100000000000000102", READ_TIME=unix_ms(10, 12, 18, 5, 0), PAGE_TYPE=2000, REPORTED=1,
             USER_ID=me, SCENE=3, INSERT_TIME=unix_ms(10, 12, 18, 5, 1), AWEME_TYPE=150),
    ]
    following_reads = [
        dict(AWEME_ID="7100000000000000201", REPORTED=0, AWEME_TYPE=0, USER_ID=me,
             INSERT_TIME=unix_ms(10, 12, 19, 10, 0)),
        dict(AWEME_ID="7100000000000000202", REPORTED=1, AWEME_TYPE=150, USER_ID=me,
             INSERT_TIME=unix_ms(10, 12, 19, 11, 30)),
    ]
    unread = [dict(AWEME_ID="7100000000000000301", READ_TIME=unix_ms(10, 1, 9), REPORTED=1, USER_ID=me,
                   INSERT_TIME=unix_ms(10, 1, 9), AWEME_TYPE=0)]
    frequent = [
        dict(id=41, uid=me, author_id="6900000000000000002", status=0, update_time=unix_ms(10, 12, 19, 0, 0)),
        dict(id=42, uid=me, author_id="6900000000000000006", status=1, update_time=unix_ms(10, 12, 19, 0, 0)),
    ]
    hvr = [
        dict(id=7, uid=me, author_id="6900000000000000004", frequently_watch=1, frequently_interact=0),
        dict(id=8, uid=me, author_id="6900000000000000005", frequently_watch=1, frequently_interact=1),
    ]
    share = "/storage/emulated/0/Android/data/com.zhiliaoapp.musically/files/share/tmp/"
    downloads = [
        dict(_id=-1200000001, url="https://video.example.com/obj/clip-0101.mp4?sig=abc", savePath=share,
             tempPath="", name="0f1e2d3c4b5a69788796a5b4c3d2e1f0.mp4", chunkCount=1, status=-3,
             curBytes=2048000, totalBytes=2048000, eTag='"etag-0101"', onlyWifi=0, force=0, retryCount=0, extra="",
             mimeType="video/mp4", title="", downloadTime=812, packageName="", md5="", realDownloadTime=790,
             taskId="00000000-0000-4000-8000-000000000101", downloadStartTimeStamp=unix_ms(10, 12, 18, 2, 0),
             downloadFinishTimeStamp=unix_ms(10, 12, 18, 2, 1), installedTimeStamp=0),
        dict(_id=1300000002, url="https://cdn.example.com/res/effect-pack.zip",
             savePath="/data/user/0/com.zhiliaoapp.musically/files/effect/", tempPath="", name="effect-pack",
             chunkCount=1, status=-2, curBytes=1000, totalBytes=50000, eTag="", onlyWifi=0, force=0, retryCount=3,
             extra="", mimeType="application/zip", title="", downloadTime=0, packageName="", md5="",
             realDownloadTime=0, taskId="00000000-0000-4000-8000-000000000102",
             downloadStartTimeStamp=unix_ms(10, 12, 18, 3, 0), downloadFinishTimeStamp=0, installedTimeStamp=0),
    ]
    # app_open: one row per day the app was opened, value = start of the local day (here UTC-4).
    opens = [dict(open_time=unix_ms(10, 11, 4)), dict(open_time=unix_ms(10, 12, 4))]
    return [
        sqlite_fixture(PKG, f"{BASE}/db_im_contact-{ME}", CONTACT_UID_SCHEMA, {"IM_USER_BASE_INFO": contacts_uid}),
        sqlite_fixture(PKG, f"{BASE}/aweme_record", AWEME_RECORD_SCHEMA,
                       {"AWEME_READ_RECORD": reads, "FOLLOWING_READ_RECORD": following_reads,
                        "FRIENDS_UNREAD_RECORD": unread}),
        sqlite_fixture(PKG, f"{BASE}/following_business.db", FOLLOWING_SCHEMA,
                       {"following_frequent_user_new": frequent, "following_hvr_user": hvr}),
        sqlite_fixture(PKG, f"{BASE}/downloader.db", DOWNLOADER_SCHEMA, {"downloader": downloads}),
        sqlite_fixture(PKG, f"{BASE}/TIKTOK.db", TIKTOK_SCHEMA, {"app_open": opens}),
    ]


def main() -> None:
    conv = f"0:1:{ME}:6900000000000000002"
    msgs = [
        dict(msg_uuid="u1", msg_server_id=1, conversation_id=conv, conversation_type=1, type=7,
             created_time=unix_ms(10, 10, 20, 0, 0), sender=6900000000000000002,
             content=json.dumps({"text": "that dance video was wild", "aweType": 700}), deleted=0, read_status=1),
        dict(msg_uuid="u2", msg_server_id=2, conversation_id=conv, conversation_type=1, type=7,
             created_time=unix_ms(10, 10, 20, 1, 30), sender=ME,
             content=json.dumps({"text": "haha I know", "aweType": 700}), deleted=0, read_status=1),
        dict(msg_uuid="u3", msg_server_id=3, conversation_id=conv, conversation_type=1, type=5,
             created_time=unix_ms(10, 10, 20, 2, 0), sender=6900000000000000002,
             content=json.dumps({"display_name": "party_parrot", "url": {"url_list": [
                 "https://gif.example.com/party_parrot.gif"]}}), deleted=0, read_status=0),
    ]
    contacts = [
        dict(UID="6900000000000000002", NICK_NAME="Quilla", UNIQUE_ID="quilla.dances", INITIAL_LETTER="Q",
             AVATAR_THUMB=json.dumps({"url_list": ["https://avatar.example.com/q.jpeg"]}), FOLLOW_STATUS=2,
             UPDATE_TIME=unix_ms(10, 9, 8, 0, 0), BLOCK=0, DELETED=0),
        dict(UID="6900000000000000003", NICK_NAME="Borvin", UNIQUE_ID="borvin_t", INITIAL_LETTER="B",
             AVATAR_THUMB=None, FOLLOW_STATUS=1, UPDATE_TIME=unix_ms(10, 9, 9, 0, 0), BLOCK=1, DELETED=0),
    ]
    report([
        sqlite_fixture(PKG, f"{BASE}/{ME}_im.db", IM_SCHEMA, {"msg": msgs}),
        sqlite_fixture(PKG, f"{BASE}/db_im_contact", CONTACT_SCHEMA, {"IM_USER_BASE_INFO": contacts}),
        *extra_fixtures(),
    ])


if __name__ == "__main__":
    main()
