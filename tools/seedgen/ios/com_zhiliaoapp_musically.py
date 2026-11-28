"""TikTok (iOS) fixtures for the IM contact tables (status: tested, value checks in truth/com.zhiliaoapp.musically/26.3).

Structures from `flowN6 inspect` of a real iOS 26.3 app container: Documents/AwemeIM-<account uid>.db holds
TTKIMContactBaseUserV<n> (V18, V21, V24 seen side by side; the newest is current), Documents/AwemeIM.db holds
AwemeContactsV6. lastUpdatedTime is Unix ms as REAL, latestChatTimestamp Unix seconds (0 = never).
"""

from seedlib import UUID1, sqlite_db_v, t, unix, unix_ms, write_synth_truth

PACKAGES: list[str] = []          # value checks are written by generate(); the messages seed has no generator here
PKG = "com.zhiliaoapp.musically"
VER = "26.3"
APP = "private/var/mobile/Containers/Data/Application"

BASE_COLS = """uid TEXT PRIMARY KEY, avatarStringList BLOB, avatarStringListMedium BLOB, customID TEXT, customVerifyInfo TEXT,
  dataSource INTEGER, enterpriseVerifyInfo TEXT, followStatus INTEGER, followerCount BLOB, followerStatus INTEGER, followingCount BLOB,
  isBlocked INTEGER, lastUpdatedTime REAL, logId TEXT, mafStatus INTEGER, nickname TEXT, recommendReason TEXT, signature TEXT,
  userRecType TEXT, verificationType INTEGER"""
V24_EXTRA = ", avatarChoice INTEGER, dmSocialAvatarStringList BLOB, dmSocialAvatarStringListNoBg BLOB, socialAvatarStyleSelection INTEGER"

CONTACTS_V6 = """
CREATE TABLE AwemeContactsV6 (uid TEXT PRIMARY KEY, accountType INTEGER, alias TEXT, aliasPinYin TEXT, commerceUserLevel BLOB,
  contactName TEXT, contactNamePinYin TEXT, customID TEXT, customVerifyInfo TEXT, enterpriseVerifyInfo TEXT, followStatus INTEGER,
  followerCount BLOB, followingCount BLOB, hasSetWelcomeMessage INTEGER, latestChatTimestamp INTEGER, mentionAccessModel BLOB,
  nickname TEXT, nicknamePinYin TEXT, recType INTEGER, secUserID TEXT, shortID TEXT, signature TEXT,
  updatedTriggeredByContactModule INTEGER, url1 TEXT, url2 TEXT, url3 TEXT, verificationType INTEGER);
CREATE TABLE AwemeShareRecords (rid TEXT PRIMARY KEY, lastSuccessfulMessageSentTimestamp INTEGER, loginUserID TEXT,
  recentShareTimestamp INTEGER, source INTEGER, type INTEGER);
CREATE TABLE TTKIMContactBaseUserV18 (%s);
""" % BASE_COLS


def user(uid, nick, handle, sig, follow, follower, blocked, when, **extra):
    return {"uid": uid, "customID": handle, "dataSource": 3, "enterpriseVerifyInfo": "", "followStatus": follow,
            "followerStatus": follower, "isBlocked": blocked, "lastUpdatedTime": float(unix_ms(when)), "logId": "20261001000000AAAA",
            "mafStatus": 1, "nickname": nick, "recommendReason": None, "signature": sig, "userRecType": None, "verificationType": 0,
            **extra}


def generate() -> None:
    acc1, acc2, acc3 = "6990000000000000001", "6990000000000000002", "6990000000000000003"
    docs1 = f"{APP}/{UUID1}/Documents"
    # Current layout: V24 next to an older V18 table (the older table is not read).
    sqlite_db_v(PKG, VER, f"{docs1}/AwemeIM-{acc1}.db",
                f"CREATE TABLE TTKIMContactBaseUserV24 ({BASE_COLS}{V24_EXTRA});\nCREATE TABLE TTKIMContactBaseUserV18 ({BASE_COLS});", {
        "TTKIMContactBaseUserV24": [
            user("7100000000000000011", "Quillon Marsh", "quillon.marsh", "Kites and tides", 2, 1, 0, t(2, 10, 0, month=10),
                 avatarChoice=0, socialAvatarStyleSelection=0),
            user("7100000000000000012", "Pellidore", "pellidore_x", "", 0, 1, 1, t(3, 11, 30, month=10), avatarChoice=0,
                 socialAvatarStyleSelection=0),
        ],
        "TTKIMContactBaseUserV18": [user("7100000000000000099", "Old Row", "old_row", "", 0, 0, 0, t(1, 9, 0, month=1))],
    })
    sqlite_db_v(PKG, VER, f"{APP}/00000000-0000-4000-8000-000000000052/Documents/AwemeIM-{acc2}.db",
                f"CREATE TABLE TTKIMContactBaseUserV21 ({BASE_COLS});", {
        "TTKIMContactBaseUserV21": [user("7100000000000000021", "Brannoch", "brannoch.v21", "Lighthouse keeper", 1, 0, 0,
                                         t(4, 8, 0, month=9))]})
    sqlite_db_v(PKG, VER, f"{APP}/00000000-0000-4000-8000-000000000053/Documents/AwemeIM-{acc3}.db",
                f"CREATE TABLE TTKIMContactBaseUserV18 ({BASE_COLS});", {
        "TTKIMContactBaseUserV18": [user("7100000000000000031", "Ysolde Fenn", "ysolde.v18", None, 2, 1, 0, t(5, 7, 15, month=6))]})
    sqlite_db_v(PKG, VER, f"{docs1}/AwemeIM.db", CONTACTS_V6, {
        "AwemeContactsV6": [
            {"uid": "7100000000000000011", "accountType": 0, "alias": None, "contactName": None, "customID": "quillon.marsh",
             "followStatus": 2, "hasSetWelcomeMessage": 0, "latestChatTimestamp": unix(t(6, 20, 15, month=10)), "nickname": "Quillon Marsh",
             "recType": 0, "secUserID": "MS4wLjABAAAAsyntheticsecuid0000000000000000000000000011", "shortID": None, "signature": None,
             "updatedTriggeredByContactModule": 0, "verificationType": 0},
            {"uid": "7100000000000000013", "accountType": 0, "alias": "Kite friend", "contactName": "Tamsin Rook",
             "customID": "tamsin.rook", "followStatus": 1, "hasSetWelcomeMessage": 0, "latestChatTimestamp": 0, "nickname": "Tamsin",
             "recType": 0, "secUserID": "MS4wLjABAAAAsyntheticsecuid0000000000000000000000000013", "shortID": "123456789",
             "signature": "Paper boats", "updatedTriggeredByContactModule": 1, "verificationType": 0},
        ],
        "AwemeShareRecords": [{"rid": "7100000000000000011", "lastSuccessfulMessageSentTimestamp": unix(t(6, 20, 15, month=10)),
                               "loginUserID": acc1, "recentShareTimestamp": -1, "source": 0, "type": 1}],
        "TTKIMContactBaseUserV18": [user(acc1, "Own Account", "own.account", "", 0, 0, 0, t(1, 9, 0, month=10))],
    })
    im, ct = "ios/com.zhiliaoapp.musically/im_contacts", "ios/com.zhiliaoapp.musically/contacts"
    write_synth_truth(PKG, VER, [im, ct], [
        {"artifact": im, "match": {"id": "7100000000000000011"}, "expect": {
            "nickname": "Quillon Marsh", "username": "quillon.marsh", "signature": "Kites and tides", "follow_status": 2,
            "follower_status": 1, "blocked": False, "updated": "2026-10-02T10:00:00Z", "source_file": f"AwemeIM-{acc1}.db"}},
        {"artifact": im, "match": {"id": "7100000000000000012"}, "expect": {"blocked": True, "signature": None, "username": "pellidore_x"}},
        {"artifact": im, "match": {"id": "7100000000000000021"}, "expect": {"nickname": "Brannoch", "updated": "2026-09-04T08:00:00Z",
                                                                          "source_file": f"AwemeIM-{acc2}.db"}},
        {"artifact": im, "match": {"id": "7100000000000000031"}, "expect": {"nickname": "Ysolde Fenn", "signature": None,
                                                                          "updated": "2026-06-05T07:15:00Z"}},
        {"artifact": ct, "match": {"id": "7100000000000000011"}, "expect": {
            "nickname": "Quillon Marsh", "username": "quillon.marsh", "latest_chat": "2026-10-06T20:15:00Z", "follow_status": 2,
            "alias": None, "contact_name": None}},
        {"artifact": ct, "match": {"id": "7100000000000000013"}, "expect": {
            "nickname": "Tamsin", "alias": "Kite friend", "contact_name": "Tamsin Rook", "latest_chat": None, "short_id": "123456789",
            "signature": "Paper boats"}},
    ])

    played(acc1, docs1)


def played(acc: str, docs: str) -> None:
    """Played videos: tables named after the account (`playedItemIds_<uid>`), read via table_union.
    Follow feed (Documents/follow_feed/played_videos_recorder.db): gid + createTime (Unix s, REAL).
    Friends feed (Library/Caches/com.friends.feed.deduplicate/record.db): first and latest play."""
    lib = docs.rsplit("/", 1)[0] + "/Library"
    sqlite_db_v(PKG, VER, f"{docs}/follow_feed/played_videos_recorder.db",
                f"CREATE TABLE playedItemIds_{acc}(gid TEXT PRIMARY KEY, createTime REAL);", {
        f"playedItemIds_{acc}": [
            {"gid": "7400000000000000101", "createTime": unix(t(7, 18, 0, month=10)) + 0.25},
            {"gid": "7400000000000000102", "createTime": float(unix(t(7, 18, 5, month=10)))},
        ]})
    sqlite_db_v(PKG, VER, f"{lib}/Caches/com.friends.feed.deduplicate/record.db",
                f"CREATE TABLE playedItemIds_{acc}(awemeId TEXT PRIMARY KEY,scene INTEGER,recordTimeStamp REAL,"
                "latestPlayedScene INTEGER,latestPlayedTimeStamp REAL,isStory INTEGER,pageType INTEGER,userID TEXT);", {
        f"playedItemIds_{acc}": [
            {"awemeId": "7400000000000000201", "scene": 3, "recordTimeStamp": float(unix(t(1, 9, 0, month=9))),
             "latestPlayedScene": 3, "latestPlayedTimeStamp": float(unix(t(8, 21, 30, month=10))), "isStory": 0,
             "pageType": 104, "userID": "7100000000000000011"},
        ]})
    fp, ff = "ios/com.zhiliaoapp.musically/played_videos", "ios/com.zhiliaoapp.musically/friends_feed_played"
    write_synth_truth(PKG, VER, [fp, ff], [
        {"artifact": fp, "match": {"id": "7400000000000000101"}, "expect": {
            "played": "2026-10-07T18:00:00.250Z", "account": acc}},
        {"artifact": fp, "match": {"id": "7400000000000000102"}, "expect": {"played": "2026-10-07T18:05:00Z"}},
        {"artifact": ff, "match": {"id": "7400000000000000201"}, "expect": {
            "first_played": "2026-09-01T09:00:00Z", "last_played": "2026-10-08T21:30:00Z", "author_id": "7100000000000000011",
            "is_story": False, "page_type": 104, "account": acc}},
    ])


if __name__ == "__main__":
    generate()
