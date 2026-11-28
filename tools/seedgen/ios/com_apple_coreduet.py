"""knowledgeC.db fixture. Columns as used by iLEAPP scripts/artifacts/knowledgeC.py (MIT)."""

from seedlib import cocoa, sqlite_db, t

PACKAGES = ["com.apple.coreduet"]

DDL = """
CREATE TABLE ZOBJECT (Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, Z_OPT INTEGER, ZHASSTRUCTUREDMETADATA INTEGER, ZSTRUCTUREDMETADATA INTEGER,
  ZVALUEINTEGER INTEGER, ZCREATIONDATE TIMESTAMP, ZENDDATE TIMESTAMP, ZSTARTDATE TIMESTAMP, ZVALUEDOUBLE FLOAT,
  ZSTREAMNAME VARCHAR, ZVALUESTRING VARCHAR, ZUUID BLOB);
CREATE TABLE ZSTRUCTUREDMETADATA (Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, Z_OPT INTEGER,
  Z_DKNOWPLAYINGMETADATAKEY__PLAYING INTEGER, Z_DKNOWPLAYINGMETADATAKEY__DURATION FLOAT,
  Z_DKNOWPLAYINGMETADATAKEY__ALBUM VARCHAR, Z_DKNOWPLAYINGMETADATAKEY__ARTIST VARCHAR,
  Z_DKNOWPLAYINGMETADATAKEY__GENRE VARCHAR, Z_DKNOWPLAYINGMETADATAKEY__TITLE VARCHAR);
"""


def generate() -> None:
    rows = []
    pk = 0

    def add(stream, start, minutes, vint=None, vstr=None, meta=None):
        nonlocal pk
        pk += 1
        rows.append({"Z_PK": pk, "Z_ENT": 11, "Z_OPT": 1, "ZHASSTRUCTUREDMETADATA": 1 if meta else 0, "ZSTRUCTUREDMETADATA": meta,
                     "ZVALUEINTEGER": vint, "ZCREATIONDATE": cocoa(start) + minutes * 60 + 1, "ZENDDATE": cocoa(start) + minutes * 60,
                     "ZSTARTDATE": cocoa(start), "ZVALUEDOUBLE": None, "ZSTREAMNAME": stream, "ZVALUESTRING": vstr, "ZUUID": None})

    for day, app in ((21, "com.apple.MobileSMS"), (21, "com.apple.mobilesafari"), (22, "com.apple.Maps")):
        add("/app/usage", t(day, 9 + len(app) % 5), 7, vstr=app)
    for i, v in enumerate((0, 1, 0)):
        add("/device/isLocked", t(21, 9, i * 10), 10, vint=v)
        add("/display/isBacklit", t(21, 9, i * 10), 10, vint=1 - v)
        add("/settings/doNotDisturb", t(21, 22, i * 10), 10, vint=v)
    for i, v in enumerate((1, 0, 1)):
        add("/device/isPluggedIn", t(21, 0, i * 20), 20, vint=v)
    for i, v in enumerate((92, 85, 77)):
        add("/device/batteryPercentage", t(21, 12 + i), 1, vint=v)
    add("/media/nowPlaying", t(23, 18, 0), 4, vstr="com.apple.Music", meta=1)
    add("/media/nowPlaying", t(23, 18, 4), 3, vstr="com.apple.podcasts", meta=2)
    meta = [
        {"Z_PK": 1, "Z_ENT": 5, "Z_OPT": 1, "Z_DKNOWPLAYINGMETADATAKEY__PLAYING": 1, "Z_DKNOWPLAYINGMETADATAKEY__DURATION": 241.0,
         "Z_DKNOWPLAYINGMETADATAKEY__ALBUM": "Tides of Lumen", "Z_DKNOWPLAYINGMETADATAKEY__ARTIST": "The Brass Lanterns",
         "Z_DKNOWPLAYINGMETADATAKEY__GENRE": "Folk", "Z_DKNOWPLAYINGMETADATAKEY__TITLE": "Harbour Song"},
        {"Z_PK": 2, "Z_ENT": 5, "Z_OPT": 1, "Z_DKNOWPLAYINGMETADATAKEY__PLAYING": 2, "Z_DKNOWPLAYINGMETADATAKEY__DURATION": 1800.0,
         "Z_DKNOWPLAYINGMETADATAKEY__ALBUM": None, "Z_DKNOWPLAYINGMETADATAKEY__ARTIST": "Cartographers Weekly",
         "Z_DKNOWPLAYINGMETADATAKEY__GENRE": "Podcast", "Z_DKNOWPLAYINGMETADATAKEY__TITLE": "Episode 12"},
    ]
    sqlite_db("com.apple.coreduet", "private/var/mobile/Library/CoreDuet/Knowledge/knowledgeC.db", DDL,
              {"ZOBJECT": rows, "ZSTRUCTUREDMETADATA": meta})
