"""Photos.sqlite fixture (iOS 14+ ZASSET). Columns as used by iLEAPP Ph001BasicAssetData.py / Ph005HasLocations.py (MIT)."""

import json

import seedlib
from seedlib import CATALOG, COORDS, cocoa, sqlite_db, t

PACKAGES = ["com.apple.mobileslideshow"]

DDL = """
CREATE TABLE ZASSET (Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, Z_OPT INTEGER, ZSAVEDASSETTYPE INTEGER, ZADDITIONALATTRIBUTES INTEGER,
  ZEXTENDEDATTRIBUTES INTEGER, ZMASTER INTEGER, ZADDEDDATE TIMESTAMP, ZDATECREATED TIMESTAMP, ZLASTSHAREDDATE TIMESTAMP,
  ZMODIFICATIONDATE TIMESTAMP, ZTRASHEDDATE TIMESTAMP, ZLATITUDE FLOAT, ZLONGITUDE FLOAT, ZDIRECTORY VARCHAR, ZFILENAME VARCHAR, ZUUID VARCHAR,
  ZHIDDEN INTEGER, ZTRASHEDSTATE INTEGER);
CREATE TABLE ZADDITIONALASSETATTRIBUTES (Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, Z_OPT INTEGER, ZASSET INTEGER,
  ZTIMEZONENAME VARCHAR, ZIMPORTEDBYBUNDLEIDENTIFIER VARCHAR, ZORIGINALFILENAME VARCHAR);
"""


def generate() -> None:
    assets, attrs = [], []
    spec = [  # (name, created, lat/lon or None, trashed, importer)
        ("IMG_0001.HEIC", t(14, 10, 0), COORDS[0], None, None),
        ("IMG_0002.HEIC", t(14, 10, 5), COORDS[1], None, None),
        ("IMG_0003.JPG", t(15, 16, 20), None, t(20, 9, 0), "net.whatsapp.WhatsApp"),
        ("IMG_0004.MOV", t(16, 8, 45), COORDS[2], None, None),
    ]
    for i, (name, created, ll, trashed, importer) in enumerate(spec, 1):
        assets.append({"Z_PK": i, "Z_ENT": 3, "Z_OPT": 1, "ZSAVEDASSETTYPE": 3, "ZADDITIONALATTRIBUTES": i, "ZEXTENDEDATTRIBUTES": None,
                       "ZMASTER": None, "ZADDEDDATE": cocoa(created) + 2, "ZDATECREATED": cocoa(created), "ZLASTSHAREDDATE": None,
                       "ZMODIFICATIONDATE": cocoa(created) + 60, "ZTRASHEDDATE": cocoa(trashed) if trashed else None,
                       "ZTRASHEDSTATE": 1 if trashed else 0, "ZHIDDEN": 1 if i == 4 else 0,
                       "ZLATITUDE": ll[0] if ll else -180.0, "ZLONGITUDE": ll[1] if ll else -180.0,
                       "ZDIRECTORY": "DCIM/100APPLE", "ZFILENAME": name, "ZUUID": f"00000000-0000-4000-8000-0000000004{i:02d}"})
        attrs.append({"Z_PK": i, "Z_ENT": 1, "Z_OPT": 1, "ZASSET": i, "ZTIMEZONENAME": "GMT", "ZIMPORTEDBYBUNDLEIDENTIFIER": importer,
                      "ZORIGINALFILENAME": name})
    sqlite_db("com.apple.mobileslideshow", "private/var/mobile/Media/PhotoData/Photos.sqlite", DDL,
              {"ZASSET": assets, "ZADDITIONALASSETATTRIBUTES": attrs})
    _older("seed-ios14", "ZASSET", "01")
    _older("seed-ios11", "ZGENERICASSET", "02")
    _flag_truth()


def _flag_truth() -> None:
    """Value checks for the Hidden/Recently Deleted flags (origin "synthesized", kept by seedlib.write_truth)."""
    a = "ios/com.apple.mobileslideshow/assets"
    lines = [
        {"artifact": a, "match": {"uuid": "00000000-0000-4000-8000-000000000403"},
         "expect": {"filename": "IMG_0003.JPG", "trashed": "2026-03-20T09:00:00Z", "trashed_state": 1, "hidden": False,
                    "imported_by_bundle": "net.whatsapp.WhatsApp"}, "origin": "synthesized"},
        {"artifact": a, "match": {"uuid": "00000000-0000-4000-8000-000000000404"},
         "expect": {"filename": "IMG_0004.MOV", "hidden": True, "trashed_state": 0, "trashed": None}, "origin": "synthesized"},
    ]
    p = CATALOG / "truth" / "com.apple.mobileslideshow" / seedlib.SEED / "truth.jsonl"
    p.parent.mkdir(parents=True, exist_ok=True)
    kept = []
    if p.exists():
        for line in p.read_text(encoding="utf-8").splitlines():
            e = json.loads(line) if line.strip() else None
            if e and not (e.get("artifact") == a and e.get("origin") == "synthesized"):
                kept.append(line)
    p.write_text("".join(x + "\n" for x in kept) + "".join(json.dumps(x) + "\n" for x in lines), encoding="utf-8")


def _older(version: str, table: str, uuid_group: str) -> None:
    """Older layouts: iOS 14 ZASSET and iOS 11-13 ZGENERICASSET, both with ZCREATORBUNDLEID (Ph001BasicAssetData.py)."""
    ddl = f"""
CREATE TABLE {table} (Z_PK INTEGER PRIMARY KEY, ZSAVEDASSETTYPE INTEGER, ZADDITIONALATTRIBUTES INTEGER, ZADDEDDATE TIMESTAMP,
  ZDATECREATED TIMESTAMP, ZLASTSHAREDDATE TIMESTAMP, ZMODIFICATIONDATE TIMESTAMP, ZTRASHEDDATE TIMESTAMP, ZLATITUDE FLOAT,
  ZLONGITUDE FLOAT, ZDIRECTORY VARCHAR, ZFILENAME VARCHAR, ZUUID VARCHAR);
CREATE TABLE ZADDITIONALASSETATTRIBUTES (Z_PK INTEGER PRIMARY KEY, ZTIMEZONENAME VARCHAR, ZCREATORBUNDLEID VARCHAR, ZORIGINALFILENAME VARCHAR);
"""
    created = t(14, 10, 0)
    uuid = f"00000000-0000-4000-8000-0000000{uuid_group}401"
    asset = {"Z_PK": 1, "ZSAVEDASSETTYPE": 3, "ZADDITIONALATTRIBUTES": 1, "ZADDEDDATE": cocoa(created) + 2,
             "ZDATECREATED": cocoa(created), "ZLASTSHAREDDATE": None, "ZMODIFICATIONDATE": cocoa(created) + 60,
             "ZTRASHEDDATE": None, "ZLATITUDE": COORDS[0][0], "ZLONGITUDE": COORDS[0][1], "ZDIRECTORY": "DCIM/100APPLE",
             "ZFILENAME": "IMG_0001.HEIC", "ZUUID": uuid}
    attr = {"Z_PK": 1, "ZTIMEZONENAME": "GMT", "ZCREATORBUNDLEID": "com.example.camera", "ZORIGINALFILENAME": "IMG_0001.HEIC"}
    previous, seedlib.SEED = seedlib.SEED, version
    try:
        sqlite_db("com.apple.mobileslideshow", "private/var/mobile/Media/PhotoData/Photos.sqlite", ddl,
                  {table: [asset], "ZADDITIONALASSETATTRIBUTES": [attr]})
    finally:
        seedlib.SEED = previous
    truth = CATALOG / "truth" / "com.apple.mobileslideshow" / version / "truth.jsonl"
    truth.parent.mkdir(parents=True, exist_ok=True)
    line = {"artifact": "ios/com.apple.mobileslideshow/assets", "match": {"uuid": uuid},
            "expect": {"filename": "IMG_0001.HEIC", "creator_bundle": "com.example.camera", "imported_by_bundle": None,
                       "latitude": COORDS[0][0], "created": "2026-03-14T10:00:00Z"},
            "origin": "seed"}
    truth.write_text(json.dumps(line) + "\n", encoding="utf-8")
